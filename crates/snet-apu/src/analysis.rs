//! Read-only inspection of a parsed FBD document: `lint` (known pitfalls) and
//! `xref` (who reads / writes a record point).
//!
//! Nothing here touches the project on disk. Both functions work on the
//! [`ApuDocument`] that [`super::inspect_project`] produces, plus an optional
//! record-point table (`packed_index` -> tag) so pins can be named.
//!
//! Pin numbering in the reports is the one `snet apu inspect` prints: `p1` is `EN`
//! (input index 0), `p2` the first real input, and so on. A link into input index `i`
//! has `target_pin == i`.
//!
//! The rules only encode facts that were checked against the vendor block
//! descriptions (`Dodef_0.sfb`) or the project data; anything that depends on
//! unverified controller behaviour is reported as `info`, never `warn`.

use super::render::pin_names;
use super::{ApuBlock, ApuDocument, ApuPin, ApuPinDirection, ApuPinKind, ApuPou, ApuPouKind};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

/// First value of the raw InfoID space; pins below it index `base.db`.
const INFO_ID_BASE: i64 = 0x0100_0000;

/// What the analysis needs to know about one record point.
#[derive(Clone, Debug)]
pub struct TagInfo {
    pub tag: String,
    pub comment: String,
    pub engineering_low: Option<f32>,
    pub engineering_high: Option<f32>,
}

/// Record points keyed by `base.db` packed index (`ApuPin::reference`).
pub type TagMap = HashMap<u32, TagInfo>;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Worth knowing, may be intentional or depends on unverified semantics.
    Info,
    /// Very likely a defect or a trap.
    Warn,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct LintFinding {
    pub rule: &'static str,
    pub severity: Severity,
    pub pou: String,
    pub block: u32,
    pub block_type: String,
    pub message: String,
}

/// Rule ids with a one-line description, for `--help` and docs.
pub const LINT_RULES: &[(&str, &str)] = &[
    (
        "pid-bool-pin-self-output",
        "PID1 的 AM/PS 引脚接了本块自己的输出点（BOOL 引脚被阀位输出驱动）",
    ),
    (
        "pid-ps-constant",
        "PID1 的 PS（正/反作用）是常量，现场改不了作用方向",
    ),
    (
        "pid-range-mismatch",
        "PID1 的 HS/LS 与 PV 记录点的工程量程不一致",
    ),
    (
        "pid-param-linked",
        "PID1 的参数引脚（KP TI TD IS HS LS DE MH ML）接了别的块的输出：只能接常量或记录点，厂商编译器报“MH禁止链接到算法块变量”",
    ),
    (
        "ton-pt-cycles",
        "TON 的 PT 是周期数（每周期 ET+1），不是秒；给出折算后的时间",
    ),
    (
        "mux5-spare-channel",
        "MUX5 的 SEL 不是常量，但有空闲通道是常数 0：SEL 越界会选到 0",
    ),
    (
        "move-passthrough",
        "MOVE 只转手一路值：输出没绑记录点，只用连线送给别的块",
    ),
    ("multi-writer", "同一个记录点（或 FB 内部变量）被多个块输出"),
    ("dangling-point", "引脚引用的记录点不在点表里"),
];

// ---------------------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------------------

/// Block type name, falling back to the stable library ids of the few types the rules use
/// so `lint` still works without `--system-dir`.
fn type_name(block: &ApuBlock) -> String {
    if let Some(name) = &block.type_name {
        return name.clone();
    }
    match block.type_id {
        0 => block
            .instance_of
            .clone()
            .unwrap_or_else(|| "FB实例".to_owned()),
        22 => "MOVE".to_owned(),
        63 => "MULADD".to_owned(),
        72 => "MUX5".to_owned(),
        112 => "TON".to_owned(),
        168 => "PID1".to_owned(),
        other => format!("type#{other}"),
    }
}

fn is_point(pin: &ApuPin) -> bool {
    pin.kind == ApuPinKind::RecordPoint
}

fn point_ref(pin: &ApuPin) -> Option<u32> {
    if is_point(pin) {
        u32::try_from(pin.reference).ok()
    } else {
        None
    }
}

fn tag_name(tags: Option<&TagMap>, pin: &ApuPin) -> String {
    match point_ref(pin) {
        Some(reference) => tags
            .and_then(|map| map.get(&reference))
            .map(|info| info.tag.clone())
            .unwrap_or_else(|| {
                if i64::from(reference) >= INFO_ID_BASE {
                    format!("InfoID 0x{reference:X}")
                } else {
                    format!("点#{reference}")
                }
            }),
        None => String::new(),
    }
}

/// Inputs fed by a link, keyed `(block index, input index)`.
fn linked_inputs(pou: &ApuPou) -> HashSet<(u32, usize)> {
    pou.links
        .iter()
        .map(|link| (link.target_block, usize::from(link.target_pin)))
        .collect()
}

fn is_constant(pin: Option<&ApuPin>) -> Option<f64> {
    pin.filter(|pin| pin.kind == ApuPinKind::Constant)
        .and_then(|pin| pin.value)
}

fn pou_cycle_ms(pou: &ApuPou, base_cycle_ms: Option<u32>) -> Option<f64> {
    Some(f64::from(pou.cycle?) * f64::from(base_cycle_ms?))
}

fn fmt_num(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value}")
    }
}

fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{} s", fmt_num((ms / 100.0).round() / 10.0))
    } else {
        format!("{} ms", fmt_num(ms))
    }
}

// ---------------------------------------------------------------------------------------
// lint
// ---------------------------------------------------------------------------------------

/// Run every rule over every POU. `tags` is optional: without it the point-name rules
/// fall back to `点#n` and the range / dangling-point rules are skipped.
pub fn lint(document: &ApuDocument, tags: Option<&TagMap>) -> Vec<LintFinding> {
    let base_cycle_ms = document.configuration.as_ref().map(|c| c.base_cycle_ms);
    let mut findings = Vec::new();
    for pou in &document.pous {
        let linked = linked_inputs(pou);
        let sources: HashSet<u32> = pou.links.iter().map(|link| link.source_block).collect();
        for block in &pou.blocks {
            let name = type_name(block);
            let mut push = |rule: &'static str, severity: Severity, message: String| {
                findings.push(LintFinding {
                    rule,
                    severity,
                    pou: pou.name.clone(),
                    block: block.index,
                    block_type: name.clone(),
                    message,
                });
            };
            match name.as_str() {
                "PID1" => lint_pid(block, tags, &linked, &mut push),
                "TON" => lint_ton(pou, block, base_cycle_ms, &mut push),
                "MUX5" => lint_mux5(block, &linked, &mut push),
                "MOVE" => lint_move(block, &sources, &mut push),
                _ => {}
            }
            if let Some(tags) = tags {
                for (index, pin) in block.inputs.iter().chain(block.outputs.iter()).enumerate() {
                    let Some(reference) = point_ref(pin) else {
                        continue;
                    };
                    if i64::from(reference) < INFO_ID_BASE && !tags.contains_key(&reference) {
                        let (direction, number) = if index < block.inputs.len() {
                            ("输入", index + 1)
                        } else {
                            ("输出", index - block.inputs.len() + 1)
                        };
                        push(
                            "dangling-point",
                            Severity::Warn,
                            format!(
                                "{direction} p{number} 引用了点表里没有的记录点 点#{reference}"
                            ),
                        );
                    }
                }
            }
        }
    }
    lint_multi_writer(document, tags, &mut findings);
    findings
}

type Push<'a> = dyn FnMut(&'static str, Severity, String) + 'a;

fn lint_pid(
    block: &ApuBlock,
    tags: Option<&TagMap>,
    linked: &HashSet<(u32, usize)>,
    push: &mut Push<'_>,
) {
    // Input indices (EN = 0): SV 1, PV 2, PS 3, AM 4, MV 5, KP 6, TI 7, TD 8, IS 9, HS 10, LS 11,
    // DE 12, MH 13, ML 14. The nine "parameters" (KP..ML) accept only a constant or a record point;
    // the vendor compiler rejects a block output there (verified for MH, 2026-11-15; the others are
    // the same class of pin).
    for (index, label) in [
        (6usize, "KP"),
        (7, "TI"),
        (8, "TD"),
        (9, "IS"),
        (10, "HS"),
        (11, "LS"),
        (12, "DE"),
        (13, "MH"),
        (14, "ML"),
    ] {
        if linked.contains(&(block.index, index)) {
            push(
                "pid-param-linked",
                Severity::Warn,
                format!(
                    "{label}（p{}）接了别的块的输出：PID1 的参数引脚只能接常量或记录点，厂商编译器会报\"{label}禁止链接到算法块变量\"（已实测的是 MH）。要按条件限幅，改在 PID 后面乘一个标志，并用 AM 引脚切手动",
                    index + 1
                ),
            );
        }
    }
    let output = block.outputs.first();
    let output_ref = output.and_then(point_ref);
    for (index, label) in [(3usize, "PS"), (4, "AM")] {
        let Some(pin) = block.inputs.get(index) else {
            continue;
        };
        if let (Some(a), Some(b)) = (point_ref(pin), output_ref) {
            if a == b {
                push(
                    "pid-bool-pin-self-output",
                    Severity::Warn,
                    format!(
                        "{label} 引脚（p{}）接的是本块输出点 {}：{label} 是 BOOL，阀位输出非 0 时按\"真\"处理",
                        index + 1,
                        tag_name(tags, pin)
                    ),
                );
            }
        }
    }
    if let Some(ps) = block.inputs.get(3) {
        if let Some(value) = is_constant(Some(ps)) {
            push(
                "pid-ps-constant",
                Severity::Info,
                format!(
                    "PS（p4）固定为 {}（{}），不能在线改作用方向",
                    fmt_num(value),
                    if value == 0.0 {
                        "反作用"
                    } else {
                        "正作用"
                    }
                ),
            );
        }
    }
    if let (Some(pv), Some(tags)) = (block.inputs.get(2), tags) {
        let range = point_ref(pv)
            .and_then(|reference| tags.get(&reference))
            .and_then(|info| Some((info.engineering_low?, info.engineering_high?, &info.tag)));
        let hs = is_constant(block.inputs.get(10));
        let ls = is_constant(block.inputs.get(11));
        if let (Some((low, high, tag)), Some(hs), Some(ls)) = (range, hs, ls) {
            if (hs - f64::from(high)).abs() > 1e-3 || (ls - f64::from(low)).abs() > 1e-3 {
                push(
                    "pid-range-mismatch",
                    Severity::Info,
                    format!(
                        "HS/LS = {}/{}，而 PV 点 {tag} 的工程量程是 {}/{}（偏差按量程归一化时会放大/缩小，KP 可能已按现状整定，改前先确认）",
                        fmt_num(hs),
                        fmt_num(ls),
                        fmt_num(f64::from(high)),
                        fmt_num(f64::from(low))
                    ),
                );
            }
        }
    }
}

fn lint_ton(pou: &ApuPou, block: &ApuBlock, base_cycle_ms: Option<u32>, push: &mut Push<'_>) {
    // Inputs: EN 0, IN 1, PT 2.
    let Some(pt) = is_constant(block.inputs.get(2)) else {
        return;
    };
    let seconds = match pou_cycle_ms(pou, base_cycle_ms) {
        Some(cycle_ms) => format!(
            "{} × {} = {}",
            fmt_num(pt),
            fmt_ms(cycle_ms),
            fmt_ms(pt * cycle_ms)
        ),
        None => "周期未知，无法折算".to_owned(),
    };
    push(
        "ton-pt-cycles",
        Severity::Info,
        format!(
            "PT={}：厂商说明是\"每周期 ET=ET+1，ET=PT 时 Q=1\"，即 PT 是周期数；{seconds}",
            fmt_num(pt)
        ),
    );
}

fn lint_mux5(block: &ApuBlock, linked: &HashSet<(u32, usize)>, push: &mut Push<'_>) {
    // Inputs: EN 0, SEL 1, IN1..IN5 = 2..=6.
    let sel_constant = is_constant(block.inputs.get(1)).is_some();
    if sel_constant {
        return;
    }
    let used = |slot: usize| -> bool {
        block.inputs.get(slot).is_some_and(|pin| {
            matches!(
                pin.kind,
                ApuPinKind::RecordPoint | ApuPinKind::LocalVariable
            ) || linked.contains(&(block.index, slot))
        })
    };
    let Some(last_used) = (1..=5usize).rev().find(|channel| used(channel + 1)) else {
        return;
    };
    let spare_zero: Vec<usize> = (last_used + 1..=5)
        .filter(|channel| {
            is_constant(block.inputs.get(channel + 1)).is_some_and(|value| value == 0.0)
        })
        .collect();
    if !spare_zero.is_empty() {
        push(
            "mux5-spare-channel",
            Severity::Warn,
            format!(
                "SEL 不是常量，用到 IN1..IN{last_used}；SEL>{last_used} 时会选到常数 0 的 {}（SEL>5 钳到 IN5）",
                spare_zero
                    .iter()
                    .map(|channel| format!("IN{channel}"))
                    .collect::<Vec<_>>()
                    .join("、")
            ),
        );
    }
}

fn lint_move(block: &ApuBlock, sources: &HashSet<u32>, push: &mut Push<'_>) {
    // Inputs: EN 0, IN1..IN8 = 1..=8. Outputs Q1..Q8.
    let in1_used = block
        .inputs
        .get(1)
        .is_some_and(|pin| !matches!(pin.kind, ApuPinKind::Constant | ApuPinKind::Unconnected));
    let others_idle = block
        .inputs
        .iter()
        .skip(2)
        .all(|pin| matches!(pin.kind, ApuPinKind::Constant | ApuPinKind::Unconnected));
    let none_bound = block
        .outputs
        .iter()
        .all(|pin| pin.kind == ApuPinKind::Unconnected);
    if in1_used && others_idle && none_bound && sources.contains(&block.index) {
        push(
            "move-passthrough",
            Severity::Info,
            "只用 IN1，Q 没绑记录点，只靠连线转给别的块——功能上等于把 IN1 直接接到下游引脚（MOVE 的用途是写实时库）"
                .to_owned(),
        );
    }
}

#[derive(Clone, Hash, Eq, PartialEq, Ord, PartialOrd)]
enum WriteKey {
    Point(u32),
    Local(String, &'static str, usize, String),
}

fn lint_multi_writer(
    document: &ApuDocument,
    tags: Option<&TagMap>,
    findings: &mut Vec<LintFinding>,
) {
    let mut writers: BTreeMap<WriteKey, Vec<(String, u32, String, usize)>> = BTreeMap::new();
    for pou in &document.pous {
        for block in &pou.blocks {
            for (index, pin) in block.outputs.iter().enumerate() {
                let key = match pin.kind {
                    ApuPinKind::RecordPoint => match u32::try_from(pin.reference) {
                        Ok(reference) => WriteKey::Point(reference),
                        Err(_) => continue,
                    },
                    ApuPinKind::LocalVariable => match pou.local_variable(pin) {
                        Some(local) => WriteKey::Local(
                            pou.name.clone(),
                            local.section,
                            local.index,
                            local.variable.name.clone(),
                        ),
                        None => continue,
                    },
                    _ => continue,
                };
                writers.entry(key).or_default().push((
                    pou.name.clone(),
                    block.index,
                    type_name(block),
                    index + 1,
                ));
            }
        }
    }
    for (key, list) in writers {
        if list.len() < 2 {
            continue;
        }
        let what = match &key {
            WriteKey::Point(reference) => tags
                .and_then(|map| map.get(reference))
                .map(|info| info.tag.clone())
                .unwrap_or_else(|| format!("点#{reference}")),
            WriteKey::Local(pou_name, section, _, name) => {
                format!("{pou_name} 的 {section} 变量 {name}")
            }
        };
        let places = list
            .iter()
            .map(|(pou, block, ty, out)| format!("{pou}#{block} {ty}.Q{out}"))
            .collect::<Vec<_>>()
            .join("；");
        let (pou, block, block_type, _) = list[0].clone();
        let severity = Severity::Warn;
        findings.push(LintFinding {
            rule: "multi-writer",
            severity,
            pou,
            block,
            block_type,
            message: format!("{what} 被 {} 处输出：{places}（同一周期里后执行的覆盖先执行的，结果取决于执行顺序）", list.len()),
        });
    }
}

// ---------------------------------------------------------------------------------------
// xref
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct XrefHit {
    pub pou: String,
    pub pou_kind: ApuPouKind,
    pub block: u32,
    pub block_type: String,
    /// `p<n>` for inputs (`p1` = EN), `Q<n>` for outputs.
    pub pin: String,
    pub pin_name: String,
    pub negated: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct XrefEntry {
    pub reference: u32,
    pub tag: Option<String>,
    pub comment: Option<String>,
    /// Blocks that read the point (it is bound to one of their inputs).
    pub reads: Vec<XrefHit>,
    /// Blocks that write it (it is bound to one of their outputs).
    pub writes: Vec<XrefHit>,
}

/// Which record points a query selects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum XrefMatch {
    /// Case-insensitive whole tag, or a hex InfoID such as `0x1400071`.
    Exact,
    /// Case-insensitive substring of the tag or its comment.
    Contains,
}

fn parse_info_id(query: &str) -> Option<u32> {
    let digits = query
        .strip_prefix("0x")
        .or_else(|| query.strip_prefix("0X"))?;
    u32::from_str_radix(digits, 16).ok()
}

/// Every pin of every POU bound to the record points selected by `queries`.
pub fn xref(
    document: &ApuDocument,
    tags: Option<&TagMap>,
    queries: &[String],
    mode: XrefMatch,
) -> Vec<XrefEntry> {
    let selects = |reference: u32| -> bool {
        let info = tags.and_then(|map| map.get(&reference));
        queries.iter().any(|query| {
            if let Some(id) = parse_info_id(query) {
                return id == reference;
            }
            let needle = query.to_lowercase();
            match (mode, info) {
                (XrefMatch::Exact, Some(info)) => info.tag.to_lowercase() == needle,
                (XrefMatch::Contains, Some(info)) => {
                    info.tag.to_lowercase().contains(&needle)
                        || info.comment.to_lowercase().contains(&needle)
                }
                _ => false,
            }
        })
    };
    let mut entries: BTreeMap<u32, XrefEntry> = BTreeMap::new();
    for pou in &document.pous {
        for block in &pou.blocks {
            let (input_names, output_names) = pin_names(block, Some(document));
            let ty = type_name(block);
            for (direction, pins, names) in [
                (ApuPinDirection::Input, &block.inputs, &input_names),
                (ApuPinDirection::Output, &block.outputs, &output_names),
            ] {
                for (index, pin) in pins.iter().enumerate() {
                    let Some(reference) = point_ref(pin) else {
                        continue;
                    };
                    if !selects(reference) {
                        continue;
                    }
                    let (pin_label, name_index) = match direction {
                        ApuPinDirection::Input => (format!("p{}", index + 1), index),
                        ApuPinDirection::Output => (format!("Q{}", index + 1), index),
                    };
                    let hit = XrefHit {
                        pou: pou.name.clone(),
                        pou_kind: pou.kind,
                        block: block.index,
                        block_type: ty.clone(),
                        pin: pin_label,
                        pin_name: names.get(name_index).cloned().unwrap_or_default(),
                        negated: pin.negated,
                    };
                    let entry = entries.entry(reference).or_insert_with(|| {
                        let info = tags.and_then(|map| map.get(&reference));
                        XrefEntry {
                            reference,
                            tag: info.map(|info| info.tag.clone()),
                            comment: info
                                .map(|info| info.comment.clone())
                                .filter(|comment| !comment.is_empty()),
                            reads: Vec::new(),
                            writes: Vec::new(),
                        }
                    });
                    match direction {
                        ApuPinDirection::Input => entry.reads.push(hit),
                        ApuPinDirection::Output => entry.writes.push(hit),
                    }
                }
            }
        }
    }
    entries.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ApuConfiguration, ApuLink, ApuVariable, ApuVariableSection};

    fn pin(
        direction: ApuPinDirection,
        kind: ApuPinKind,
        reference: i64,
        value: Option<f64>,
    ) -> ApuPin {
        ApuPin {
            direction,
            negated: false,
            kind,
            kind_code: 0,
            reference,
            info_id: None,
            type_code: 0,
            value,
            comment: String::new(),
        }
    }

    fn constant(value: f64) -> ApuPin {
        pin(ApuPinDirection::Input, ApuPinKind::Constant, 0, Some(value))
    }

    fn point_in(reference: i64) -> ApuPin {
        pin(
            ApuPinDirection::Input,
            ApuPinKind::RecordPoint,
            reference,
            None,
        )
    }

    fn point_out(reference: i64) -> ApuPin {
        pin(
            ApuPinDirection::Output,
            ApuPinKind::RecordPoint,
            reference,
            None,
        )
    }

    fn open_out() -> ApuPin {
        pin(ApuPinDirection::Output, ApuPinKind::Unconnected, 0, None)
    }

    fn open_in() -> ApuPin {
        pin(ApuPinDirection::Input, ApuPinKind::Unconnected, 0, None)
    }

    fn block(index: u32, name: &str, inputs: Vec<ApuPin>, outputs: Vec<ApuPin>) -> ApuBlock {
        ApuBlock {
            index,
            network: 0,
            type_id: 1,
            type_name: Some(name.to_owned()),
            type_name_zh: None,
            instance_of: None,
            instance_number: None,
            label: String::new(),
            x: 0,
            y: 0,
            inputs,
            outputs,
            condition: None,
        }
    }

    fn pou(name: &str, blocks: Vec<ApuBlock>, links: Vec<ApuLink>) -> ApuPou {
        ApuPou {
            kind: ApuPouKind::Program,
            name: name.to_owned(),
            number: 9,
            header_id: 0x10001,
            version: None,
            cycle: Some(10),
            attribute_id: None,
            description: String::new(),
            blocks,
            links,
            labels: Vec::new(),
            variable_slots: None,
            variables: Vec::<ApuVariableSection>::new(),
            language: Some("FBD".to_owned()),
            st_source: None,
            execution_order: Vec::new(),
        }
    }

    fn document(pous: Vec<ApuPou>) -> ApuDocument {
        ApuDocument {
            format_version: "4.1".to_owned(),
            configuration: Some(ApuConfiguration {
                name: String::new(),
                base_cycle_ms: 50,
                arith_id_count: 0,
                arith_entry_count: 0,
                saved_at: None,
                saved_at_unix: None,
                project_id: None,
                project_id_hex: None,
                options: Vec::new(),
                extra: Vec::new(),
            }),
            pous,
            unknown_records: BTreeMap::new(),
        }
    }

    fn tags() -> TagMap {
        let mut map = TagMap::new();
        for (index, tag, low, high) in [
            (10u32, "TAG0301", Some(0.0f32), Some(100.0f32)),
            (11, "TAG0702", Some(0.0), Some(15.0)),
            (12, "TAG0101_SV", None, None),
        ] {
            map.insert(
                index,
                TagInfo {
                    tag: tag.to_owned(),
                    comment: format!("{tag} 注释"),
                    engineering_low: low,
                    engineering_high: high,
                },
            );
        }
        map
    }

    fn pid(index: u32, am: ApuPin, ps: ApuPin, out: i64) -> ApuBlock {
        block(
            index,
            "PID1",
            vec![
                constant(1.0),
                open_in(),
                point_in(11),
                ps,
                am,
                open_in(),
                open_in(),
                open_in(),
                open_in(),
                constant(100.0),
                constant(100.0),
                constant(0.0),
                constant(0.0),
                constant(100.0),
                constant(0.0),
            ],
            vec![point_out(out)],
        )
    }

    fn rules(findings: &[LintFinding], rule: &str) -> usize {
        findings
            .iter()
            .filter(|finding| finding.rule == rule)
            .count()
    }

    #[test]
    fn pid_parameter_pin_fed_by_a_block_output_is_flagged() {
        let link_to = |pin: u16| ApuLink {
            id: 1,
            source_block: 7,
            target_block: 1,
            target_pin: pin,
            kind_code: 0,
            points: Vec::new(),
        };
        let blocks = || vec![pid(1, point_in(10), constant(1.0), 10)];
        // MH is input index 13; AM (4) and SV (1) are not parameter pins.
        let doc = document(vec![pou("P", blocks(), vec![link_to(13)])]);
        let findings = lint(&doc, Some(&tags()));
        assert_eq!(rules(&findings, "pid-param-linked"), 1);
        let finding = findings
            .iter()
            .find(|f| f.rule == "pid-param-linked")
            .unwrap();
        assert!(finding.message.contains("MH"), "{}", finding.message);
        assert_eq!(finding.severity, Severity::Warn);
        for pin in [1u16, 4, 5] {
            let doc = document(vec![pou("P", blocks(), vec![link_to(pin)])]);
            assert_eq!(rules(&lint(&doc, None), "pid-param-linked"), 0, "pin {pin}");
        }
        for pin in [6u16, 14] {
            let doc = document(vec![pou("P", blocks(), vec![link_to(pin)])]);
            assert_eq!(rules(&lint(&doc, None), "pid-param-linked"), 1, "pin {pin}");
        }
    }

    #[test]
    fn pid_am_wired_to_own_output_is_a_warning() {
        let doc = document(vec![pou(
            "P",
            vec![pid(1, point_in(10), constant(1.0), 10)],
            Vec::new(),
        )]);
        let findings = lint(&doc, Some(&tags()));
        assert_eq!(rules(&findings, "pid-bool-pin-self-output"), 1);
        let finding = findings
            .iter()
            .find(|f| f.rule == "pid-bool-pin-self-output")
            .unwrap();
        assert_eq!(finding.severity, Severity::Warn);
        assert!(finding.message.contains("AM"));
        assert!(finding.message.contains("TAG0301"));
        // PS is a constant 1 -> an info finding, and HS/LS (100/0) disagree with PV 0..15.
        assert_eq!(rules(&findings, "pid-ps-constant"), 1);
        assert_eq!(rules(&findings, "pid-range-mismatch"), 1);
    }

    #[test]
    fn pid_with_separate_am_point_is_clean_of_warnings() {
        let doc = document(vec![pou(
            "P",
            vec![pid(1, point_in(12), point_in(12), 10)],
            Vec::new(),
        )]);
        let findings = lint(&doc, Some(&tags()));
        assert_eq!(rules(&findings, "pid-bool-pin-self-output"), 0);
        assert_eq!(rules(&findings, "pid-ps-constant"), 0);
    }

    #[test]
    fn ton_pt_is_converted_from_cycles() {
        let ton = block(
            1,
            "TON",
            vec![constant(1.0), open_in(), constant(20.0)],
            vec![open_out(), open_out()],
        );
        let doc = document(vec![pou("P", vec![ton], Vec::new())]);
        let findings = lint(&doc, None);
        let finding = findings.iter().find(|f| f.rule == "ton-pt-cycles").unwrap();
        // cycle 10 x base 50 ms = 500 ms; 20 cycles = 10 s.
        assert!(finding.message.contains("10 s"), "{}", finding.message);
        assert!(finding.message.contains("500 ms"), "{}", finding.message);
    }

    #[test]
    fn mux5_spare_zero_channels_are_flagged_only_when_sel_is_variable() {
        let make = |sel: ApuPin| {
            block(
                1,
                "MUX5",
                vec![
                    constant(1.0),
                    sel,
                    point_in(12),
                    open_in(),
                    constant(0.0),
                    constant(0.0),
                    constant(0.0),
                ],
                vec![open_out()],
            )
        };
        // IN1 is a point; the link feeds IN2 (input index 3), IN3..IN5 are constants 0.
        let links = vec![ApuLink {
            id: 1,
            source_block: 7,
            target_block: 1,
            target_pin: 3,
            kind_code: 0,
            points: Vec::new(),
        }];
        let doc = document(vec![pou("P", vec![make(open_in())], links.clone())]);
        let findings = lint(&doc, None);
        let finding = findings
            .iter()
            .find(|f| f.rule == "mux5-spare-channel")
            .unwrap();
        assert!(finding.message.contains("IN3"), "{}", finding.message);

        let doc = document(vec![pou("P", vec![make(constant(2.0))], links)]);
        assert_eq!(rules(&lint(&doc, None), "mux5-spare-channel"), 0);
    }

    #[test]
    fn passthrough_move_needs_a_downstream_link_and_no_bound_output() {
        let mv = |outputs: Vec<ApuPin>| {
            let mut inputs = vec![constant(1.0), point_in(12)];
            inputs.extend((0..7).map(|_| constant(0.0)));
            block(2, "MOVE", inputs, outputs)
        };
        let links = vec![ApuLink {
            id: 1,
            source_block: 2,
            target_block: 1,
            target_pin: 1,
            kind_code: 0,
            points: Vec::new(),
        }];
        let doc = document(vec![pou("P", vec![mv(vec![open_out(); 8])], links.clone())]);
        assert_eq!(rules(&lint(&doc, None), "move-passthrough"), 1);

        // A MOVE whose Q1 writes a record point is a real write, not a pass-through.
        let mut bound = vec![open_out(); 8];
        bound[0] = point_out(12);
        let doc = document(vec![pou("P", vec![mv(bound)], links)]);
        assert_eq!(rules(&lint(&doc, None), "move-passthrough"), 0);
    }

    #[test]
    fn two_blocks_writing_one_point_is_a_warning() {
        let writer = |index: u32| {
            block(
                index,
                "MOVE",
                vec![constant(1.0), constant(1.0)],
                vec![point_out(12)],
            )
        };
        let doc = document(vec![
            pou("A", vec![writer(1)], Vec::new()),
            pou("B", vec![writer(1)], Vec::new()),
        ]);
        let findings = lint(&doc, Some(&tags()));
        let finding = findings.iter().find(|f| f.rule == "multi-writer").unwrap();
        assert!(finding.message.contains("TAG0101_SV"));
        assert!(finding.message.contains("A#1") && finding.message.contains("B#1"));
    }

    #[test]
    fn two_writers_of_one_fb_variable_are_flagged_by_area_and_zero_based_index() {
        let local = |kind_code: i64, reference: i64| {
            let mut p = pin(
                ApuPinDirection::Output,
                ApuPinKind::LocalVariable,
                reference,
                None,
            );
            p.kind_code = kind_code;
            p
        };
        let writer = |index, name: &str, kind_code, reference| {
            block(
                index,
                name,
                vec![constant(1.0)],
                vec![local(kind_code, reference)],
            )
        };
        let var = |name: &str| ApuVariable {
            name: name.to_owned(),
            address: None,
            data_type: Some("BOOL".to_owned()),
            retain: false,
            initial: None,
            comment: None,
        };
        let mut fb = pou(
            "MotorA",
            vec![
                writer(1, "DVDRV", 5, 0), // VAR_OUTPUT[0] = DVDO
                writer(2, "OR6", 5, 0),   // the same variable again
                writer(3, "OR6", 6, 0),   // VAR_TEMP[0]: a different variable, no clash
                writer(4, "OR6", 5, 1),   // VAR_OUTPUT[1] = SRDO
            ],
            Vec::new(),
        );
        fb.variables = vec![
            ApuVariableSection {
                kind: "VAR_TEMP".to_owned(),
                variables: vec![var("_OM_")],
            },
            ApuVariableSection {
                kind: "VAR_OUTPUT".to_owned(),
                variables: vec![var("DVDO"), var("SRDO")],
            },
        ];
        let findings = lint(&document(vec![fb]), None);
        let hits: Vec<_> = findings
            .iter()
            .filter(|f| f.rule == "multi-writer")
            .collect();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].severity, Severity::Warn);
        assert!(
            hits[0].message.contains("VAR_OUTPUT 变量 DVDO"),
            "{}",
            hits[0].message
        );
        assert!(hits[0].message.contains("MotorA#1 DVDRV.Q1"));
    }

    #[test]
    fn dangling_point_only_when_a_point_table_is_given() {
        let blk = block(
            1,
            "MOVE",
            vec![constant(1.0), point_in(999)],
            vec![open_out()],
        );
        let doc = document(vec![pou("P", vec![blk], Vec::new())]);
        assert_eq!(rules(&lint(&doc, Some(&tags())), "dangling-point"), 1);
        assert_eq!(rules(&lint(&doc, None), "dangling-point"), 0);
    }

    #[test]
    fn xref_separates_reads_from_writes_and_matches_info_ids() {
        let reader = block(
            1,
            "PID1",
            vec![constant(1.0), point_in(12)],
            vec![open_out()],
        );
        let writer = block(
            2,
            "MOVE",
            vec![constant(1.0), constant(1.0)],
            vec![point_out(12)],
        );
        let raw = block(
            3,
            "MOVE",
            vec![constant(1.0), point_in(0x0140_0071)],
            vec![open_out()],
        );
        let doc = document(vec![pou("P", vec![reader, writer, raw], Vec::new())]);

        let found = xref(
            &doc,
            Some(&tags()),
            &["tag0101_sv".to_owned()],
            XrefMatch::Exact,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].tag.as_deref(), Some("TAG0101_SV"));
        assert_eq!(found[0].reads.len(), 1);
        assert_eq!(found[0].reads[0].pin, "p2");
        assert_eq!(found[0].writes.len(), 1);
        assert_eq!(found[0].writes[0].pin, "Q1");

        let by_comment = xref(
            &doc,
            Some(&tags()),
            &["注释".to_owned()],
            XrefMatch::Contains,
        );
        assert_eq!(by_comment.len(), 3 - 2); // only TAG0101_SV is referenced

        let raw_id = xref(
            &doc,
            Some(&tags()),
            &["0x1400071".to_owned()],
            XrefMatch::Exact,
        );
        assert_eq!(raw_id.len(), 1);
        assert!(raw_id[0].tag.is_none());
        assert_eq!(raw_id[0].reads[0].block, 3);
    }
}
