//! Offline SVG rendering of one FBD POU — the "程序画面" the UWin algorithm
//! manager paints in its editor, redrawn from `CtrlPrjSrc.iec` alone.
//!
//! The vendor application has **no print command** in the shipped build (its
//! `文件` menu is reduced to six entries), so the only way to put a control
//! program on paper was a screenshot. Everything needed is already in the
//! record stream: block positions (`31|6` fields 10/11), the pin lists, the
//! routed polylines (`31|7`) and the canvas text boxes (`34`).
//!
//! # Geometry
//!
//! Units are the raw canvas units of the record stream. They were calibrated by
//! matching one live screenshot against the parsed coordinates of the same POU
//! (`PRG_CALC_2_6` in `CS01`, 100 % zoom, Windows 96 dpi):
//!
//! * one canvas unit is **2 px**;
//! * a block is **63 units** wide and its `x` is the **centre**, `y` the top;
//! * the title band is 16 units, every pin row is **18 units** apart and row 1
//!   is centred 25 units below the block top;
//! * pin stubs leave the box at `x ± 40.5` (9 units outside the 63-unit box).
//!
//! The record stream stores pin *connection points* at `y + 9 + 18k` — output k
//! (0-based) and input k counted with EN as 0, so an input's row is its link
//! `target_pin` + 1 — a few units off the rows this module draws. Endpoints are
//! therefore snapped to the computed rows [`row_y`] and only the interior
//! vertices of a link are taken from the file — otherwise every wire would float
//! next to its pin.
//!
//! Pin *names* are not in `CtrlPrjSrc.iec` (the per-pin comment field is empty
//! in every sample). They come from the block descriptions in
//! `System/Dodef_*.sfb` (see `known_pins`) or from the `VAR_INPUT`/
//! `VAR_OUTPUT` declarations of the function block an instance is built on.

use super::{ApuBlock, ApuDocument, ApuLabel, ApuPin, ApuPinKind, ApuPou};
use std::collections::HashMap;
use std::fmt::Write as _;

/// Vertical pitch of the pin rows, in canvas units.
const ROW: f64 = 18.0;
/// Height of a block's title band.
const TITLE_H: f64 = 16.0;
/// Half the block width; the record's `x` is the block centre.
const BOX_HALF: f64 = 31.5;
/// Pin stub length outside the block box (connection point at `x ± 40.5`).
const STUB: f64 = 9.0;
/// 1 canvas unit is 2 px at 96 dpi.
const UNIT_MM: f64 = 25.4 * 2.0 / 96.0;

const FONT_STACK: &str = "Microsoft YaHei, SimHei, Noto Sans CJK SC, sans-serif";
const BLOCK_FILL: &str = "#67ccff";
const BLOCK_STROKE: &str = "#111111";
const WIRE: &str = "#4a4a4a";
const TEXT: &str = "#111111";
const NOTE: &str = "#1b1b1b";

const FONT_TITLE: f64 = 10.0;
const FONT_PIN: f64 = 9.0;
const FONT_VALUE: f64 = 8.5;
const FONT_NOTE: f64 = 10.0;
const NOTE_LINE: f64 = 13.0;
const FONT_HEADING: f64 = 13.0;
const HEADING_LINE: f64 = 17.0;

/// A record point rendered next to a pin or block.
#[derive(Clone, Debug, Default)]
pub struct TagEntry {
    pub tag: String,
    pub comment: String,
}

/// Inputs and outputs of one POU, ready to draw.
#[derive(Clone, Debug)]
pub struct RenderOptions<'a> {
    /// Needed to name the pins of a `FUNCTION_BLOCK` instance (type id 0).
    pub document: Option<&'a ApuDocument>,
    /// Record-point labels, keyed by packed index (`ApuPin::reference`).
    pub tags: Option<&'a HashMap<u32, TagEntry>>,
    /// Print scale: `1.0` reproduces the editor at 100 %.
    pub scale: f64,
    /// Draw the name/cycle/counts band above the drawing.
    pub header: bool,
    /// Draw the POU description as the canvas heading.
    pub title: bool,
}

impl Default for RenderOptions<'_> {
    fn default() -> Self {
        Self {
            document: None,
            tags: None,
            scale: 1.0,
            header: true,
            title: true,
        }
    }
}

impl ApuDocument {
    /// Default rendering options for this document (no tags, scale 1).
    pub fn render_options(&self) -> RenderOptions<'_> {
        RenderOptions {
            document: Some(self),
            ..RenderOptions::default()
        }
    }
}

/// One page of a tiled print.
#[derive(Clone, Debug)]
pub struct Page {
    /// File-name suffix, e.g. `r1c2`.
    pub suffix: String,
    /// Canvas rectangle covered by this page, in canvas units.
    pub area: (f64, f64, f64, f64),
    pub svg: String,
}

/// Paper size used by `--page` / `--tile`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paper {
    pub width_mm: f64,
    pub height_mm: f64,
}

impl Paper {
    /// `a4`, `a3`, `a2`, `a1`, `a0` (landscape), optionally `-portrait`.
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        let (base, portrait) = match name.strip_suffix("-portrait") {
            Some(base) => (base.to_owned(), true),
            None => (
                name.strip_suffix("-landscape").unwrap_or(&name).to_owned(),
                false,
            ),
        };
        let (short, long) = match base.as_str() {
            "a4" => (210.0, 297.0),
            "a3" => (297.0, 420.0),
            "a2" => (420.0, 594.0),
            "a1" => (594.0, 841.0),
            "a0" => (841.0, 1189.0),
            _ => return None,
        };
        Some(if portrait {
            Self {
                width_mm: short,
                height_mm: long,
            }
        } else {
            Self {
                width_mm: long,
                height_mm: short,
            }
        })
    }
}

/// Render one POU as a single SVG document, sized 1:1 with the editor canvas.
pub fn render_pou_svg(pou: &ApuPou, options: &RenderOptions<'_>) -> String {
    let scene = Scene::build(pou, options);
    let unit_mm = UNIT_MM * options.scale;
    scene.svg_document(
        (scene.width, scene.height),
        (scene.width * unit_mm, scene.height * unit_mm),
        false,
    )
}

/// Render one POU fitted to a single sheet of `paper` (whole drawing scaled).
pub fn render_pou_sheet(pou: &ApuPou, options: &RenderOptions<'_>, paper: Paper) -> String {
    let scene = Scene::build(pou, options);
    scene.svg_document(
        (scene.width, scene.height),
        (paper.width_mm, paper.height_mm),
        true,
    )
}

/// Split one POU into pages of `paper` at the current scale (1:1, no shrinking).
///
/// The cut lines are snapped into the widest gap between blocks and comment boxes
/// (within the slack the paper allows) so a page boundary does not slice a block or
/// a paragraph in half.
pub fn render_pou_pages(pou: &ApuPou, options: &RenderOptions<'_>, paper: Paper) -> Vec<Page> {
    let scene = Scene::build(pou, options);
    let unit_mm = UNIT_MM * options.scale;
    let page_w = paper.width_mm / unit_mm;
    let page_h = paper.height_mm / unit_mm;
    let cols = ((scene.width / page_w).ceil() as usize).max(1);
    let rows = ((scene.height / page_h).ceil() as usize).max(1);

    let vertical = obstacles(&scene, pou, true);
    let horizontal = obstacles(&scene, pou, false);
    let xs = snap_boundaries(scene.width, cols, &vertical, page_w);
    let ys = snap_boundaries(scene.height, rows, &horizontal, page_h);

    let mut pages = Vec::with_capacity(xs.len().saturating_sub(1) * ys.len().saturating_sub(1));
    for (row, pair_y) in ys.windows(2).enumerate() {
        for (col, pair_x) in xs.windows(2).enumerate() {
            let (x, w) = (pair_x[0], pair_x[1] - pair_x[0]);
            let (y, h) = (pair_y[0], pair_y[1] - pair_y[0]);
            let svg = format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w_mm:.2}mm\"                  height=\"{h_mm:.2}mm\" viewBox=\"{x:.2} {y:.2} {w:.2} {h:.2}\">                 <title>{title} — 第 {r} 行 第 {c} 列</title>                 <rect x=\"{x:.2}\" y=\"{y:.2}\" width=\"{w:.2}\" height=\"{h:.2}\" fill=\"#ffffff\"/>                 {body}</svg>
",
                w_mm = w * unit_mm,
                h_mm = h * unit_mm,
                title = escape(&pou.name),
                r = row + 1,
                c = col + 1,
                body = scene.body,
            );
            pages.push(Page {
                suffix: format!("r{}c{}", row + 1, col + 1),
                area: (x, y, w, h),
                svg,
            });
        }
    }
    pages
}

/// Occupied bands of the drawing (blocks and comment boxes), in scene coordinates.
fn obstacles(scene: &Scene, pou: &ApuPou, vertical: bool) -> Vec<(f64, f64)> {
    let (dx, dy) = scene.offset;
    let mut bands = Vec::new();
    for block in &pou.blocks {
        let (left, top, width, height) = block_box(block);
        bands.push(if vertical {
            (left + dx, left + width + dx)
        } else {
            (top + dy, top + height + dy)
        });
    }
    for label in &pou.labels {
        if label.text.trim().is_empty() {
            continue;
        }
        let (x, y, width, height) = label_extent(label);
        bands.push(if vertical {
            (x + dx, x + width + dx)
        } else {
            (y + dy, y + height + dy)
        });
    }
    bands.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(bands.len());
    for band in bands {
        match merged.last_mut() {
            Some(last) if band.0 <= last.1 => last.1 = last.1.max(band.1),
            _ => merged.push(band),
        }
    }
    merged
}

/// Evenly spaced tile boundaries, each interior cut moved into the nearest gap
/// between occupied bands, as long as the grid still fits the paper.
fn snap_boundaries(total: f64, parts: usize, obstacles: &[(f64, f64)], page: f64) -> Vec<f64> {
    let mut bounds: Vec<f64> = (0..=parts)
        .map(|index| total * index as f64 / parts as f64)
        .collect();
    if parts < 2 {
        return bounds;
    }
    // Free intervals between the occupied bands.
    let mut gaps: Vec<(f64, f64)> = Vec::new();
    let mut cursor = 0.0;
    for &(start, end) in obstacles {
        if start > cursor {
            gaps.push((cursor, start));
        }
        cursor = cursor.max(end);
    }
    if cursor < total {
        gaps.push((cursor, total));
    }
    let slack = (page - total / parts as f64).max(0.0);
    for index in 1..bounds.len() - 1 {
        let cut = bounds[index];
        let low = (cut - slack).max(bounds[index - 1] + 24.0);
        let high = (cut + slack).min(total - 24.0);
        if low >= high {
            continue;
        }
        let mut best: Option<(f64, f64)> = None;
        for &(start, end) in &gaps {
            if end - start < 12.0 {
                continue;
            }
            let candidate = cut.clamp(start + 6.0, end - 6.0);
            if candidate < low || candidate > high {
                continue;
            }
            let distance = (candidate - cut).abs();
            if best.is_none_or(|(best_distance, _)| distance < best_distance) {
                best = Some((distance, candidate));
            }
        }
        if let Some((_, candidate)) = best {
            bounds[index] = candidate;
        }
    }
    // Never hand out a slice that would not fit the paper.
    let fits = bounds
        .windows(2)
        .all(|pair| pair[1] - pair[0] <= page + 0.5);
    if !fits {
        return (0..=parts)
            .map(|index| total * index as f64 / parts as f64)
            .collect();
    }
    bounds
}

/// Canvas Y of the `index`-th (1-based) pin row of a block.
///
/// The record's `y` is 16 units *below* the block's top edge (the title band
/// starts there), which is why the first pin row sits at `y + 9`.
pub fn row_y(block_y: i32, index: usize) -> f64 {
    f64::from(block_y) + ROW * (index as f64 - 1.0) + ROW / 2.0
}

/// Block outlines, for callers that want the drawing's extents.
pub fn block_box(block: &ApuBlock) -> (f64, f64, f64, f64) {
    let left = f64::from(block.x) - BOX_HALF;
    let top = f64::from(block.y) - TITLE_H;
    let rows = block.inputs.len().max(block.outputs.len()).max(1) as f64;
    (left, top, BOX_HALF * 2.0, TITLE_H + ROW * rows)
}

struct Scene {
    width: f64,
    height: f64,
    /// Translation applied to the drawing body (padding minus the content origin).
    offset: (f64, f64),
    body: String,
}

impl Scene {
    fn build(pou: &ApuPou, options: &RenderOptions<'_>) -> Self {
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
                observe(
                    f64::from(point.x),
                    f64::from(point.y),
                    f64::from(point.x),
                    f64::from(point.y),
                );
            }
        }
        if min_x == f64::MAX {
            min_x = 0.0;
            min_y = 0.0;
            max_x = 100.0;
            max_y = 60.0;
        }

        // Pin values and record-point tags are drawn outside the blocks, so the
        // frame has to grow with the widest label on each side.
        let mut margin_left: f64 = 0.0;
        let mut margin_right: f64 = 0.0;
        for block in &pou.blocks {
            for pin in &block.inputs {
                if let Some(text) = pin_text(pin, pou, options.tags) {
                    margin_left = margin_left.max(text_width(&text, FONT_VALUE));
                }
            }
            for pin in &block.outputs {
                if let Some(text) = pin_text(pin, pou, options.tags) {
                    margin_right = margin_right.max(text_width(&text, FONT_VALUE));
                }
            }
        }
        min_x -= margin_left + 3.0;
        max_x += margin_right + 3.0;

        let description = pou.description.trim();
        let title_lines = if options.title && !description.is_empty() {
            wrap_text(description, (max_x - min_x).max(400.0), FONT_HEADING)
        } else {
            Vec::new()
        };

        let pad = 14.0;
        let heading = if title_lines.is_empty() {
            0.0
        } else {
            title_lines.len() as f64 * HEADING_LINE + 8.0
        };
        let band = if options.header { 26.0 } else { 0.0 };

        let offset = (pad - min_x, pad + band + heading - min_y);
        let mut body = String::new();
        let _ = write!(
            body,
            "<g transform=\"translate({:.2},{:.2})\">",
            offset.0, offset.1
        );
        draw_links(&mut body, pou);
        draw_labels(&mut body, pou);
        for block in &pou.blocks {
            draw_block(&mut body, block, pou, options);
        }
        body.push_str("</g>");

        for (index, line) in title_lines.iter().enumerate() {
            let _ = write!(
                body,
                "<text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{FONT_STACK}\" \
                 font-size=\"{FONT_HEADING}\" fill=\"{TEXT}\" text-anchor=\"middle\">{}</text>",
                (max_x - min_x) / 2.0 + pad,
                pad + band + FONT_HEADING + HEADING_LINE * index as f64,
                escape(line)
            );
        }
        if band > 0.0 {
            let mut text = String::new();
            let _ = write!(
                text,
                "{} · {}",
                pou.name,
                match pou.kind {
                    super::ApuPouKind::Program => "PROGRAM",
                    super::ApuPouKind::FunctionBlock => "FUNCTION_BLOCK",
                }
            );
            if let Some(cycle) = pou.cycle {
                let _ = write!(text, " · 周期 ×{cycle}");
            }
            let _ = write!(
                text,
                " · {} 块 / {} 连线 / {} 注释",
                pou.blocks.len(),
                pou.links.len(),
                pou.labels
                    .iter()
                    .filter(|l| !l.text.trim().is_empty())
                    .count()
            );
            let _ = write!(
                body,
                "<text x=\"{pad:.2}\" y=\"{:.2}\" font-family=\"{FONT_STACK}\" font-size=\"9\" \
                 fill=\"#666666\">{}</text>",
                pad + 10.0,
                escape(&text)
            );
        }

        Self {
            width: (max_x - min_x) + pad * 2.0,
            height: (max_y - min_y) + pad * 2.0 + band + heading,
            offset,
            body,
        }
    }

    fn svg_document(&self, view: (f64, f64), size_mm: (f64, f64), fit: bool) -> String {
        let aspect = if fit {
            " preserveAspectRatio=\"xMidYMid meet\""
        } else {
            ""
        };
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w_mm:.2}mm\" \
             height=\"{h_mm:.2}mm\" viewBox=\"0 0 {w:.2} {h:.2}\"{aspect}>\
             <rect width=\"{w:.2}\" height=\"{h:.2}\" fill=\"#ffffff\"/>{body}</svg>\n",
            w_mm = size_mm.0,
            h_mm = size_mm.1,
            w = view.0,
            h = view.1,
            body = self.body
        )
    }
}

fn draw_labels(out: &mut String, pou: &ApuPou) {
    for label in &pou.labels {
        let text = label.text.trim_end();
        if text.trim().is_empty() {
            continue;
        }
        let width = f64::from(label.width).max(40.0);
        let lines = wrap_text(text, width - 2.0, FONT_NOTE);
        for (index, line) in lines.iter().enumerate() {
            let _ = write!(
                out,
                "<text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{FONT_STACK}\" font-size=\"{FONT_NOTE}\" \
                 fill=\"{NOTE}\" xml:space=\"preserve\">{}</text>",
                f64::from(label.x) + 1.0,
                f64::from(label.y) + FONT_NOTE + NOTE_LINE * index as f64,
                escape(line)
            );
        }
    }
}

fn draw_links(out: &mut String, pou: &ApuPou) {
    let blocks: HashMap<u32, &ApuBlock> = pou.blocks.iter().map(|b| (b.index, b)).collect();
    for link in &pou.links {
        let (Some(source), Some(target)) = (
            blocks.get(&link.source_block),
            blocks.get(&link.target_block),
        ) else {
            continue;
        };
        if link.points.is_empty() {
            continue;
        }
        // Both ends are snapped to the drawn pins (the recorded points may sit a few
        // units off them), and the vertices that share the recorded endpoint height
        // move with them so the wire keeps its right-angled arrival instead of
        // gaining a diagonal stub.
        let recorded_start = link.points[0].y;
        let recorded_end = link.points[link.points.len() - 1].y;
        let start_row = output_row(source, recorded_start);
        // `target_pin` counts the inputs from 0 with EN as 0 (FBT sample: AND6 IN2 = 2), and
        // EN is the first drawn row: the row is target_pin + 1. (Until 2026-11-16 this used
        // target_pin itself, drawing every wire one input too high — onto EN / the input above.)
        let target_index = usize::from(link.target_pin) + 1;
        let start = (
            f64::from(source.x) + BOX_HALF + STUB,
            row_y(source.y, start_row),
        );
        let end = (
            f64::from(target.x) - BOX_HALF - STUB,
            row_y(target.y, target_index),
        );
        let mut vertices: Vec<(f64, f64)> = Vec::new();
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
            if vertices.last() == Some(&vertex) {
                continue;
            }
            vertices.push(vertex);
        }
        let mut path = format!("M {:.2} {:.2}", start.0, start.1);
        for vertex in &vertices {
            let _ = write!(path, " L {:.2} {:.2}", vertex.0, vertex.1);
        }
        let _ = write!(path, " L {:.2} {:.2}", end.0, end.1);
        let _ = write!(
            out,
            "<path d=\"{path}\" fill=\"none\" stroke=\"{WIRE}\" stroke-width=\"0.9\"              stroke-linejoin=\"round\"/>"
        );
    }
}

/// Row index (1-based) of the output pin a link leaves from.
fn output_row(block: &ApuBlock, recorded_y: i32) -> usize {
    let rows = block.outputs.len().max(1);
    let offset = f64::from(recorded_y) - row_y(block.y, 1);
    let row = (offset / ROW).round().max(0.0) as usize + 1;
    row.min(rows)
}

fn draw_block(out: &mut String, block: &ApuBlock, pou: &ApuPou, options: &RenderOptions<'_>) {
    let (left, top, width, height) = block_box(block);
    let right = left + width;
    let (inputs, outputs) = pin_names(block, options.document);
    let title = block
        .type_name
        .clone()
        .or_else(|| block.instance_of.clone())
        .unwrap_or_else(|| format!("#{}", block.type_id));
    let _ = write!(
        out,
        "<rect x=\"{left:.2}\" y=\"{top:.2}\" width=\"{width:.2}\" height=\"{height:.2}\" \
         fill=\"{BLOCK_FILL}\" stroke=\"{BLOCK_STROKE}\" stroke-width=\"1\"/>"
    );
    let _ = write!(
        out,
        "<text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{FONT_STACK}\" font-size=\"{FONT_TITLE}\" \
         fill=\"{TEXT}\" text-anchor=\"middle\" font-weight=\"600\">{}</text>",
        left + width / 2.0,
        top + TITLE_H - 4.5,
        escape(&title)
    );

    for (index, pin) in block.inputs.iter().enumerate() {
        let y = row_y(block.y, index + 1);
        let stub_x = f64::from(block.x) - BOX_HALF - STUB;
        let _ = write!(
            out,
            "<line x1=\"{stub_x:.2}\" y1=\"{y:.2}\" x2=\"{left:.2}\" y2=\"{y:.2}\" \
             stroke=\"{BLOCK_STROKE}\" stroke-width=\"1\"/>"
        );
        if pin.negated {
            let _ = write!(
                out,
                "<circle cx=\"{:.2}\" cy=\"{y:.2}\" r=\"1.6\" fill=\"#ffffff\" stroke=\"{BLOCK_STROKE}\" \
                 stroke-width=\"0.8\"/>",
                left - 1.6
            );
        }
        let name = inputs
            .get(index)
            .cloned()
            .unwrap_or_else(|| generic_input(index + 1));
        if !name.is_empty() {
            let _ = write!(
                out,
                "<text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{FONT_STACK}\" font-size=\"{FONT_PIN}\" \
                 fill=\"{TEXT}\">{}</text>",
                left + 3.0,
                y + 3.2,
                escape(&name)
            );
        }
        if let Some(text) = pin_text(pin, pou, options.tags) {
            let _ = write!(
                out,
                "<text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{FONT_STACK}\" font-size=\"{FONT_VALUE}\" \
                 fill=\"{WIRE}\" text-anchor=\"end\">{}</text>",
                stub_x - 2.0,
                y + 3.0,
                escape(&text)
            );
        }
    }

    for (index, pin) in block.outputs.iter().enumerate() {
        let y = row_y(block.y, index + 1);
        let stub_x = f64::from(block.x) + BOX_HALF + STUB;
        let _ = write!(
            out,
            "<line x1=\"{right:.2}\" y1=\"{y:.2}\" x2=\"{stub_x:.2}\" y2=\"{y:.2}\" \
             stroke=\"{BLOCK_STROKE}\" stroke-width=\"1\"/>"
        );
        if pin.negated {
            let _ = write!(
                out,
                "<circle cx=\"{:.2}\" cy=\"{y:.2}\" r=\"1.6\" fill=\"#ffffff\" stroke=\"{BLOCK_STROKE}\" \
                 stroke-width=\"0.8\"/>",
                right + 1.6
            );
        }
        let name = outputs
            .get(index)
            .cloned()
            .unwrap_or_else(|| generic_output(index + 1));
        if !name.is_empty() {
            let _ = write!(
                out,
                "<text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{FONT_STACK}\" font-size=\"{FONT_PIN}\" \
                 fill=\"{TEXT}\" text-anchor=\"end\">{}</text>",
                right - 3.0,
                y + 3.2,
                escape(&name)
            );
        }
        if let Some(text) = pin_text(pin, pou, options.tags) {
            let _ = write!(
                out,
                "<text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{FONT_STACK}\" font-size=\"{FONT_VALUE}\" \
                 fill=\"{WIRE}\">{}</text>",
                stub_x + 2.0,
                y + 3.0,
                escape(&text)
            );
        }
    }
}

/// Text drawn outside the block for a pin: the constant, the record-point tag
/// or the local variable name.
fn pin_text(pin: &ApuPin, pou: &ApuPou, tags: Option<&HashMap<u32, TagEntry>>) -> Option<String> {
    if !pin.comment.trim().is_empty() {
        return Some(pin.comment.trim().to_owned());
    }
    match pin.kind {
        ApuPinKind::Constant => Some(format_constant(pin)),
        ApuPinKind::RecordPoint => {
            let reference = u32::try_from(pin.reference).ok()?;
            match tags.and_then(|tags| tags.get(&reference)) {
                // The editor labels a record point with the value field it reads,
                // `TAG.AV`; `base.db` only carries the tag itself.
                Some(entry) if !entry.tag.is_empty() => Some(match entry.tag.ends_with(".AV") {
                    true => entry.tag.clone(),
                    false => format!("{}.AV", entry.tag),
                }),
                _ => Some(format!("点#{reference}")),
            }
        }
        ApuPinKind::LocalVariable => local_name(pin, pou),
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

fn local_name(pin: &ApuPin, pou: &ApuPou) -> Option<String> {
    pou.local_variable(pin)
        .map(|local| local.variable.name.clone())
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

/// Input (after `EN`) and output names of a block.
pub(crate) fn pin_names(
    block: &ApuBlock,
    document: Option<&ApuDocument>,
) -> (Vec<String>, Vec<String>) {
    if block.type_id == 0 || block.instance_number.is_some() || block.instance_of.is_some() {
        let instance = block
            .instance_of
            .as_deref()
            .and_then(|name| document?.pous.iter().find(|pou| pou.name == name));
        if let Some(instance) = instance {
            let inputs: Vec<String> = instance
                .variables
                .iter()
                .find(|section| section.kind == "VAR_INPUT")
                .map(|section| {
                    section
                        .variables
                        .iter()
                        .map(|variable| variable.name.clone())
                        .collect()
                })
                .unwrap_or_default();
            let outputs: Vec<String> = instance
                .variables
                .iter()
                .find(|section| section.kind == "VAR_OUTPUT")
                .map(|section| {
                    section
                        .variables
                        .iter()
                        .map(|variable| variable.name.clone())
                        .collect()
                })
                .unwrap_or_default();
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

fn generic_names(block: &ApuBlock, inputs: bool) -> Vec<String> {
    if inputs {
        (1..=block.inputs.len()).map(generic_input).collect()
    } else {
        (1..=block.outputs.len()).map(generic_output).collect()
    }
}

/// Pin names of the block types used by the sample projects, taken from the
/// block descriptions in `System/Dodef_*.sfb` (`参数…为输入/输出值` sentences)
/// and the algorithm-library chapter of `Help/0/6/算法管理器.chm`.
///
/// Every entry omits the `EN` control pin that is always input 1: the lists are
/// only used when they match the block's real pin counts, otherwise the
/// renderer falls back to `IN1..INn` / `Q1..Qn`.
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

/// Drawn extent of a comment box: the recorded width, but the height the wrapped
/// text actually needs (the stored height is the editor's, and long paragraphs
/// regularly overflow it).
fn label_extent(label: &ApuLabel) -> (f64, f64, f64, f64) {
    let width = f64::from(label.width).max(40.0);
    let lines = wrap_text(label.text.trim_end(), width - 2.0, FONT_NOTE).len();
    let height = f64::from(label.height).max(lines as f64 * NOTE_LINE + 2.0);
    (f64::from(label.x), f64::from(label.y), width, height)
}

/// Wrap text to `width` canvas units, honouring the line breaks of the record.
fn wrap_text(text: &str, width: f64, font: f64) -> Vec<String> {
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

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Size of the drawing in canvas units (without the fixed header band).
pub fn pou_canvas_size(pou: &ApuPou, options: &RenderOptions<'_>) -> (f64, f64) {
    let scene = Scene::build(pou, options);
    (scene.width, scene.height)
}
