//! Scripted tests of a project's algorithms: `snet apu test`.
//!
//! A spec file (JSON) lives next to the project, not in this repository, and says nothing about snet
//! itself: it drives the offline simulator ([`super::sim`]) with a scenario and checks what the
//! project's own programs produce.
//!
//! ```json
//! {
//!   "pou": ["CALC", "PRG001"],
//!   "common": { "set": { "TAG1001_K": 2.6 } },
//!   "tests": [{
//!     "name": "flow follows the scale",
//!     "set": { "TAG1001_EN": 1, "LOOP01_F": 10 },
//!     "events": [{ "at": "30s", "set": { "LOOP01_F": 20 } }],
//!     "plants": [{ "out": "TAG0201", "in": "TAG0101", "gain": 0.15, "tau": "8s", "delay": "2s" }],
//!     "seconds": 120,
//!     "expect": [
//!       { "point": "TAG0110_SV", "at": "60s", "approx": 15, "tol": 0.1 },
//!       { "point": "TAG1001_ALM", "from": "20s", "equals": 0 }
//!     ]
//!   }]
//! }
//! ```
//!
//! An expectation names a `point`, a time (`at`, or a window `from`..`to`, defaulting to the whole
//! run; every sample in a window must pass) and one or more conditions: `equals`, `approx` with `tol`
//! (default 0.01), `between: [lo, hi]`, `min`, `max`. `"watch": ["TAG", ...]` adds columns to the CSV
//! export without checking them. Times are `30s`, `500ms`, `2m`, `40t`
//! (base cycles) or a bare number of seconds.

use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

use super::analysis::TagMap;
use super::sim::{
    simulate, tag_index, DelayMode, DotUnit, Event, FbOrder, OrderMode, Plant, SimRequest,
    UnitOrder, Watch,
};
use super::{ApuDocument, ApuPouKind};

#[derive(Clone)]
pub struct SpecContext<'a> {
    pub document: &'a ApuDocument,
    pub tags: &'a TagMap,
    pub units: Option<&'a UnitOrder>,
    pub base_cycle_ms: u32,
    /// Values every test starts from before its own `set` (the declared inputs of a subprogram
    /// under test, see `sim::function_block_harness`).
    pub defaults: Vec<(u32, f64)>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct TestOutcome {
    pub name: String,
    pub passed: bool,
    pub checks: usize,
    pub failures: Vec<String>,
    /// Every base cycle of the run (expected and watched points), for CSV export.
    #[serde(skip)]
    pub trace: Option<super::sim::SimResult>,
}

fn time_ticks(value: &Value, base_cycle_ms: u32) -> Result<u64> {
    let text = match value {
        Value::Number(n) => format!("{n}s"),
        Value::String(s) => s.trim().to_owned(),
        other => bail!("bad time {other}"),
    };
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number
        .parse()
        .with_context(|| format!("bad time {text:?}; use 30s, 500ms, 2m or 40t"))?;
    let ms = match unit.trim() {
        "t" | "tick" | "ticks" => return Ok(number.round() as u64),
        "ms" => number,
        "" | "s" => number * 1000.0,
        "m" | "min" => number * 60_000.0,
        other => bail!("bad time unit {other:?} in {text:?}"),
    };
    Ok((ms / f64::from(base_cycle_ms)).round() as u64)
}

fn seconds(value: &Value, base_cycle_ms: u32) -> Result<f64> {
    Ok(time_ticks(value, base_cycle_ms)? as f64 * f64::from(base_cycle_ms) / 1000.0)
}

fn number(value: &Value, what: &str) -> Result<f64> {
    value
        .as_f64()
        .with_context(|| format!("{what}: expected a number"))
}

fn merge_set(into: &mut BTreeMap<String, f64>, value: Option<&Value>, what: &str) -> Result<()> {
    if let Some(map) = value.and_then(Value::as_object) {
        for (name, v) in map {
            into.insert(name.clone(), number(v, &format!("{what}.{name}"))?);
        }
    }
    Ok(())
}

/// When the only `--pou` names a function block (子程序) exactly, wrap it in a test program
/// (`sim::function_block_harness`): its pins become virtual points `<FB>.<VAR>`.
pub fn subprogram_harness(
    document: &super::ApuDocument,
    tags: &super::analysis::TagMap,
    pou_filters: &[String],
) -> Result<Option<super::sim::FunctionBlockHarness>> {
    let is_fb = |name: &str| {
        document.pous.iter().any(|p| {
            p.kind == super::ApuPouKind::FunctionBlock && p.name.eq_ignore_ascii_case(name)
        })
    };
    let Some(fb) = pou_filters.iter().find(|f| is_fb(f)) else {
        return Ok(None);
    };
    anyhow::ensure!(
        pou_filters.len() == 1,
        "{fb} is a subprogram (function block); it is simulated on its own, give it as the only --pou"
    );
    // 10 base cycles = 500 ms, the editor's default program period.
    Ok(Some(super::sim::function_block_harness(
        document, tags, fb, 10,
    )?))
}

/// Shared by explicit CLI tests and post-edit regression checks.
pub fn run_file(
    dataset: &super::ApuDataset,
    tags: &TagMap,
    spec: &std::path::Path,
    only: Option<&str>,
) -> Result<Vec<TestOutcome>> {
    use std::fs;
    let document = &dataset.document;
    let base_cycle_ms = document
        .configuration
        .as_ref()
        .map(|c| c.base_cycle_ms)
        .filter(|ms| *ms > 0)
        .context("the project has no base cycle")?;
    let units = fs::read(dataset.source.join("ArithID.def"))
        .ok()
        .and_then(|bytes| UnitOrder::parse(&bytes).ok());
    let text = fs::read_to_string(spec)?;
    let mut value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| anyhow::anyhow!("{}: {error}", spec.display()))?;
    // `"pou": ["LPF"]` naming a subprogram: test it on its own through a generated program.
    let named: Vec<String> = value
        .get("pou")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    if let Some(meta) = value.get("snet_baseline") {
        ensure!(
            meta["station"] == dataset.directory.split('/').next().unwrap_or_default(),
            "wrong station for generated tests"
        );
    }
    let extended = super::sim::status_tags(
        tags,
        document,
        dataset.directory.split('/').next().unwrap_or_default(),
    )?;
    let tags = extended.as_ref();
    let harness = subprogram_harness(document, tags, &named)?;
    if let Some(h) = &harness {
        value["pou"] = serde_json::json!([h.program]);
    }
    let context = match &harness {
        Some(h) => SpecContext {
            document: &h.document,
            tags: &h.tags,
            units: units.as_ref(),
            base_cycle_ms,
            defaults: h.defaults.clone(),
        },
        None => SpecContext {
            document,
            tags,
            units: units.as_ref(),
            base_cycle_ms,
            defaults: Vec::new(),
        },
    };
    let outcomes = run_spec(&context, &value, only)?;
    anyhow::ensure!(!outcomes.is_empty(), "no test ran (check --only)");
    Ok(outcomes)
}

/// Run every test of `spec` (or only those whose name contains `only`).
pub fn run_spec(
    context: &SpecContext<'_>,
    spec: &Value,
    only: Option<&str>,
) -> Result<Vec<TestOutcome>> {
    let baseline = spec.get("snet_baseline");
    let tags = super::sim::status_tags(
        context.tags,
        context.document,
        baseline
            .and_then(|m| m["station"].as_str())
            .unwrap_or_default(),
    )?;
    let context = &SpecContext {
        tags: &tags,
        ..context.clone()
    };
    if let Some(meta) = baseline {
        super::regression::check_baseline(meta, context)?;
    }
    let index = tag_index(context.tags);
    let point = |name: &str| -> Result<u32> {
        index
            .get(&name.to_lowercase())
            .copied()
            .with_context(|| format!("unknown record point {name:?}"))
    };
    let programs: Vec<&str> = context
        .document
        .pous
        .iter()
        .filter(|p| p.kind == ApuPouKind::Program)
        .map(|p| p.name.as_str())
        .collect();
    let resolve_pous = |value: Option<&Value>| -> Result<Vec<String>> {
        let mut out = Vec::new();
        for item in value.and_then(Value::as_array).into_iter().flatten() {
            let needle = item.as_str().context("pou: expected names")?.to_lowercase();
            let hits: Vec<&&str> = programs
                .iter()
                .filter(|p| {
                    if baseline.is_some() || spec["exact_pou"] == true {
                        p.to_lowercase() == needle
                    } else {
                        p.to_lowercase().contains(&needle)
                    }
                })
                .collect();
            ensure!(!hits.is_empty(), "no program matches {needle:?}");
            for hit in hits {
                if !out.iter().any(|o| o == hit) {
                    out.push((*hit).to_owned());
                }
            }
        }
        Ok(out)
    };

    let default_pous = spec.get("pou");
    let common = spec.get("common");
    let tests = spec
        .get("tests")
        .and_then(Value::as_array)
        .context("the spec needs a \"tests\" array")?;

    let mut outcomes = Vec::new();
    for (n, test) in tests.iter().enumerate() {
        let name = test
            .get("name")
            .and_then(Value::as_str)
            .map_or_else(|| format!("test {}", n + 1), str::to_owned);
        if only.is_some_and(|o| !name.to_lowercase().contains(&o.to_lowercase())) {
            continue;
        }
        let outcome = run_one(
            context,
            &name,
            test,
            common,
            test.get("pou")
                .or(common.and_then(|c| c.get("pou")))
                .or(default_pous),
            &point,
            &resolve_pous,
        )?;
        if baseline.is_some() {
            let trace = outcome.trace.as_ref().context("missing simulation trace")?;
            super::regression::check_trace(trace)?;
            ensure!(
                outcome.checks != 0 || !outcome.passed,
                "empty generated expectations"
            );
        }
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

#[allow(clippy::too_many_arguments)]
fn run_one(
    context: &SpecContext<'_>,
    name: &str,
    test: &Value,
    common: Option<&Value>,
    pou: Option<&Value>,
    point: &dyn Fn(&str) -> Result<u32>,
    resolve_pous: &dyn Fn(Option<&Value>) -> Result<Vec<String>>,
) -> Result<TestOutcome> {
    let base = context.base_cycle_ms;
    let wrap = |e: anyhow::Error| e.context(format!("test {name:?}"));

    let mut set = BTreeMap::new();
    merge_set(&mut set, common.and_then(|c| c.get("set")), "common.set").map_err(wrap)?;
    merge_set(&mut set, test.get("set"), "set").map_err(wrap)?;
    let mut events = Vec::new();
    for source in [common.and_then(|c| c.get("events")), test.get("events")] {
        for event in source.and_then(Value::as_array).into_iter().flatten() {
            let at = event
                .get("at")
                .context("an event needs \"at\"")
                .map_err(wrap)?;
            let tick = time_ticks(at, base).map_err(wrap)?;
            let mut values = BTreeMap::new();
            merge_set(&mut values, event.get("set"), "event.set").map_err(wrap)?;
            for (tag, value) in values {
                events.push(Event {
                    tick,
                    point: point(&tag).map_err(wrap)?,
                    value,
                });
            }
        }
    }
    let mut plants = Vec::new();
    for source in [common.and_then(|c| c.get("plants")), test.get("plants")] {
        for p in source.and_then(Value::as_array).into_iter().flatten() {
            let text = |key: &str| -> Result<&str> {
                p.get(key)
                    .and_then(Value::as_str)
                    .with_context(|| format!("a plant needs \"{key}\""))
            };
            let opt = |key: &str, default: f64| -> Result<f64> {
                p.get(key).map_or(Ok(default), |v| number(v, key))
            };
            let time =
                |key: &str| -> Result<f64> { p.get(key).map_or(Ok(0.0), |v| seconds(v, base)) };
            plants.push(
                (|| -> Result<Plant> {
                    Ok(Plant {
                        output: point(text("out")?)?,
                        input: point(text("in")?)?,
                        gain: opt("gain", 1.0)?,
                        bias: opt("bias", 0.0)?,
                        tau_s: time("tau")?,
                        delay_s: time("delay")?,
                        initial: opt("initial", 0.0)?,
                        min: opt("min", f64::NEG_INFINITY)?,
                        max: opt("max", f64::INFINITY)?,
                    })
                })()
                .map_err(wrap)?,
            );
        }
    }

    let expects = test
        .get("expect")
        .and_then(Value::as_array)
        .context("a test needs an \"expect\" array")
        .map_err(wrap)?;
    let mut columns: Vec<String> = Vec::new();
    for e in expects {
        let tag = e
            .get("point")
            .and_then(Value::as_str)
            .context("an expectation needs \"point\"")
            .map_err(wrap)?;
        if !columns.iter().any(|c| c.eq_ignore_ascii_case(tag)) {
            columns.push(tag.to_owned());
        }
    }
    for w in test
        .get("watch")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let tag = w
            .as_str()
            .context("watch: expected point names")
            .map_err(wrap)?;
        if !columns.iter().any(|c| c.eq_ignore_ascii_case(tag)) {
            columns.push(tag.to_owned());
        }
    }
    let watches = columns
        .iter()
        .map(|c| {
            let watch = match point(c) {
                Ok(id) => Watch::Point(id),
                Err(error) => {
                    let Some((pou, pin)) = c.rsplit_once(":#") else {
                        return Err(error);
                    };
                    let Some((block, out)) = pin.split_once(".out") else {
                        return Err(error);
                    };
                    Watch::BlockOut {
                        pou: pou.to_owned(),
                        block: block.parse().context("invalid block index")?,
                        out: out.parse().context("invalid output index")?,
                    }
                }
            };
            Ok((c.clone(), watch))
        })
        .collect::<Result<Vec<_>>>()
        .map_err(wrap)?;
    let duration = test
        .get("seconds")
        .map_or(Ok(60.0), |v| seconds(v, base))
        .map_err(wrap)?;
    ensure!(duration > 0.0, "test {name:?}: seconds must be positive");
    let ticks = (duration * 1000.0 / f64::from(base)).ceil() as u64;

    let pous = resolve_pous(pou).map_err(wrap)?;
    let request = SimRequest {
        document: context.document,
        pous,
        tags: Some(context.tags),
        units: context.units,
        order: OrderMode::Unit,
        fb_order: FbOrder::File,
        delay: DelayMode::Current,
        dot: DotUnit::Seconds,
        initial: context
            .defaults
            .iter()
            .copied()
            .map(Ok)
            .chain(set.iter().map(|(tag, v)| Ok((point(tag)?, *v))))
            .collect::<Result<Vec<_>>>()
            .map_err(wrap)?,
        events,
        plants,
        watches,
        ticks,
        every: 1,
    };
    let result = simulate(&request).map_err(wrap)?;

    let mut failures = Vec::new();
    let mut checks = 0usize;
    for (n, e) in expects.iter().enumerate() {
        let tag = e["point"].as_str().unwrap_or_default();
        let column = columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(tag))
            .unwrap_or(0);
        let (from, to) = if let Some(at) = e.get("at") {
            let tick = time_ticks(at, base).map_err(wrap)?;
            (tick, tick)
        } else {
            let from = e
                .get("from")
                .map_or(Ok(0), |v| time_ticks(v, base))
                .map_err(wrap)?;
            let to = e
                .get("to")
                .map_or(Ok(ticks), |v| time_ticks(v, base))
                .map_err(wrap)?;
            (from, to)
        };
        let samples: Vec<_> = result
            .rows
            .iter()
            .filter(|r| r.tick >= from && (r.tick <= to || e.get("at").is_some()))
            .take(if e.get("at").is_some() { 1 } else { usize::MAX })
            .collect();
        let label = format!("expect #{} {tag}", n + 1);
        if samples.is_empty() {
            failures.push(format!(
                "{label}: no sample in the window (run is {duration} s)"
            ));
            continue;
        }
        let tol = e
            .get("tol")
            .map_or(Ok(0.01), |v| number(v, "tol"))
            .map_err(wrap)?;
        for sample in samples {
            let when = sample.time_ms as f64 / 1000.0;
            checks += 1;
            let Some(value) = sample.values.get(column).copied().flatten() else {
                failures.push(format!("{label} at {when} s: value is unknown (?)"));
                break;
            };
            let mut bad = Vec::new();
            if let Some(v) = e.get("equals") {
                let want = number(v, "equals").map_err(wrap)?;
                if (value - want).abs() > 1e-9 {
                    bad.push(format!("expected = {want}"));
                }
            }
            if let Some(v) = e.get("approx") {
                let want = number(v, "approx").map_err(wrap)?;
                if (value - want).abs() > tol {
                    bad.push(format!("expected {want} ± {tol}"));
                }
            }
            if let Some(pair) = e.get("between").and_then(Value::as_array) {
                ensure!(pair.len() == 2, "{label}: between needs [lo, hi]");
                let (lo, hi) = (
                    number(&pair[0], "between").map_err(wrap)?,
                    number(&pair[1], "between").map_err(wrap)?,
                );
                if value < lo || value > hi {
                    bad.push(format!("expected in [{lo}, {hi}]"));
                }
            }
            if let Some(v) = e.get("min") {
                let want = number(v, "min").map_err(wrap)?;
                if value < want {
                    bad.push(format!("expected >= {want}"));
                }
            }
            if let Some(v) = e.get("max") {
                let want = number(v, "max").map_err(wrap)?;
                if value > want {
                    bad.push(format!("expected <= {want}"));
                }
            }
            if !bad.is_empty() {
                failures.push(format!(
                    "{label} at {when} s: got {value}, {}",
                    bad.join(", ")
                ));
                break; // first violation per expectation
            }
        }
    }
    Ok(TestOutcome {
        name: name.to_owned(),
        passed: failures.is_empty(),
        checks,
        failures,
        trace: Some(result),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_accept_units_and_bare_seconds() {
        let v = |s: &str| time_ticks(&Value::String(s.to_owned()), 50).unwrap();
        assert_eq!(v("30s"), 600);
        assert_eq!(v("500ms"), 10);
        assert_eq!(v("2m"), 2400);
        assert_eq!(v("40t"), 40);
        assert_eq!(time_ticks(&serde_json::json!(1.5), 50).unwrap(), 30);
    }
}
