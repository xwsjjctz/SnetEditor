//! Geometry of one FBD program, in the canvas units of `snet_apu::render`.
//!
//! The renderer's rules are copied here because `render` keeps its helpers private (the crate
//! may not be edited from this page). A block is 63 units wide and its `x` is the centre, the
//! title band is 16 units, pin rows are 18 units apart and row 1 is 9 units below the top. Pin
//! stubs leave the box 9 units out. Wire end points snap to the drawn rows; the interior vertices
//! of a wire come from the file. One unit is 2 px at 100 % zoom, which is the scale of the
//! reference picture (`apu render`).
//!
//! The scene is built once per selected POU. The canvas only maps these coordinates to pixels.

use snet_apu::render::{block_box, row_y, TagEntry};
use snet_apu::{ApuBlock, ApuDocument, ApuLabel, ApuLink, ApuPin, ApuPinKind, ApuPou};
use std::collections::HashMap;

/// Vertical pitch of the pin rows.
pub const ROW: f64 = 18.0;
const TITLE_H: f64 = 16.0;
const BOX_HALF: f64 = 31.5;
const STUB: f64 = 9.0;
/// Font sizes in canvas units (the reference picture uses the same values).
pub const FONT_TITLE: f64 = 10.0;
pub const FONT_PIN: f64 = 9.0;
pub const FONT_VALUE: f64 = 8.5;
pub const FONT_NOTE: f64 = 10.0;
const NOTE_LINE: f64 = 13.0;
const PAD: f64 = 14.0;

/// One pin as drawn: its name, the stub, the negation circle and the bound value text.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct PinGeom {
    pub name: String,
    /// Baseline point of the name: left edge for inputs, right edge for outputs.
    pub name_at: (f64, f64),
    pub name_right_aligned: bool,
    /// Stub from the box edge to the connection point.
    pub stub: [(f64, f64); 2],
    /// Centre of the negation circle, when the pin is negated.
    pub negation: Option<(f64, f64)>,
    /// Bound text (constant, `TAG.AV`, local variable, `#n.Qk`) and its baseline anchor. Inputs
    /// are right-aligned against the stub; outputs start after it.
    pub value: Option<(String, (f64, f64), bool)>,
    pub connected: bool,
}

/// One block: its box, title and pins.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct BlockGeom {
    pub index: u32,
    pub title: String,
    /// Left, top, width, height.
    pub rect: (f64, f64, f64, f64),
    pub title_at: (f64, f64),
    pub inputs: Vec<PinGeom>,
    pub outputs: Vec<PinGeom>,
}

/// A canvas comment: one baseline per wrapped line.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct LabelGeom {
    pub x: f64,
    pub lines: Vec<(f64, String)>,
}

/// Everything the canvas draws, in scene units (already translated so the content starts at the
/// padding).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Scene {
    pub width: f64,
    pub height: f64,
    pub blocks: Vec<BlockGeom>,
    pub wires: Vec<Vec<(f64, f64)>>,
    pub labels: Vec<LabelGeom>,
}

impl Scene {
    /// Lay out one POU. `tags` names the record points (the `TAG.AV` labels).
    pub fn build(document: &ApuDocument, pou: &ApuPou, tags: &HashMap<u32, TagEntry>) -> Scene {
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        let mut observe = |x0: f64, y0: f64, x1: f64, y1: f64| {
            min_x = min_x.min(x0);
            min_y = min_y.min(y0);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
        };
        for block in &pou.blocks {
            let (left, top, width, height) = block_box(block);
            observe(
                left - STUB - 4.0,
                top,
                left + width + STUB + 4.0,
                top + height,
            );
        }
        for label in &pou.labels {
            let (x, y, width, height) = label_extent(label);
            observe(x, y, x + width, y + height);
        }
        for link in &pou.links {
            for point in &link.points {
                let (x, y) = (f64::from(point.x), f64::from(point.y));
                observe(x, y, x, y);
            }
        }
        if min_x == f64::MAX {
            min_x = 0.0;
            min_y = 0.0;
            max_x = 100.0;
            max_y = 60.0;
        }

        // Pin values are drawn outside the boxes: widen the frame by the widest one on each side.
        let mut margin_left: f64 = 0.0;
        let mut margin_right: f64 = 0.0;
        for block in &pou.blocks {
            for pin in &block.inputs {
                if let Some(text) = pin_text(pin, pou, tags) {
                    margin_left = margin_left.max(text_width(&text, FONT_VALUE));
                }
            }
            for pin in &block.outputs {
                if let Some(text) = pin_text(pin, pou, tags) {
                    margin_right = margin_right.max(text_width(&text, FONT_VALUE));
                }
            }
        }
        min_x -= margin_left + 3.0;
        max_x += margin_right + 3.0;

        let (ox, oy) = (PAD - min_x, PAD - min_y);
        let blocks_geom: Vec<BlockGeom> = pou
            .blocks
            .iter()
            .map(|block| block_geom(document, pou, block, tags, (ox, oy)))
            .collect();

        let blocks_by_index: HashMap<u32, &ApuBlock> = pou
            .blocks
            .iter()
            .map(|block| (block.index, block))
            .collect();
        let wires = pou
            .links
            .iter()
            .filter_map(|link| wire(&blocks_by_index, link))
            .map(|points| {
                points
                    .into_iter()
                    .map(|(x, y)| (x + ox, y + oy))
                    .collect::<Vec<_>>()
            })
            .collect();

        let labels = pou
            .labels
            .iter()
            .filter(|label| !label.text.trim().is_empty())
            .map(|label| {
                let width = f64::from(label.width).max(40.0);
                let lines = wrap_text(label.text.trim_end(), width - 2.0, FONT_NOTE);
                LabelGeom {
                    x: f64::from(label.x) + 1.0 + ox,
                    lines: lines
                        .into_iter()
                        .enumerate()
                        .map(|(index, line)| {
                            (
                                f64::from(label.y) + FONT_NOTE + NOTE_LINE * index as f64 + oy,
                                line,
                            )
                        })
                        .collect(),
                }
            })
            .collect();

        Scene {
            width: (max_x - min_x) + PAD * 2.0,
            height: (max_y - min_y) + PAD * 2.0,
            blocks: blocks_geom,
            wires,
            labels,
        }
    }

    /// The block under a scene point (the last drawn wins, as on screen).
    pub fn block_at(&self, x: f64, y: f64) -> Option<u32> {
        self.blocks.iter().rev().find_map(|block| {
            let (left, top, width, height) = block.rect;
            (x >= left && x <= left + width && y >= top && y <= top + height).then_some(block.index)
        })
    }
}

fn block_geom(
    document: &ApuDocument,
    pou: &ApuPou,
    block: &ApuBlock,
    tags: &HashMap<u32, TagEntry>,
    (ox, oy): (f64, f64),
) -> BlockGeom {
    let (left, top, width, height) = block_box(block);
    let right = left + width;
    let (input_names, output_names) = pin_labels(block, Some(document));
    let title = block
        .type_name
        .clone()
        .or_else(|| block.instance_of.clone())
        .unwrap_or_else(|| format!("#{}", block.type_id));

    let inputs = block
        .inputs
        .iter()
        .enumerate()
        .map(|(index, pin)| {
            let y = row_y(block.y, index + 1);
            let stub_x = f64::from(block.x) - BOX_HALF - STUB;
            PinGeom {
                name: input_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| generic_input(index + 1)),
                name_at: (left + 3.0 + ox, y + 3.2 + oy),
                name_right_aligned: false,
                stub: [(stub_x + ox, y + oy), (left + ox, y + oy)],
                negation: pin.negated.then_some((left - 1.6 + ox, y + oy)),
                value: pin_text(pin, pou, tags)
                    .map(|text| (text, (stub_x - 2.0 + ox, y + 3.0 + oy), true)),
                connected: pin.is_connected(),
            }
        })
        .collect();

    let outputs = block
        .outputs
        .iter()
        .enumerate()
        .map(|(index, pin)| {
            let y = row_y(block.y, index + 1);
            let stub_x = f64::from(block.x) + BOX_HALF + STUB;
            PinGeom {
                name: output_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| generic_output(index + 1)),
                name_at: (right - 3.0 + ox, y + 3.2 + oy),
                name_right_aligned: true,
                stub: [(right + ox, y + oy), (stub_x + ox, y + oy)],
                negation: pin.negated.then_some((right + 1.6 + ox, y + oy)),
                value: pin_text(pin, pou, tags)
                    .map(|text| (text, (stub_x + 2.0 + ox, y + 3.0 + oy), false)),
                connected: pin.is_connected(),
            }
        })
        .collect();

    BlockGeom {
        index: block.index,
        title,
        rect: (left + ox, top + oy, width, height),
        title_at: (left + width / 2.0 + ox, top + TITLE_H - 4.5 + oy),
        inputs,
        outputs,
    }
}

/// The polyline of one link in world units, or `None` when either block is missing.
fn wire(blocks: &HashMap<u32, &ApuBlock>, link: &ApuLink) -> Option<Vec<(f64, f64)>> {
    let source = blocks.get(&link.source_block)?;
    let target = blocks.get(&link.target_block)?;
    let first = link.points.first()?;
    let last = link.points.last()?;
    // Both ends snap to the drawn pins. Vertices that share a recorded end height move with them,
    // so the wire keeps its right-angled arrival.
    let (recorded_start, recorded_end) = (first.y, last.y);
    let start_row = output_row(source, recorded_start);
    // `target_pin` counts the inputs from 0 with EN as 0, and EN is the first drawn row.
    let target_row = usize::from(link.target_pin) + 1;
    let start = (
        f64::from(source.x) + BOX_HALF + STUB,
        row_y(source.y, start_row),
    );
    let end = (
        f64::from(target.x) - BOX_HALF - STUB,
        row_y(target.y, target_row),
    );
    let mut points = vec![start];
    for point in link
        .points
        .iter()
        .skip(1)
        .take(link.points.len().saturating_sub(2))
    {
        let mut vertex = (f64::from(point.x), f64::from(point.y));
        if (vertex.1 - f64::from(recorded_end)).abs() < 0.01 {
            vertex.1 = end.1;
        }
        if (vertex.1 - f64::from(recorded_start)).abs() < 0.01 {
            vertex.1 = start.1;
        }
        if points.last() == Some(&vertex) {
            continue;
        }
        points.push(vertex);
    }
    points.push(end);
    Some(points)
}

/// Row index (1-based) of the output pin a link leaves from, from the recorded height of its first
/// point.
pub fn output_row(block: &ApuBlock, recorded_y: i32) -> usize {
    let rows = block.outputs.len().max(1);
    let offset = f64::from(recorded_y) - row_y(block.y, 1);
    let row = (offset / ROW).round().max(0.0) as usize + 1;
    row.min(rows)
}

/// Text drawn outside a block for a pin: the comment, the constant, the record-point tag, the
/// local variable name, or the block output it reads.
pub fn pin_text(pin: &ApuPin, pou: &ApuPou, tags: &HashMap<u32, TagEntry>) -> Option<String> {
    if !pin.comment.trim().is_empty() {
        return Some(pin.comment.trim().to_owned());
    }
    match pin.kind {
        ApuPinKind::Constant => Some(format_constant(pin)),
        ApuPinKind::RecordPoint => {
            let reference = u32::try_from(pin.reference).ok()?;
            match tags.get(&reference) {
                // The editor labels a record point with the value field it reads, `TAG.AV`.
                Some(entry) if !entry.tag.is_empty() => Some(if entry.tag.ends_with(".AV") {
                    entry.tag.clone()
                } else {
                    format!("{}.AV", entry.tag)
                }),
                _ => Some(format!("点#{reference}")),
            }
        }
        ApuPinKind::LocalVariable => pou
            .local_variable(pin)
            .map(|local| local.variable.name.clone()),
        ApuPinKind::BlockOutput => pin
            .block_output()
            .map(|(block, out)| format!("#{block}.Q{}", out + 1)),
        ApuPinKind::Unconnected | ApuPinKind::Unknown => None,
    }
}

fn format_constant(pin: &ApuPin) -> String {
    let value = pin.value.unwrap_or(0.0);
    if pin.type_code == 5 {
        return format!("{}", value as i64);
    }
    format!("{value:.3}")
}

/// Input (EN first) and output names of a block, one per pin.
pub fn pin_labels(block: &ApuBlock, document: Option<&ApuDocument>) -> (Vec<String>, Vec<String>) {
    if block.type_id == 0 || block.instance_number.is_some() || block.instance_of.is_some() {
        let instance = block
            .instance_of
            .as_deref()
            .and_then(|name| document?.pous.iter().find(|pou| pou.name == name));
        if let Some(instance) = instance {
            let section = |kind: &str| -> Vec<String> {
                instance
                    .variables
                    .iter()
                    .find(|section| section.kind == kind)
                    .map(|section| {
                        section
                            .variables
                            .iter()
                            .map(|variable| variable.name.clone())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let inputs = section("VAR_INPUT");
            let outputs = section("VAR_OUTPUT");
            if inputs.len() + 1 == block.inputs.len() && outputs.len() == block.outputs.len() {
                let mut names = vec!["EN".to_owned()];
                names.extend(inputs);
                return (names, outputs);
            }
        }
        return (generic_names(block, true), generic_names(block, false));
    }
    match block.type_name.as_deref().and_then(known_pins) {
        Some((inputs, outputs))
            if inputs.len() + 1 == block.inputs.len() && outputs.len() == block.outputs.len() =>
        {
            let mut names = vec!["EN".to_owned()];
            names.extend(inputs.iter().map(|name| (*name).to_owned()));
            (
                names,
                outputs.iter().map(|name| (*name).to_owned()).collect(),
            )
        }
        _ => (generic_names(block, true), generic_names(block, false)),
    }
}

fn generic_input(index: usize) -> String {
    if index == 1 {
        "EN".to_owned()
    } else {
        format!("IN{}", index - 1)
    }
}

fn generic_output(index: usize) -> String {
    format!("Q{index}")
}

fn generic_names(block: &ApuBlock, inputs: bool) -> Vec<String> {
    if inputs {
        (1..=block.inputs.len()).map(generic_input).collect()
    } else {
        (1..=block.outputs.len()).map(generic_output).collect()
    }
}

/// Pin names of the block types used by the sample projects (from the `Dodef_*.sfb` descriptions).
/// The lists omit `EN`; they are used only when the pin counts match.
fn known_pins(type_name: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    const Q: &[&str] = &["Q"];
    let pair = match type_name {
        "AND6" | "AND" => (&["IN1", "IN2", "IN3", "IN4", "IN5", "IN6"][..], Q),
        "OR6" | "OR" => (&["IN1", "IN2", "IN3", "IN4", "IN5", "IN6"][..], Q),
        "ALGFX" => (&["FX", "IN1", "IN2"][..], Q),
        "MULADD" => (&["K1", "X1", "K2", "X2", "K3", "X3"][..], Q),
        "MUX5" => (&["SEL", "IN1", "IN2", "IN3", "IN4", "IN5"][..], Q),
        "CMPR" => (&["IN1", "IN2"][..], &["GT", "GE", "EQ", "LE", "LT"][..]),
        "DELAY" => (&["IN"][..], &["Q1", "Q2", "Q3", "Q4", "Q5", "Q6"][..]),
        "MOVE" => (
            &["IN1", "IN2", "IN3", "IN4", "IN5", "IN6", "IN7", "IN8"][..],
            &["Q1", "Q2", "Q3", "Q4", "Q5", "Q6", "Q7", "Q8"][..],
        ),
        "TON" => (&["IN", "PT"][..], &["Q", "ET"][..]),
        "PID1" => (
            &[
                "SV", "PV", "PS", "AM", "MV", "KP", "TI", "TD", "IS", "HS", "LS", "DE", "MH", "ML",
            ][..],
            Q,
        ),
        "DVDRV" => (
            &[
                "OM", "DF", "ESD", "OE", "AM", "STP", "OP1", "OP2", "CL1", "CL2", "OPF", "CLF",
                "DOT",
            ][..],
            &["QOC", "QOP", "QCL", "DS"][..],
        ),
        "LTCH" => (&["S", "R"][..], &["Q_RS", "Q_SR"][..]),
        "SUMX" => (&["IN", "CLR"][..], &["SUM"][..]),
        "AVLMT" => (&["IN", "MIN", "MAX", "DLT", "ZQ"][..], &["Q", "QS"][..]),
        _ => return None,
    };
    Some(pair)
}

/// Drawn extent of a comment box: the recorded width, and at least the height its wrapped text needs.
fn label_extent(label: &ApuLabel) -> (f64, f64, f64, f64) {
    let width = f64::from(label.width).max(40.0);
    let lines = wrap_text(label.text.trim_end(), width - 2.0, FONT_NOTE).len();
    let height = f64::from(label.height).max(lines as f64 * NOTE_LINE + 2.0);
    (f64::from(label.x), f64::from(label.y), width, height)
}

/// Wrap text to `width` canvas units, honouring the line breaks of the record.
pub fn wrap_text(text: &str, width: f64, font: f64) -> Vec<String> {
    let mut lines = Vec::new();
    for raw in text.replace('\r', "").split('\n') {
        let mut line = String::new();
        let mut used = 0.0;
        for character in raw.chars() {
            let advance = char_width(character, font);
            if used + advance > width && !line.is_empty() {
                lines.push(line.trim_end().to_owned());
                line = String::new();
                used = 0.0;
            }
            line.push(character);
            used += advance;
        }
        lines.push(line.trim_end().to_owned());
    }
    lines
}

/// Rough advance width of one line, in canvas units.
fn text_width(text: &str, font: f64) -> f64 {
    text.chars().map(|c| char_width(c, font)).sum()
}

fn char_width(character: char, font: f64) -> f64 {
    if is_wide(character) {
        font
    } else {
        font * 0.58
    }
}

fn is_wide(character: char) -> bool {
    matches!(character as u32,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6)
}

#[cfg(test)]
mod tests {
    use super::super::model::fixture;
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    fn fixture_scene() -> Scene {
        let loaded = fixture::loaded();
        let document = &loaded.datasets[0].document;
        Scene::build(document, &document.pous[0], &loaded.tag_entries)
    }

    #[test]
    fn a_block_is_63_units_wide_and_row_one_is_nine_units_below_the_band() {
        let scene = fixture_scene();
        let and = &scene.blocks[0];
        let (_, top, width, height) = and.rect;
        assert!(close(width, 63.0));
        // Seven pin rows (EN plus six inputs) below a 16-unit title band.
        assert!(close(height, 16.0 + 18.0 * 7.0));
        // The first row sits 16 (band) + 9 units under the top edge.
        assert!(close(and.inputs[0].stub[0].1 - top, 25.0));
        // Each row is 18 units below the one before.
        assert!(close(
            and.inputs[1].stub[0].1 - and.inputs[0].stub[0].1,
            18.0
        ));
    }

    #[test]
    fn stubs_leave_the_box_nine_units_out_and_names_sit_inside() {
        let scene = fixture_scene();
        let and = &scene.blocks[0];
        let (left, _, width, _) = and.rect;
        let input = &and.inputs[0];
        assert!(close(input.stub[0].0, left - STUB));
        assert!(close(input.stub[1].0, left));
        assert!(close(input.name_at.0, left + 3.0));
        let output = &and.outputs[0];
        assert!(close(output.stub[0].0, left + width));
        assert!(close(output.stub[1].0, left + width + STUB));
        assert!(output.name_right_aligned);
    }

    #[test]
    fn pin_names_follow_the_known_block_types_and_fall_back_to_numbers() {
        let loaded = fixture::loaded();
        let pou = &loaded.datasets[0].document.pous[0];
        let (inputs, outputs) = pin_labels(&pou.blocks[0], None);
        assert_eq!(inputs[0], "EN");
        assert_eq!(inputs[1], "IN1");
        assert_eq!(inputs.len(), 7);
        assert_eq!(outputs, vec!["Q".to_owned()]);
        // An unknown type gets generic names of the same length.
        let mut unknown = pou.blocks[1].clone();
        unknown.type_name = Some("NOPE".to_owned());
        let (inputs, outputs) = pin_labels(&unknown, None);
        // Block 2 has seven inputs (EN and six) and one output.
        let expected: Vec<String> = std::iter::once("EN".to_owned())
            .chain((1..=6).map(|n| format!("IN{n}")))
            .collect();
        assert_eq!(inputs, expected);
        assert_eq!(outputs, vec!["Q1".to_owned()]);
    }

    #[test]
    fn record_points_read_as_tag_av_and_unknown_points_by_number() {
        let loaded = fixture::loaded();
        let pou = &loaded.datasets[0].document.pous[0];
        let and = &pou.blocks[0];
        assert_eq!(
            pin_text(&and.inputs[2], pou, &loaded.tag_entries).as_deref(),
            Some("TAG0101_SV.AV")
        );
        assert_eq!(
            pin_text(&and.inputs[2], pou, &HashMap::new()).as_deref(),
            Some("点#16")
        );
        // The linked input of block 2 has no bound text of its own: the wire carries it.
        let linked = &pou.blocks[1].inputs[1];
        assert_eq!(pin_text(linked, pou, &loaded.tag_entries), None);
        assert_eq!(
            pin_text(&and.inputs[0], pou, &loaded.tag_entries).as_deref(),
            Some("1.000")
        );
    }

    #[test]
    fn a_wire_runs_from_the_output_stub_to_the_input_stub_on_the_same_row() {
        let scene = fixture_scene();
        assert_eq!(scene.wires.len(), 1);
        let wire = &scene.wires[0];
        let (from, to) = (wire[0], *wire.last().unwrap());
        let source = &scene.blocks[0];
        let target = &scene.blocks[1];
        // The fixture wires block 1's output into IN1 of block 2 (input index 1, after EN).
        assert!(close(from.0, source.outputs[0].stub[1].0));
        assert!(close(to.0, target.inputs[1].stub[0].0));
        assert!(close(from.1, source.outputs[0].stub[0].1));
        assert!(close(to.1, target.inputs[1].stub[0].1));
    }

    #[test]
    fn block_at_finds_the_box_under_a_point() {
        let scene = fixture_scene();
        let (left, top, width, height) = scene.blocks[0].rect;
        assert_eq!(scene.block_at(left + 5.0, top + 5.0), Some(1));
        assert_eq!(
            scene.block_at(left + width / 2.0, top + height - 1.0),
            Some(1)
        );
        assert_eq!(scene.block_at(-100.0, -100.0), None);
    }

    #[test]
    fn long_comments_wrap_to_their_width_and_keep_their_breaks() {
        // Full-width characters are 10 units each: three fit in 30 units, so 8 characters take
        // three lines (3, 3, 2) and the explicit break adds a fourth.
        let lines = wrap_text("一二三四五六七八\n九", 30.0, FONT_NOTE);
        assert_eq!(lines, vec!["一二三", "四五六", "七八", "九"]);
    }

    #[test]
    fn output_rows_are_read_from_the_recorded_height() {
        let loaded = fixture::loaded();
        let block = &loaded.datasets[0].document.pous[0].blocks[0];
        assert_eq!(output_row(block, block.y + 9), 1);
        // A height past the last output clamps to it.
        assert_eq!(output_row(block, block.y + 500), 1);
    }
}
