//! Semantic diff of two parsed FBD documents (`snet apu diff A B`), read-only.
//!
//! Meant for the "edit a copy" workflow: after `apu edit` / `apu add-blocks` it shows exactly
//! what changed between the original project and the copy, independent of record order, link
//! ids or run-unit numbering.
//!
//! Comparison model:
//!
//! * POUs by name; blocks by their number inside the POU (`#N`, never reused by the editor);
//! * an input pin is compared by its **effective source**: a wire into it (`link #S.outK`) if there
//!   is one, otherwise what the pin record says (constant / point **name** / variable / open) —
//!   so renumbered record points and different link ids do not show up as changes;
//! * an output is compared by its destination (`point NAME`, `linked`, variable, open); who it is
//!   wired to is visible from the inputs it feeds;
//! * labels by their id; canvas positions only with `layout`.
//!
//! Not compared: `ArithID.def` run-unit numbers, `structctl.db`, the `.hash` files (only the counters in
//! the summary), anything the parser keeps as unknown records.

use super::analysis::TagMap;
use super::render::pin_names;
use super::{ApuBlock, ApuDocument, ApuPin, ApuPinKind, ApuPou};
use serde::Serialize;
use snet_protocol::ProjectPoint;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, Default)]
pub struct DiffOptions {
    /// Also report moved blocks and labels (canvas position / size).
    pub layout: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ApuDiff {
    /// POUs only in B / only in A.
    pub pous_added: Vec<String>,
    pub pous_removed: Vec<String>,
    /// Changed POUs only, in A's order.
    pub pous: Vec<PouDiff>,
    /// Document-level counters that differ (`name: A -> B`).
    pub document: Vec<String>,
}

impl ApuDiff {
    pub fn is_empty(&self) -> bool {
        self.pous_added.is_empty()
            && self.pous_removed.is_empty()
            && self.pous.is_empty()
            && self.document.is_empty()
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PouDiff {
    pub name: String,
    /// Kind, cycle, description, `VAR_*` declarations.
    pub properties: Vec<String>,
    pub blocks_added: Vec<String>,
    pub blocks_removed: Vec<String>,
    pub blocks_changed: Vec<BlockChange>,
    pub labels_added: Vec<String>,
    pub labels_removed: Vec<String>,
    pub labels_changed: Vec<String>,
}

impl PouDiff {
    fn is_empty(&self) -> bool {
        self.properties.is_empty()
            && self.blocks_added.is_empty()
            && self.blocks_removed.is_empty()
            && self.blocks_changed.is_empty()
            && self.labels_added.is_empty()
            && self.labels_removed.is_empty()
            && self.labels_changed.is_empty()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BlockChange {
    pub block: u32,
    pub block_type: String,
    pub changes: Vec<String>,
}

// ---------------------------------------------------------------------------------------
// Describing pins
// ---------------------------------------------------------------------------------------

fn type_name(block: &ApuBlock) -> String {
    block
        .type_name
        .clone()
        .or_else(|| block.instance_of.clone())
        .unwrap_or_else(|| format!("type#{}", block.type_id))
}

fn fmt_value(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value}")
    }
}

fn point_name(tags: Option<&TagMap>, pin: &ApuPin) -> String {
    let reference = pin.reference;
    match u32::try_from(reference).ok().and_then(|r| tags?.get(&r)) {
        Some(info) => info.tag.clone(),
        None if reference >= 0x0100_0000 => format!("InfoID 0x{reference:X}"),
        None => format!("点#{reference}"),
    }
}

/// What an input pin is, ignoring wires.
fn pin_value(tags: Option<&TagMap>, pin: &ApuPin) -> String {
    let base = match pin.kind {
        ApuPinKind::Constant => match pin.value {
            Some(value) => format!("const {}", fmt_value(value)),
            None => "const ?".to_owned(),
        },
        ApuPinKind::RecordPoint => format!("point {}", point_name(tags, pin)),
        ApuPinKind::LocalVariable => format!("var #{}", pin.reference),
        ApuPinKind::BlockOutput => match pin.block_output() {
            Some((block, out)) => format!("#{block}.out{}", out + 1),
            None => format!("kind {}", pin.kind_code),
        },
        ApuPinKind::Unconnected => "open".to_owned(),
        ApuPinKind::Unknown => format!("kind {}", pin.kind_code),
    };
    if pin.negated {
        format!("{base} (取反)")
    } else {
        base
    }
}

/// What an output pin is connected to.
fn output_value(tags: Option<&TagMap>, pin: &ApuPin) -> String {
    let base = match pin.kind {
        ApuPinKind::RecordPoint => format!("point {}", point_name(tags, pin)),
        ApuPinKind::LocalVariable => format!("var #{}", pin.reference),
        ApuPinKind::Unconnected if pin.kind_code == 3 => "linked".to_owned(),
        ApuPinKind::Unconnected => "open".to_owned(),
        ApuPinKind::Constant | ApuPinKind::BlockOutput | ApuPinKind::Unknown => {
            format!("kind {}", pin.kind_code)
        }
    };
    if pin.negated {
        format!("{base} (取反)")
    } else {
        base
    }
}

/// `p<n>` label with the pin name when it is known: `p2 (SV)`.
fn pin_label(names: &[String], index: usize, prefix: &str) -> String {
    match names.get(index) {
        Some(name) if !name.is_empty() => format!("{prefix}{} ({name})", index + 1),
        _ => format!("{prefix}{}", index + 1),
    }
}

/// Effective source of each input of every block: `(block, input index) -> text`.
fn effective_inputs(pou: &ApuPou, tags: Option<&TagMap>) -> HashMap<u32, Vec<String>> {
    let mut wires: HashMap<(u32, usize), String> = HashMap::new();
    for link in &pou.links {
        wires.insert(
            (link.target_block, usize::from(link.target_pin)),
            format!(
                "link #{}.out{}",
                link.source_block,
                link.kind_code.max(0) + 1
            ),
        );
    }
    pou.blocks
        .iter()
        .map(|block| {
            let inputs = block
                .inputs
                .iter()
                .enumerate()
                .map(|(index, pin)| {
                    wires
                        .get(&(block.index, index))
                        .cloned()
                        .unwrap_or_else(|| pin_value(tags, pin))
                })
                .collect();
            (block.index, inputs)
        })
        .collect()
}

/// Compact summary of a block for the added/removed lists: type, position and the pins that
/// carry something other than an unconnected / zero default.
fn brief(
    block: &ApuBlock,
    document: &ApuDocument,
    inputs: &[String],
    tags: Option<&TagMap>,
) -> String {
    let (input_names, output_names) = pin_names(block, Some(document));
    let mut parts = Vec::new();
    for (index, source) in inputs.iter().enumerate().skip(1) {
        if source != "open" && source != "const 0" {
            parts.push(format!("{}={source}", pin_label(&input_names, index, "p")));
        }
    }
    for (index, pin) in block.outputs.iter().enumerate() {
        let value = output_value(tags, pin);
        if value != "open" {
            parts.push(format!("{}→{value}", pin_label(&output_names, index, "Q")));
        }
    }
    let suffix = if parts.is_empty() {
        String::new()
    } else {
        format!("  {}", parts.join(", "))
    };
    format!(
        "#{} {} at ({},{}){suffix}",
        block.index,
        type_name(block),
        block.x,
        block.y
    )
}

// ---------------------------------------------------------------------------------------
// Diff
// ---------------------------------------------------------------------------------------

fn pou_properties(a: &ApuPou, b: &ApuPou) -> Vec<String> {
    let mut out = Vec::new();
    if a.kind != b.kind {
        out.push(format!("kind: {} -> {}", a.kind, b.kind));
    }
    if a.cycle != b.cycle {
        out.push(format!("cycle: {:?} -> {:?}", a.cycle, b.cycle));
    }
    if a.description != b.description {
        out.push(format!(
            "description: {:?} -> {:?}",
            a.description, b.description
        ));
    }
    let flat = |pou: &ApuPou| -> BTreeMap<String, String> {
        pou.variables
            .iter()
            .flat_map(|section| {
                section.variables.iter().map(move |variable| {
                    (
                        format!("{} {}", section.kind, variable.name),
                        format!(
                            "{} := {}",
                            variable.data_type.clone().unwrap_or_default(),
                            variable.initial.clone().unwrap_or_default()
                        ),
                    )
                })
            })
            .collect()
    };
    let (va, vb) = (flat(a), flat(b));
    for (name, value) in &va {
        match vb.get(name) {
            None => out.push(format!("variable removed: {name}")),
            Some(other) if other != value => {
                out.push(format!("variable {name}: {value} -> {other}"));
            }
            _ => {}
        }
    }
    for name in vb.keys().filter(|name| !va.contains_key(*name)) {
        out.push(format!("variable added: {name}"));
    }
    out
}

fn pou_diff(
    a: &ApuPou,
    da: &ApuDocument,
    ta: Option<&TagMap>,
    b: &ApuPou,
    db: &ApuDocument,
    tb: Option<&TagMap>,
    options: DiffOptions,
) -> PouDiff {
    let mut diff = PouDiff {
        name: a.name.clone(),
        properties: pou_properties(a, b),
        ..PouDiff::default()
    };
    let inputs_a = effective_inputs(a, ta);
    let inputs_b = effective_inputs(b, tb);
    let blocks_a: BTreeMap<u32, &ApuBlock> = a.blocks.iter().map(|x| (x.index, x)).collect();
    let blocks_b: BTreeMap<u32, &ApuBlock> = b.blocks.iter().map(|x| (x.index, x)).collect();

    for (index, block) in &blocks_a {
        if !blocks_b.contains_key(index) {
            diff.blocks_removed
                .push(brief(block, da, &inputs_a[index], ta));
        }
    }
    for (index, block) in &blocks_b {
        if !blocks_a.contains_key(index) {
            diff.blocks_added
                .push(brief(block, db, &inputs_b[index], tb));
        }
    }
    for (index, x) in &blocks_a {
        let Some(y) = blocks_b.get(index) else {
            continue;
        };
        let mut changes = Vec::new();
        if x.type_id != y.type_id || type_name(x) != type_name(y) {
            changes.push(format!("type: {} -> {}", type_name(x), type_name(y)));
        }
        let (names, output_names) = pin_names(y, Some(db));
        let (ia, ib) = (&inputs_a[index], &inputs_b[index]);
        for slot in 0..ia.len().max(ib.len()) {
            let (left, right) = (ia.get(slot), ib.get(slot));
            if left != right {
                changes.push(format!(
                    "{}: {} -> {}",
                    pin_label(&names, slot, "p"),
                    left.map(String::as_str).unwrap_or("(none)"),
                    right.map(String::as_str).unwrap_or("(none)")
                ));
            }
        }
        for slot in 0..x.outputs.len().max(y.outputs.len()) {
            let left = x.outputs.get(slot).map(|pin| output_value(ta, pin));
            let right = y.outputs.get(slot).map(|pin| output_value(tb, pin));
            if left != right {
                changes.push(format!(
                    "{}: {} -> {}",
                    pin_label(&output_names, slot, "Q"),
                    left.as_deref().unwrap_or("(none)"),
                    right.as_deref().unwrap_or("(none)")
                ));
            }
        }
        if options.layout && (x.x, x.y) != (y.x, y.y) {
            changes.push(format!("moved ({},{}) -> ({},{})", x.x, x.y, y.x, y.y));
        }
        if !changes.is_empty() {
            diff.blocks_changed.push(BlockChange {
                block: *index,
                block_type: type_name(y),
                changes,
            });
        }
    }

    let labels_a: BTreeMap<u32, _> = a.labels.iter().map(|l| (l.id, l)).collect();
    let labels_b: BTreeMap<u32, _> = b.labels.iter().map(|l| (l.id, l)).collect();
    let first_line = |text: &str| -> String {
        let line = text.lines().next().unwrap_or("").trim();
        format!("{:?}", line.chars().take(40).collect::<String>())
    };
    for (id, label) in &labels_a {
        match labels_b.get(id) {
            None => diff
                .labels_removed
                .push(format!("#{id} {}", first_line(&label.text))),
            Some(other) => {
                if label.text != other.text {
                    diff.labels_changed.push(format!(
                        "#{id} text: {} -> {}",
                        first_line(&label.text),
                        first_line(&other.text)
                    ));
                } else if options.layout
                    && (label.x, label.y, label.width, label.height)
                        != (other.x, other.y, other.width, other.height)
                {
                    diff.labels_changed.push(format!(
                        "#{id} {} moved/resized ({},{} {}x{}) -> ({},{} {}x{})",
                        first_line(&label.text),
                        label.x,
                        label.y,
                        label.width,
                        label.height,
                        other.x,
                        other.y,
                        other.width,
                        other.height
                    ));
                }
            }
        }
    }
    for (id, label) in &labels_b {
        if !labels_a.contains_key(id) {
            diff.labels_added
                .push(format!("#{id} {}", first_line(&label.text)));
        }
    }
    diff
}

/// Compare `a` (before) with `b` (after). Tag maps name the record points of each side; with
/// them, a point renumbered between the two projects is not a change.
pub fn diff(
    a: &ApuDocument,
    tags_a: Option<&TagMap>,
    b: &ApuDocument,
    tags_b: Option<&TagMap>,
    options: DiffOptions,
) -> ApuDiff {
    let mut out = ApuDiff::default();
    let by_name_b: HashMap<&str, &ApuPou> = b.pous.iter().map(|p| (p.name.as_str(), p)).collect();
    let names_a: std::collections::HashSet<&str> = a.pous.iter().map(|p| p.name.as_str()).collect();
    for pou in &a.pous {
        match by_name_b.get(pou.name.as_str()) {
            None => out.pous_removed.push(pou.name.clone()),
            Some(other) => {
                let change = pou_diff(pou, a, tags_a, other, b, tags_b, options);
                if !change.is_empty() {
                    out.pous.push(change);
                }
            }
        }
    }
    for pou in &b.pous {
        if !names_a.contains(pou.name.as_str()) {
            out.pous_added.push(pou.name.clone());
        }
    }
    if let (Some(x), Some(y)) = (&a.configuration, &b.configuration) {
        for (name, left, right) in [
            ("base_cycle_ms", x.base_cycle_ms, y.base_cycle_ms),
            ("arith_id_count", x.arith_id_count, y.arith_id_count),
            (
                "arith_entry_count",
                x.arith_entry_count,
                y.arith_entry_count,
            ),
        ] {
            if left != right {
                out.document.push(format!("{name}: {left} -> {right}"));
            }
        }
        if x.project_id != y.project_id {
            out.document.push(format!(
                "project_id: {} -> {}",
                x.project_id_hex.as_deref().unwrap_or("?"),
                y.project_id_hex.as_deref().unwrap_or("?")
            ));
        }
    }
    out
}

/// Record points that differ between two point tables (matched by tag).
#[derive(Clone, Debug, Default, Serialize)]
pub struct PointsDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

impl PointsDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

fn describe_point(point: &ProjectPoint) -> String {
    let range = match (point.engineering_low, point.engineering_high) {
        (Some(low), Some(high)) => format!(
            " {}~{}",
            fmt_value(f64::from(low)),
            fmt_value(f64::from(high))
        ),
        _ => String::new(),
    };
    let comment = point.comment.as_deref().filter(|c| !c.is_empty());
    format!(
        "{} [{:?}{range}]{}",
        point.tag,
        point.value_type,
        comment.map(|c| format!("  # {c}")).unwrap_or_default()
    )
}

/// Diff two point tables by tag: added, removed, and changed type / range / unit / comment / I/O link.
pub fn diff_points(a: &[ProjectPoint], b: &[ProjectPoint]) -> PointsDiff {
    let by_tag = |points: &'_ [ProjectPoint]| -> BTreeMap<String, ProjectPoint> {
        points.iter().map(|p| (p.tag.clone(), p.clone())).collect()
    };
    let (ma, mb) = (by_tag(a), by_tag(b));
    let mut out = PointsDiff::default();
    for (tag, x) in &ma {
        let Some(y) = mb.get(tag) else {
            out.removed.push(describe_point(x));
            continue;
        };
        let mut changes = Vec::new();
        if x.value_type != y.value_type {
            changes.push(format!("type {:?} -> {:?}", x.value_type, y.value_type));
        }
        if (x.engineering_low, x.engineering_high) != (y.engineering_low, y.engineering_high) {
            changes.push(format!(
                "range {:?}~{:?} -> {:?}~{:?}",
                x.engineering_low, x.engineering_high, y.engineering_low, y.engineering_high
            ));
        }
        if x.unit != y.unit {
            changes.push(format!("unit {:?} -> {:?}", x.unit, y.unit));
        }
        if x.comment != y.comment {
            changes.push(format!("comment {:?} -> {:?}", x.comment, y.comment));
        }
        if (x.module_address, x.channel) != (y.module_address, y.channel) {
            changes.push(format!(
                "I/O {:?}/{:?} -> {:?}/{:?}",
                x.module_address, x.channel, y.module_address, y.channel
            ));
        }
        if !changes.is_empty() {
            out.changed.push(format!("{tag}: {}", changes.join("; ")));
        }
    }
    for (tag, y) in &mb {
        if !ma.contains_key(tag) {
            out.added.push(describe_point(y));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::TagInfo;
    use crate::{ApuLabel, ApuLink, ApuPinDirection, ApuPouKind};

    fn pin(
        kind: ApuPinKind,
        reference: i64,
        value: Option<f64>,
        direction: ApuPinDirection,
    ) -> ApuPin {
        ApuPin {
            direction,
            negated: false,
            kind,
            kind_code: if kind == ApuPinKind::Unconnected {
                3
            } else {
                0
            },
            reference,
            info_id: None,
            type_code: 0,
            value,
            comment: String::new(),
        }
    }

    fn inp(kind: ApuPinKind, reference: i64, value: Option<f64>) -> ApuPin {
        pin(kind, reference, value, ApuPinDirection::Input)
    }

    fn outp(kind: ApuPinKind, reference: i64) -> ApuPin {
        let mut p = pin(kind, reference, None, ApuPinDirection::Output);
        if kind == ApuPinKind::Unconnected {
            p.kind_code = 0;
        }
        p
    }

    fn block(
        index: u32,
        name: &str,
        x: i32,
        inputs: Vec<ApuPin>,
        outputs: Vec<ApuPin>,
    ) -> ApuBlock {
        ApuBlock {
            index,
            network: 0,
            type_id: 1,
            type_name: Some(name.to_owned()),
            type_name_zh: None,
            instance_of: None,
            instance_number: None,
            label: String::new(),
            x,
            y: 0,
            inputs,
            outputs,
            condition: None,
        }
    }

    fn pou(blocks: Vec<ApuBlock>, links: Vec<ApuLink>, labels: Vec<ApuLabel>) -> ApuPou {
        ApuPou {
            kind: ApuPouKind::Program,
            name: "P".to_owned(),
            number: 9,
            header_id: 0x10001,
            version: None,
            cycle: Some(10),
            attribute_id: None,
            description: String::new(),
            blocks,
            links,
            labels,
            variable_slots: None,
            variables: Vec::new(),
            language: Some("FBD".to_owned()),
            st_source: None,
            execution_order: Vec::new(),
        }
    }

    fn doc(pous: Vec<ApuPou>) -> ApuDocument {
        ApuDocument {
            format_version: "4".to_owned(),
            configuration: None,
            pous,
            unknown_records: BTreeMap::new(),
        }
    }

    fn link(id: u32, src: u32, dst: u32, pin0: u16) -> ApuLink {
        ApuLink {
            id,
            source_block: src,
            target_block: dst,
            target_pin: pin0,
            kind_code: 0,
            points: Vec::new(),
        }
    }

    fn tags(pairs: &[(u32, &str)]) -> TagMap {
        pairs
            .iter()
            .map(|(index, tag)| {
                (
                    *index,
                    TagInfo {
                        tag: (*tag).to_owned(),
                        comment: String::new(),
                        engineering_low: None,
                        engineering_high: None,
                    },
                )
            })
            .collect()
    }

    fn mv(index: u32) -> ApuBlock {
        block(
            index,
            "MOVE",
            0,
            vec![
                inp(ApuPinKind::Constant, -1, Some(1.0)),
                inp(ApuPinKind::RecordPoint, 12, None),
            ],
            vec![outp(ApuPinKind::Unconnected, -1)],
        )
    }

    fn pid(index: u32, sv: ApuPin) -> ApuBlock {
        block(
            index,
            "PID1",
            0,
            vec![inp(ApuPinKind::Constant, -1, Some(1.0)), sv],
            vec![outp(ApuPinKind::RecordPoint, 10)],
        )
    }

    fn point(tag: &str, high: f32, comment: &str) -> ProjectPoint {
        ProjectPoint {
            station: 0,
            packed_index: 1,
            info_id: 0,
            tag: tag.to_owned(),
            comment: Some(comment.to_owned()),
            unit_id: None,
            unit: None,
            engineering_low: Some(0.0),
            engineering_high: Some(high),
            value_type: snet_protocol::ProjectValueType::Float32,
            value_type_code: 0,
            module_address: None,
            channel: None,
            base_flags: 0,
            mapping_confidence: "test",
            raw_base: Vec::new(),
            raw_info: None,
            raw_dev: None,
        }
    }

    #[test]
    fn point_tables_are_compared_by_tag_not_by_index() {
        let a = vec![
            point("KEEP", 5.0, "same"),
            point("GONE", 1.0, "x"),
            point("RANGE", 5.0, "r"),
        ];
        let mut moved = point("KEEP", 5.0, "same");
        moved.packed_index = 77;
        let b = vec![moved, point("RANGE", 15.0, "r"), point("NEW", 2.0, "n")];
        let d = diff_points(&a, &b);
        assert_eq!(d.removed, vec!["GONE [Float32 0~1]  # x".to_owned()]);
        assert_eq!(d.added, vec!["NEW [Float32 0~2]  # n".to_owned()]);
        assert_eq!(
            d.changed,
            vec!["RANGE: range Some(0.0)~Some(5.0) -> Some(0.0)~Some(15.0)".to_owned()]
        );
        assert!(diff_points(&a, &a).is_empty());
    }

    #[test]
    fn identical_documents_have_no_diff() {
        let a = doc(vec![pou(vec![mv(1)], Vec::new(), Vec::new())]);
        assert!(diff(&a, None, &a, None, DiffOptions::default()).is_empty());
    }

    #[test]
    fn replacing_a_move_by_a_point_binding_is_one_block_removed_and_one_pin_changed() {
        let tag_map = tags(&[(12, "TAG0101_SV")]);
        let before = doc(vec![pou(
            vec![pid(2, inp(ApuPinKind::Unconnected, -1, Some(0.0))), mv(1)],
            vec![link(512, 1, 2, 1)],
            Vec::new(),
        )]);
        let after = doc(vec![pou(
            vec![pid(2, inp(ApuPinKind::RecordPoint, 12, None))],
            Vec::new(),
            Vec::new(),
        )]);
        let d = diff(
            &before,
            Some(&tag_map),
            &after,
            Some(&tag_map),
            DiffOptions::default(),
        );
        assert_eq!(d.pous.len(), 1);
        let p = &d.pous[0];
        assert_eq!(p.blocks_removed.len(), 1);
        assert!(
            p.blocks_removed[0].starts_with("#1 MOVE"),
            "{:?}",
            p.blocks_removed
        );
        assert!(p.blocks_removed[0].contains("p2 (IN1)=point TAG0101_SV"));
        assert!(p.blocks_added.is_empty());
        assert_eq!(p.blocks_changed.len(), 1);
        assert_eq!(p.blocks_changed[0].block, 2);
        assert_eq!(
            p.blocks_changed[0].changes,
            vec!["p2 (IN1): link #1.out1 -> point TAG0101_SV".to_owned()]
        );
    }

    #[test]
    fn a_renumbered_point_is_not_a_change_when_both_sides_name_it() {
        let a = doc(vec![pou(vec![mv(1)], Vec::new(), Vec::new())]);
        let mut renumbered = mv(1);
        renumbered.inputs[1].reference = 99;
        let b = doc(vec![pou(vec![renumbered], Vec::new(), Vec::new())]);
        let ta = tags(&[(12, "TAG")]);
        let tb = tags(&[(99, "TAG")]);
        assert!(diff(&a, Some(&ta), &b, Some(&tb), DiffOptions::default()).is_empty());
        // Without names the numbers are all there is.
        assert!(!diff(&a, None, &b, None, DiffOptions::default()).is_empty());
    }

    #[test]
    fn constants_negation_and_outputs_are_reported() {
        let a = doc(vec![pou(vec![mv(1)], Vec::new(), Vec::new())]);
        let mut changed = mv(1);
        changed.inputs[1] = inp(ApuPinKind::Constant, -1, Some(2.6));
        changed.inputs[1].negated = true;
        changed.outputs[0] = outp(ApuPinKind::RecordPoint, 12);
        let b = doc(vec![pou(vec![changed], Vec::new(), Vec::new())]);
        let ta = tags(&[(12, "TAG")]);
        let d = diff(&a, Some(&ta), &b, Some(&ta), DiffOptions::default());
        let changes = &d.pous[0].blocks_changed[0].changes;
        assert_eq!(changes.len(), 2, "{changes:?}");
        assert_eq!(changes[0], "p2 (IN1): point TAG -> const 2.6 (取反)");
        assert_eq!(changes[1], "Q1 (Q1): open -> point TAG");
    }

    #[test]
    fn layout_is_ignored_unless_asked_for() {
        let a = doc(vec![pou(vec![mv(1)], Vec::new(), Vec::new())]);
        let mut moved = mv(1);
        moved.x = 50;
        let b = doc(vec![pou(vec![moved], Vec::new(), Vec::new())]);
        assert!(diff(&a, None, &b, None, DiffOptions::default()).is_empty());
        let d = diff(&a, None, &b, None, DiffOptions { layout: true });
        assert_eq!(
            d.pous[0].blocks_changed[0].changes,
            vec!["moved (0,0) -> (50,0)"]
        );
    }

    #[test]
    fn labels_blocks_and_pous_come_and_go() {
        let label = |id: u32, text: &str| ApuLabel {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
            id,
            text: text.to_owned(),
        };
        let a = doc(vec![pou(
            vec![mv(1)],
            Vec::new(),
            vec![label(8800, "old"), label(8801, "same")],
        )]);
        let mut b_pou = pou(
            vec![mv(1), mv(2)],
            Vec::new(),
            vec![label(8801, "same"), label(8802, "new title\nsecond line")],
        );
        b_pou.cycle = Some(20);
        let mut extra = pou(Vec::new(), Vec::new(), Vec::new());
        extra.name = "Q".to_owned();
        let b = doc(vec![b_pou, extra]);
        let d = diff(&a, None, &b, None, DiffOptions::default());
        assert_eq!(d.pous_added, vec!["Q".to_owned()]);
        let p = &d.pous[0];
        assert_eq!(p.properties, vec!["cycle: Some(10) -> Some(20)".to_owned()]);
        assert_eq!(p.blocks_added.len(), 1);
        assert_eq!(p.labels_removed, vec!["#8800 \"old\"".to_owned()]);
        assert_eq!(p.labels_added, vec!["#8802 \"new title\"".to_owned()]);
        assert!(p.labels_changed.is_empty());
    }
}
