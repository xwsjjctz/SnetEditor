//! Characterization tests for a single FBD PROGRAM, simulated in isolation.
//! No controller I/O. Inputs are inferred from effective pins, never from tag spelling.
use crate::{
    analysis::TagMap,
    sim::{SimResult, AND6, AVLMT, CMPR, LTCH, OR6, TON},
    spec::{run_spec, SpecContext},
    ApuPin, ApuPinKind, ApuPou, ApuPouKind,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub struct Generated {
    pub spec: Value,
    pub omitted: Vec<String>,
    pub notes: Vec<String>,
}

pub(crate) fn check_trace(trace: &SimResult) -> Result<()> {
    ensure!(
        trace.unsupported.is_empty(),
        "unmodelled blocks: {:?}",
        trace.unsupported
    );
    ensure!(
        trace.defaulted_points.is_empty(),
        "implicit inputs: {:?}",
        trace.defaulted_points
    );
    ensure!(
        trace.undefined_watches.is_empty(),
        "unwritten outputs: {:?}",
        trace.undefined_watches
    );
    ensure!(
        !trace.rows.is_empty()
            && trace
                .rows
                .iter()
                .all(|row| row.values.iter().all(|v| v.is_some_and(f64::is_finite))),
        "unknown or non-finite output"
    );
    Ok(())
}

fn point(pin: &ApuPin) -> Result<u32> {
    Ok(u32::try_from(pin.reference).context("invalid point index")?)
}

struct LimiterProbe {
    block: u32,
    input: u32,
    min: u32,
    max: u32,
    rate: f64,
}

#[derive(Default)]
struct Pins {
    inputs: BTreeMap<u32, bool>,
    outputs: BTreeSet<u32>,
    feedback: BTreeSet<u32>,
    thresholds: BTreeMap<u32, Vec<f64>>,
    delay: u64,
    limiters: Vec<LimiterProbe>,
}

fn pins(pou: &ApuPou) -> Result<Pins> {
    ensure!(
        pou.language.as_deref() == Some("FBD"),
        "not a recognized FBD program"
    );
    let mut pins = Pins::default();
    let wired: BTreeSet<_> = pou
        .links
        .iter()
        .map(|l| (l.target_block, usize::from(l.target_pin)))
        .collect();
    for block in &pou.blocks {
        let effective = |i| {
            block
                .inputs
                .get(i)
                .filter(|_| !wired.contains(&(block.index, i)))
        };
        for (slot, pin) in block.inputs.iter().enumerate() {
            if pin.kind != ApuPinKind::RecordPoint || effective(slot).is_none() {
                continue;
            }
            let id = point(pin)?;
            let boolean = matches!(id >> 22, 4 | 5)
                || matches!(pin.type_code, 3 | 5)
                || slot == 0
                || matches!(block.type_id, AND6 | OR6 | LTCH)
                || (block.type_id == TON && slot == 1);
            pins.inputs
                .entry(id)
                .and_modify(|b| *b &= boolean)
                .or_insert(boolean);
            if block.type_id == CMPR && matches!(slot, 1 | 2) {
                if let Some(k) = effective(3 - slot)
                    .filter(|p| p.kind == ApuPinKind::Constant)
                    .and_then(|p| p.value)
                    .filter(|k| k.is_finite())
                {
                    pins.thresholds.entry(id).or_default().push(k);
                }
            }
        }
        if block.type_id == AVLMT {
            let record = |i| {
                effective(i)
                    .filter(|p| p.kind == ApuPinKind::RecordPoint && !p.negated)
                    .and_then(|p| u32::try_from(p.reference).ok())
            };
            let constant = |i| {
                effective(i)
                    .filter(|p| p.kind == ApuPinKind::Constant && !p.negated)
                    .and_then(|p| p.value)
                    .filter(|v| v.is_finite())
            };
            if let Some(input) = record(1) {
                pins.thresholds
                    .entry(input)
                    .or_default()
                    .extend([constant(2), constant(3)].into_iter().flatten());
                if let (Some(min), Some(max), Some(rate)) = (record(2), record(3), constant(4)) {
                    if input != min
                        && input != max
                        && min != max
                        && rate > 0.
                        && rate < f64::MAX / 4.
                    {
                        pins.limiters.push(LimiterProbe {
                            block: block.index,
                            input,
                            min,
                            max,
                            rate,
                        });
                    }
                }
            }
        }
        if block.type_id == TON {
            if let Some(pt) = effective(2)
                .filter(|p| p.kind == ApuPinKind::Constant)
                .and_then(|p| p.value)
            {
                pins.delay = pins.delay.max(pt.ceil() as u64);
            }
        }
        for pin in &block.outputs {
            if pin.kind == ApuPinKind::RecordPoint {
                let id = point(pin)?;
                ensure!(
                    id <= u16::MAX.into(),
                    "property output 0x{id:08X} cannot be seeded as a status input"
                );
                pins.outputs.insert(id);
            }
        }
    }
    pins.feedback.extend(
        pins.inputs
            .keys()
            .filter(|id| pins.outputs.contains(id))
            .copied(),
    );
    pins.inputs.retain(|id, _| !pins.outputs.contains(id));
    ensure!(
        !pins.outputs.is_empty(),
        "no observable record-point outputs"
    );
    Ok(pins)
}

fn names(ids: impl Iterator<Item = u32>, tags: &TagMap) -> Result<Vec<String>> {
    let mut result = Vec::new();
    for id in ids {
        let tag = &tags
            .get(&id)
            .with_context(|| format!("unresolved point #{id}"))?
            .tag;
        ensure!(!tag.trim().is_empty(), "empty tag for #{id}");
        result.push(tag.clone());
    }
    result.sort();
    Ok(result)
}

fn signature(pou: &ApuPou, pins: &Pins, ctx: &SpecContext<'_>) -> Result<Value> {
    Ok(
        json!({"program":pou.name, "cycle":pou.cycle.unwrap_or(1).max(1),
        "base_cycle_ms":ctx.base_cycle_ms,
        "inputs":names(pins.inputs.keys().copied(),ctx.tags)?,
        "outputs":names(pins.outputs.iter().copied(),ctx.tags)?}),
    )
}

pub(crate) fn check_baseline(meta: &Value, ctx: &SpecContext<'_>) -> Result<()> {
    ensure!(meta["version"] == 1, "unsupported baseline format");
    let wanted = &meta["interface"];
    let pou = ctx
        .document
        .pous
        .iter()
        .find(|p| p.kind == ApuPouKind::Program && wanted["program"] == p.name)
        .context("baseline program missing or renamed")?;
    ensure!(
        ctx.document
            .pous
            .iter()
            .filter(|p| p.name.to_lowercase() == pou.name.to_lowercase())
            .count()
            == 1,
        "ambiguous program name"
    );
    let bindings = pins(pou)?;
    if let Some(feedback) = meta.get("feedback") {
        ensure!(
            feedback == &json!(names(bindings.feedback.iter().copied(), ctx.tags)?),
            "feedback bindings changed; review baseline"
        );
    }
    let current = signature(pou, &bindings, ctx)?;
    ensure!(
        current == *wanted,
        "{}: input/output bindings or scan periods changed; review baseline",
        pou.name
    );
    check_tags(ctx.tags)?;
    Ok(())
}

fn check_tags(tags: &TagMap) -> Result<()> {
    let mut used = BTreeSet::new();
    for tag in tags.values().filter(|t| !t.tag.is_empty()) {
        ensure!(
            used.insert(tag.tag.to_lowercase()),
            "ambiguous point name {}",
            tag.tag
        );
    }
    Ok(())
}

type Inputs = BTreeMap<String, f64>;

fn scenarios(
    pins: &Pins,
    tags: &TagMap,
    limit: usize,
    cycle: u64,
    scans: u64,
    warmup: u64,
) -> Vec<Value> {
    let mut low = Inputs::new();
    let mut high = Inputs::new();
    let mut analog = vec![];
    let mut bits = vec![];
    for (&id, &boolean) in &pins.inputs {
        let info = &tags[&id];
        let tag = &info.tag;
        let (lo, hi) = info
            .engineering_low
            .zip(info.engineering_high)
            .filter(|(l, h)| !boolean && l.is_finite() && h.is_finite() && l < h)
            .map(|(l, h)| (f64::from(l), f64::from(h)))
            .unwrap_or((0., 1.));
        low.insert(tag.clone(), lo);
        high.insert(tag.clone(), hi);
        if boolean {
            bits.push(tag);
        } else {
            let mut values = Vec::new();
            for &k in pins.thresholds.get(&id).into_iter().flatten() {
                let step = (k.abs() * 1e-5).max(1e-4);
                values.extend([k - step, k, k + step]);
            }
            values.extend([lo, (hi + lo) / 2., hi, 0.0, -1.0, 1.0]);
            analog.push((tag, values));
        }
    }
    let mut cases = Vec::new();
    let mut add = |label: String, set: &Inputs, events: Value| {
        if cases.len() < limit {
            cases.push(json!({"name":label,"set":set,"events":events,
                "seconds":format!("{}t", (scans-1)*cycle+1)}));
        }
    };
    add("low".into(), &low, json!([]));
    if !pins.feedback.is_empty() {
        let mut alternate = low.clone();
        alternate.extend(pins.feedback.iter().map(|id| (tags[id].tag.clone(), 1.)));
        add("alternate initial state".into(), &alternate, json!([]));
    }
    if low == high {
        return cases;
    }
    add("high".into(), &high, json!([]));
    add(
        "rise and reset".into(),
        &low,
        json!([
            {"at":format!("{}t",(warmup+1)*cycle),"set":high},
            {"at":format!("{}t",(scans-1)*cycle),"set":low}
        ]),
    );
    if !pins.feedback.is_empty() {
        let mut active = high.clone();
        active.extend(pins.feedback.iter().map(|id| (tags[id].tag.clone(), 1.)));
        add("active alternate initial state".into(), &active, json!([]));
    }
    // Vary only the status flags, keeping numeric sources active and other bits low.
    let mut active = low.clone();
    let mut statuses = Inputs::new();
    for (&id, &bit) in &pins.inputs {
        let tag = &tags[&id].tag;
        if matches!(id >> 22, 4 | 5) {
            statuses.insert(tag.clone(), 1.);
        } else if !bit {
            active.insert(tag.clone(), high[tag]);
        }
    }
    if !statuses.is_empty() {
        add(
            "status pulse".into(),
            &active,
            json!([
                {"at":format!("{}t",(warmup+1)*cycle),"set":statuses},
                {"at":format!("{}t",(scans-1)*cycle),"set":statuses.keys().map(|k| (k.clone(),0.)).collect::<Inputs>()}
            ]),
        );
    }
    // A simultaneous low/high sweep can put MIN == MAX in every case.
    // Drive independent external bounds apart and cross both in one trace.
    for probe in &pins.limiters {
        if ![probe.min, probe.max]
            .iter()
            .all(|id| pins.inputs.get(id) == Some(&false))
        {
            continue;
        }
        let mut set = high.clone();
        let x = &tags[&probe.input].tag;
        set.insert(tags[&probe.min].tag.clone(), -probe.rate);
        set.insert(tags[&probe.max].tag.clone(), probe.rate);
        if pins.feedback.contains(&probe.input) {
            // The program drives IN. Move only the two external limits.
            let min = &tags[&probe.min].tag;
            let max = &tags[&probe.max].tag;
            add(
                format!("AVLMT #{} moving limits", probe.block),
                &set,
                json!([
                    {"at":format!("{}t",(warmup+1)*cycle),"set":{(min):probe.rate,(max):3.*probe.rate}},
                    {"at":format!("{}t",(scans-1)*cycle),"set":{(min):-3.*probe.rate,(max):-probe.rate}}
                ]),
            );
            continue;
        }
        if pins.inputs.get(&probe.input) != Some(&false) {
            continue;
        }
        set.insert(x.clone(), 0.);
        add(
            format!("AVLMT #{} sweep", probe.block),
            &set,
            json!([
                {"at":format!("{}t",(warmup+1)*cycle),"set":{(x):2.*probe.rate}},
                {"at":format!("{}t",(scans-1)*cycle),"set":{(x):-2.*probe.rate}}
            ]),
        );
    }
    if !bits.is_empty() && bits.len() < usize::BITS as usize && (1usize << bits.len()) <= limit - 1
    {
        for mask in 1..(1usize << bits.len()) - 1 {
            let mut values = high.clone();
            for (i, tag) in bits.iter().enumerate() {
                values.insert((*tag).clone(), f64::from((mask & (1 << i)) != 0));
            }
            add(format!("bits {mask:b}"), &values, json!([]));
        }
    } else {
        for tag in bits.iter().take(limit) {
            let mut one = low.clone();
            one.insert((*tag).clone(), 1.);
            add(format!("{tag} only"), &one, json!([]));
            let mut off = high.clone();
            off.insert((*tag).clone(), 0.);
            add(format!("except {tag}"), &off, json!([]));
        }
    }
    for (tag, values) in analog {
        for v in values {
            if cases.len() >= limit {
                return cases;
            }
            let mut set = high.clone();
            set.insert(tag.clone(), v);
            if set != low
                && !cases
                    .iter()
                    .any(|c| c["set"] == json!(set) && c["events"] == json!([]))
            {
                cases.push(json!({"name":format!("{tag} = {v}"),"set":set,"events":[],
                    "seconds":format!("{}t",(scans-1)*cycle+1)}));
            }
        }
    }
    cases
}

/// Generate a bounded, deterministic set of scenarios, then replay its frozen expectations.
pub fn generate(
    ctx: &SpecContext<'_>,
    station: &str,
    pou: &ApuPou,
    limit: usize,
) -> Result<Generated> {
    ensure!(
        pou.kind == ApuPouKind::Program && !pou.blocks.is_empty(),
        "no runnable program blocks"
    );
    ensure!((3..=128).contains(&limit), "case limit must be 3..128");
    ensure!(ctx.base_cycle_ms > 0, "missing base period");
    let tags = crate::sim::status_tags(ctx.tags, ctx.document, station)?;
    let ctx = &SpecContext {
        tags: &tags,
        ..ctx.clone()
    };
    check_tags(ctx.tags)?;
    ensure!(
        ctx.document
            .pous
            .iter()
            .filter(|p| p.name.to_lowercase() == pou.name.to_lowercase())
            .count()
            == 1,
        "ambiguous program name"
    );
    let pins = pins(pou)?;
    let interface = signature(pou, &pins, ctx)?;
    let cycle = u64::from(pou.cycle.unwrap_or(1).max(1));
    let feedback = names(pins.feedback.iter().copied(), ctx.tags)?;
    let warmup = if feedback.is_empty() { 0 } else { 2 };
    let scans = pins.delay.saturating_add(3).clamp(4, 64) + warmup;
    ensure!(cycle * scans <= 8192, "scan window too large");
    // A spec retains its traces for CSV export. Bound memory for large stations.
    let mut watches = names(pins.outputs.iter().copied(), ctx.tags)?;
    // A downstream selector can hide a change in the limiter, including QS.
    for block in pou.blocks.iter().filter(|b| b.type_id == AVLMT) {
        for slot in 1..=block.outputs.len().min(2) {
            let name = format!("{}:#{}.out{slot}", pou.name, block.index);
            ensure!(
                !ctx.tags.values().any(|t| t.tag.eq_ignore_ascii_case(&name)),
                "ambiguous block watch {name}"
            );
            watches.push(name);
        }
    }
    let samples = (cycle * scans).saturating_mul(watches.len() as u64);
    let budget = (2_000_000 / samples).min(100_000 / (scans * watches.len() as u64));
    let capped = limit.min(budget as usize);
    ensure!(capped >= 3, "too many output samples for a bounded suite");
    let mut notes = BTreeSet::new();
    if capped < limit {
        notes.insert(format!("case limit reduced to {capped} for trace size"));
    }
    let bits = pins.inputs.values().filter(|v| **v).count();
    if bits >= usize::BITS as usize || (1usize << bits) >= capped {
        notes.insert("Boolean combinations sampled within budget".into());
    }
    let upstream = crate::sim::written_points(
        ctx.document,
        &ctx.document
            .pous
            .iter()
            .filter(|p| p.kind == ApuPouKind::Program && p.name != pou.name)
            .map(|p| p.name.clone())
            .collect::<Vec<_>>(),
    );
    for id in upstream {
        if pins.inputs.contains_key(&id) {
            notes.insert(format!(
                "{} is driven by a different program; sampled here as an external input",
                ctx.tags[&id].tag
            ));
        }
    }
    if warmup > 0 {
        notes.insert(format!(
            "Feedback set once at startup (0 or 1), {warmup} unscored scans: {}",
            feedback.join(", ")
        ));
    }
    if pins.inputs.keys().any(|id| matches!(id >> 22, 4 | 5)) {
        notes.insert("ALARM and QUALITY inputs are synthetic status bits sampled independently of point values.".into());
    }
    if pins.delay > scans - warmup - 3 {
        notes.insert("TON exceeds observation window".to_owned());
    }
    if pins.inputs.values().any(|b| !b) {
        notes.insert("Numeric probes are samples, not process limits.".to_owned());
    }
    let mut tests = vec![];
    let mut omitted = vec![];
    let mut first = None;
    let mut varied = false;
    for mut case in scenarios(&pins, ctx.tags, capped, cycle, scans, warmup) {
        // Seed only read/write intersections. Events never force a feedback point.
        for tag in &feedback {
            if case["set"].get(tag).is_none() {
                case["set"][tag] = json!(0.0);
            }
        }
        case["pou"] = json!([pou.name]);
        case["watch"] = json!(watches);
        case["expect"] = json!([]);
        let probe = json!({"exact_pou":true,"tests":[case]});
        let mut run = run_spec(ctx, &probe, None)?;
        let trace = run
            .remove(0)
            .trace
            .context("simulation did not return samples")?;
        if !trace.unsupported.is_empty() {
            anyhow::bail!("unsupported blocks: {:?}", trace.unsupported);
        }
        if let Err(e) = check_trace(&trace) {
            omitted.push(format!("{}: {e}", case["name"]));
            continue;
        }
        notes.extend(trace.notes);
        let mut expected = Vec::new();
        for row in trace
            .rows
            .iter()
            .filter(|r| r.tick % cycle == 0 && r.tick >= warmup * cycle && r.tick < cycle * scans)
        {
            varied |= *first.get_or_insert_with(|| row.values.clone()) != row.values;
            for (tag, v) in trace.columns.iter().zip(&row.values) {
                expected.push(json!({"point":tag,"at":format!("{}ms",row.time_ms),"equals":v}));
            }
        }
        ensure!(!expected.is_empty(), "empty trace");
        case["expect"] = json!(expected);
        case.as_object_mut().unwrap().remove("watch");
        tests.push(case);
    }
    ensure!(
        !tests.is_empty(),
        "no trustworthy scenarios: {}",
        omitted.first().map(String::as_str).unwrap_or("unknown")
    );
    if !varied {
        notes.insert("All sampled outputs remained constant across all cases. Review input reachability and block settings before accepting this baseline.".into());
    }
    let spec = json!({"snet_baseline":{"version":1,"station":station,"interface":interface,"scope":"isolated_program",
        "feedback":feedback,"warmup_scans":warmup},
        "tests":tests});
    // Verify the JSON representation that will actually be distributed.
    let spec: Value = serde_json::from_slice(&serde_json::to_vec(&spec)?)?;
    for outcome in run_spec(ctx, &spec, None)? {
        ensure!(
            outcome.passed && outcome.checks > 0,
            "baseline did not replay: {:?}",
            outcome.failures
        );
    }
    Ok(Generated {
        spec,
        omitted,
        notes: notes.into_iter().collect(),
    })
}
