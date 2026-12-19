//! Offline preview of UWin 1.07a runtime pictures (`Data63/pic/<name>.pic` + `<name>.dtx`).
//!
//! A `.pic` is a BlackBox container around a GBK text DSL of nested `<O>` objects with
//! `<P>` properties; the special widgets (buttons, value boxes) keep their captions,
//! colours and point bindings in the sibling `.dtx`, a plain sequence of
//! `[instance id u32][length u32][struct]` records.
//!
//! [`render_svg`] redraws a picture from that parsed data. It is an approximation meant
//! for reviewing layout, colours and bindings without the vendor editor: live values are
//! shown as `88.8`, system window controls (alarm list, toolbar) as dashed placeholders,
//! and vendor 3D borders are not reproduced. Nothing here writes a project file.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    path::Path,
};

use encoding_rs::GB18030;

use crate::{
    blackbox::decode_project_file,
    error::{Error, Result},
};

/// One `<P>` block: `class`/`id`, the raw header+value lines, and any `<L>` link blocks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PictureProp {
    pub class: u32,
    pub id: u32,
    /// Lines after the id; the last one is the value.
    pub fields: Vec<String>,
    /// Each link as its trimmed lines (`fields[1]` is the quoted target expression).
    pub links: Vec<Vec<String>>,
}

/// One `<O>` object with its properties, raw event lines and children.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PictureObject {
    pub kind: u32,
    pub props: Vec<PictureProp>,
    pub events: Vec<String>,
    pub children: Vec<PictureObject>,
}

/// A parsed picture: the object tree as stored in the `.pic`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picture {
    pub roots: Vec<PictureObject>,
}

/// Counts used by `snet pic render` to describe what was drawn.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct PictureSummary {
    pub width: f64,
    pub height: f64,
    pub objects: usize,
    pub objects_by_kind: BTreeMap<String, usize>,
    pub dynamic_links: usize,
    pub objects_with_events: usize,
    pub special_widgets: usize,
    pub special_widgets_without_dtx_record: usize,
}

/// Decode `.pic` bytes (encrypted container, or already-decoded GBK text) into a string.
pub fn decode_picture_text(bytes: &[u8]) -> Result<String> {
    let is_container =
        bytes.starts_with(b"CRPTUWN1") || (bytes.len() >= 2 && bytes[0] == 0x43 && bytes[1] == 2);
    let plain = if is_container {
        decode_project_file(bytes)?
    } else {
        bytes.to_vec()
    };
    let (text, _, _) = GB18030.decode(&plain);
    Ok(text.into_owned())
}

/// Parse the decoded text DSL.
pub fn parse_picture(text: &str) -> Result<Picture> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut index = 0;
    let mut roots = Vec::new();
    while index < lines.len() {
        if lines[index] == "<O>" {
            index += 1;
            roots.push(parse_object(&lines, &mut index)?);
        } else {
            index += 1;
        }
    }
    if roots.is_empty() {
        return Err(Error::InvalidArgument(
            "no <O> object found: not a decoded UWin picture".into(),
        ));
    }
    Ok(Picture { roots })
}

fn truncated() -> Error {
    Error::InvalidArgument("picture text is truncated inside an object".into())
}

fn parse_number(line: &str) -> u32 {
    line.split_whitespace()
        .next()
        .and_then(|token| token.parse().ok())
        .unwrap_or(0)
}

fn parse_object(lines: &[&str], index: &mut usize) -> Result<PictureObject> {
    let mut object = PictureObject {
        kind: parse_number(lines.get(*index).ok_or_else(truncated)?),
        ..PictureObject::default()
    };
    *index += 1;
    loop {
        let line = *lines.get(*index).ok_or_else(truncated)?;
        match line {
            "<Ps>" => {
                *index += 1;
                while *lines.get(*index).ok_or_else(truncated)? != "</Ps>" {
                    if lines[*index] == "<P>" {
                        *index += 1;
                        object.props.push(parse_prop(lines, index)?);
                    } else {
                        *index += 1;
                    }
                }
                *index += 1;
            }
            "<Es>" => {
                *index += 1;
                let mut depth = 1;
                loop {
                    let inner = *lines.get(*index).ok_or_else(truncated)?;
                    *index += 1;
                    if inner == "<Es>" {
                        depth += 1;
                    } else if inner == "</Es>" {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    object.events.push(inner.to_owned());
                }
            }
            "<O>" => {
                *index += 1;
                object.children.push(parse_object(lines, index)?);
            }
            "</O>" => {
                *index += 1;
                return Ok(object);
            }
            _ => *index += 1,
        }
    }
}

fn parse_prop(lines: &[&str], index: &mut usize) -> Result<PictureProp> {
    let mut raw = Vec::new();
    let mut links = Vec::new();
    loop {
        let line = *lines.get(*index).ok_or_else(truncated)?;
        *index += 1;
        match line {
            "</P>" => break,
            "<L>" => {
                let mut link = Vec::new();
                loop {
                    let inner = *lines.get(*index).ok_or_else(truncated)?;
                    *index += 1;
                    if inner == "</L>" {
                        break;
                    }
                    link.push(inner.to_owned());
                }
                links.push(link);
            }
            other => raw.push(other.to_owned()),
        }
    }
    if raw.len() < 2 {
        return Err(Error::InvalidArgument(
            "picture property without class/id".into(),
        ));
    }
    Ok(PictureProp {
        class: parse_number(&raw[0]),
        id: parse_number(&raw[1]),
        fields: raw.split_off(2),
        links,
    })
}

fn unquote(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(value)
}

impl PictureObject {
    /// Class-7 property by id.
    pub fn prop(&self, id: u32) -> Option<&PictureProp> {
        self.props
            .iter()
            .find(|prop| prop.class == 7 && prop.id == id)
    }

    /// Raw value (last field) of a class-7 property, quotes removed.
    pub fn value(&self, id: u32) -> Option<&str> {
        self.prop(id)
            .and_then(|prop| prop.fields.last())
            .map(|value| unquote(value))
    }

    pub fn number(&self, id: u32) -> Option<f64> {
        self.value(id).and_then(|value| value.parse().ok())
    }

    /// Target expression of the first dynamic link on a class-7 property.
    pub fn link_target(&self, id: u32) -> Option<&str> {
        self.prop(id)
            .and_then(|prop| prop.links.first())
            .and_then(|link| link.get(1))
            .map(|target| unquote(target))
    }

    /// Value-mapped display of a linked property: when the first link's target is one of
    /// `points`, look its value up in the link's `<r_st>` table (`kind`, `1`, value type,
    /// entry count, then `key / tag / value` triples). This is how bilingual labels switch
    /// between Chinese and English on a `CN_En.AV`-style point.
    pub fn mapped_value(&self, id: u32, points: &HashMap<String, f64>) -> Option<&str> {
        let link = self.prop(id)?.links.first()?;
        let value = *points.get(unquote(link.get(1)?))?;
        let start = link.iter().position(|line| line == "<r_st>")?;
        let count: usize = link.get(start + 4)?.parse().ok()?;
        (0..count).find_map(|entry| {
            let at = start + 5 + entry * 3;
            let key: f64 = link.get(at)?.parse().ok()?;
            (key == value).then(|| link.get(at + 2).map(|text| unquote(text)))?
        })
    }

    /// Instance id (`7:192`), the key into the `.dtx` records.
    pub fn instance_id(&self) -> Option<u32> {
        self.value(192).and_then(|value| value.parse().ok())
    }

    fn walk<'a>(&'a self, visit: &mut dyn FnMut(&'a PictureObject)) {
        visit(self);
        for child in &self.children {
            child.walk(visit);
        }
    }
}

/// Split a `.dtx` into its records, keyed by instance id.
pub fn parse_dtx(bytes: &[u8]) -> Result<HashMap<u32, Vec<u8>>> {
    let mut records = HashMap::new();
    let mut offset = 0;
    while offset + 8 <= bytes.len() {
        let id = u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("u32"));
        let len =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().expect("u32")) as usize;
        let end = offset + 8 + len;
        if end > bytes.len() {
            return Err(Error::InvalidArgument(format!(
                ".dtx record {id} at offset {offset} overruns the file"
            )));
        }
        records.insert(id, bytes[offset + 8..end].to_vec());
        offset = end;
    }
    if offset != bytes.len() {
        return Err(Error::InvalidArgument(
            ".dtx has trailing bytes after the last record".into(),
        ));
    }
    Ok(records)
}

fn dtx_u32(record: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(record[offset..offset + 4].try_into().expect("u32"))
}

fn dtx_text(record: &[u8], offset: usize, len: usize) -> String {
    let field = &record[offset..offset + len];
    let end = field.iter().position(|&byte| byte == 0).unwrap_or(len);
    GB18030.decode(&field[..end]).0.into_owned()
}

/// Summarise a parsed picture (object counts, links, events, widget/record coverage).
pub fn summarize_picture(picture: &Picture, dtx: &HashMap<u32, Vec<u8>>) -> PictureSummary {
    let mut summary = PictureSummary::default();
    (summary.width, summary.height) = picture_size(picture);
    for root in &picture.roots {
        root.walk(&mut |object| {
            summary.objects += 1;
            *summary
                .objects_by_kind
                .entry(kind_name(object.kind).to_owned())
                .or_default() += 1;
            summary.dynamic_links += object
                .props
                .iter()
                .map(|prop| prop.links.len())
                .sum::<usize>();
            if !object.events.is_empty() {
                summary.objects_with_events += 1;
            }
            if object.kind == 104 {
                summary.special_widgets += 1;
                let known = object
                    .instance_id()
                    .and_then(|id| dtx.get(&id))
                    .is_some_and(|record| !record.is_empty());
                if !known {
                    summary.special_widgets_without_dtx_record += 1;
                }
            }
        });
    }
    summary
}

/// Picture size: the root object's, else its canvas child's (some pictures omit it on the
/// root), else a 1920x1080 screen.
fn picture_size(picture: &Picture) -> (f64, f64) {
    picture
        .roots
        .iter()
        .flat_map(|root| std::iter::once(root).chain(root.children.iter()))
        .find_map(|object| match (object.number(3), object.number(4)) {
            (Some(width), Some(height)) if width > 0.0 && height > 0.0 => Some((width, height)),
            _ => None,
        })
        .unwrap_or((1920.0, 1080.0))
}

/// Vendor default name of an object kind (matches the `7:191` name prefixes).
pub fn kind_name(kind: u32) -> &'static str {
    match kind {
        1 => "line",
        2 => "arcline",
        3 => "freeline",
        4 => "bezierline",
        5 => "polyline",
        11 => "rect",
        12 => "roundrect",
        13 => "round",
        14 => "pie",
        15 => "chord",
        18 => "ellipsechord",
        19 => "polygon",
        20 => "triangle",
        21 => "trapezoid",
        31 => "text",
        41 => "image",
        100 => "composite",
        101 => "canvas",
        103 => "gallery",
        104 => "spec",
        201 => "widget",
        1001 => "picture",
        _ => "other",
    }
}

/// Absolute object box (`x`, `y`, `w`, `h`), after inheriting omitted values from the parent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Geometry {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Geometry {
    /// Omitted x/y/w/h inherit the parent's value.
    pub fn inherit(object: &PictureObject, parent: Geometry) -> Geometry {
        Geometry {
            x: object.number(1).unwrap_or(parent.x),
            y: object.number(2).unwrap_or(parent.y),
            w: object.number(3).unwrap_or(parent.w),
            h: object.number(4).unwrap_or(parent.h),
        }
    }
}

/// Line end points `[x1, y1, x2, y2]` (7:1000..1003). The editor omits a coordinate that it
/// can rebuild: the other end ± the box size (7:3 / 7:4) in the direction of 7:16 (degrees,
/// counter-clockwise with y up — 90 points up the screen). Without that, fall back to the box.
pub fn line_ends(object: &PictureObject, g: Geometry) -> [f64; 4] {
    let [x1, y1, x2, y2] = [1000, 1001, 1002, 1003].map(|id| object.number(id));
    let angle = object.number(16).unwrap_or(0.0).to_radians();
    let (dx, dy) = (angle.cos(), -angle.sin());
    let sign = |v: f64| {
        if v.abs() < 1e-9 {
            0.0
        } else {
            v.signum()
        }
    };
    let w = object.number(3).unwrap_or(0.0);
    let h = object.number(4).unwrap_or(0.0);
    let axis = |a: Option<f64>, b: Option<f64>, size: f64, d: f64, origin: f64| match (a, b) {
        (Some(a), Some(b)) => (a, b),
        (None, Some(b)) => (b - sign(d) * size, b),
        (Some(a), None) => (a, a + sign(d) * size),
        (None, None) => (origin, origin + sign(d) * size),
    };
    let (x1, x2) = axis(x1, x2, w, dx, g.x);
    let (y1, y2) = axis(y1, y2, h, dy, g.y);
    [x1, y1, x2, y2]
}

/// Vertices of a polyline/polygon: `7:1000` count, `1001+i` x, `1256+i` y.
pub fn polygon_vertices(object: &PictureObject) -> Vec<[f64; 2]> {
    let count = object.number(1000).unwrap_or(0.0);
    // The x fields end at 1255, just before the y fields start.
    if count.fract() != 0.0 || !(1.0..=255.0).contains(&count) {
        return Vec::new();
    }
    (0..count as u32)
        .map(|i| {
            [
                object.number(1001 + i).unwrap_or(0.0),
                object.number(1256 + i).unwrap_or(0.0),
            ]
        })
        .collect()
}

/// Vertices of a triangle: `1000+i` x, `1003+i` y for three points.
pub fn triangle_vertices(object: &PictureObject) -> Vec<[f64; 2]> {
    (0..3)
        .map(|i| {
            [
                object.number(1000 + i).unwrap_or(0.0),
                object.number(1003 + i).unwrap_or(0.0),
            ]
        })
        .collect()
}

struct Renderer<'a> {
    dtx: &'a HashMap<u32, Vec<u8>>,
    gallery: Option<&'a Path>,
    points: &'a HashMap<String, f64>,
    defs: String,
    body: String,
    gradients: usize,
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// COLORREF (`B<<16 | G<<8 | R`) to `#rrggbb`.
fn color(value: f64) -> String {
    let value = value.round() as i64 as u32;
    format!(
        "#{:02x}{:02x}{:02x}",
        value & 255,
        (value >> 8) & 255,
        (value >> 16) & 255
    )
}

impl Renderer<'_> {
    fn fill(&mut self, object: &PictureObject) -> String {
        if object.number(21) == Some(4.0) {
            if let (Some(light), Some(dark)) = (object.number(41), object.number(42)) {
                let id = self.gradients;
                self.gradients += 1;
                let horizontal = object.number(40).unwrap_or(8.0) == 8.0;
                let (x2, y2) = if horizontal { (1, 0) } else { (0, 1) };
                let (light, dark) = (color(light), color(dark));
                let _ = write!(
                    self.defs,
                    r#"<linearGradient id="g{id}" x1="0" y1="0" x2="{x2}" y2="{y2}"><stop offset="0" stop-color="{dark}"/><stop offset=".5" stop-color="{light}"/><stop offset="1" stop-color="{dark}"/></linearGradient>"#
                );
                return format!("url(#g{id})");
            }
        }
        if object.number(22) == Some(1.0) && object.number(21) == Some(1.0) {
            return "none".into();
        }
        match object.number(28) {
            Some(value) => color(value),
            None if object.kind == 11 && object.number(23) == Some(5.0) => "none".into(),
            None => "#000".into(),
        }
    }

    fn stroke(object: &PictureObject, default_width: f64) -> String {
        if object.number(80) == Some(6.0) {
            return r#"stroke="none""#.into();
        }
        let width = object.number(81).unwrap_or(default_width);
        if width <= 0.0 {
            return r#"stroke="none""#.into();
        }
        let line = object.number(84).map_or_else(|| "#000".into(), color);
        let width = width.max(0.5);
        // 7:80 line style ([PropEnum80]): 2 破折线, 3 虚线, 4 点划线, 5 双点划线.
        let dash = match object.number(80).map(|v| v as i64) {
            Some(2) => Some(vec![4.0, 2.0]),
            Some(3) => Some(vec![1.0, 2.0]),
            Some(4) => Some(vec![4.0, 2.0, 1.0, 2.0]),
            Some(5) => Some(vec![4.0, 2.0, 1.0, 2.0, 1.0, 2.0]),
            _ => None,
        }
        .map(|d: Vec<f64>| {
            let scaled: Vec<String> = d.iter().map(|v| (v * width.max(1.0)).to_string()).collect();
            format!(r#" stroke-dasharray="{}""#, scaled.join(" "))
        })
        .unwrap_or_default();
        // 7:82 / 7:83 ([PropEnum82/83]); absent = 0 = round, as the editor defaults.
        let cap = match object.number(82).map(|v| v as i64) {
            Some(256) => "square",
            Some(512) => "butt",
            _ => "round",
        };
        let join = match object.number(83).map(|v| v as i64) {
            Some(4096) => "bevel",
            Some(8192) => "miter",
            _ => "round",
        };
        format!(
            r#"stroke="{line}" stroke-width="{width}" stroke-linecap="{cap}" stroke-linejoin="{join}"{dash}"#
        )
    }

    /// 7:80 = 10 管道线: a pipe. The editor shades it from 7:84 to 7:85 (线渐变色); drawn here as
    /// the line plus a narrower highlight stroke in the 7:85 colour.
    fn pipe_highlight(object: &PictureObject) -> Option<String> {
        if object.number(80) != Some(10.0) {
            return None;
        }
        let width = object.number(81).unwrap_or(1.0);
        let light = object.number(85).map_or_else(|| "#fff".into(), color);
        Some(format!(
            r#"stroke="{light}" stroke-width="{}" stroke-opacity="0.6" stroke-linecap="round" stroke-linejoin="round""#,
            (width * 0.4).max(0.5)
        ))
    }

    /// 7:135 边界3D ([PropEnum135]: 1/3 raised, 2/4 sunken), 7:136 width, 7:138 shadow colour.
    fn border_3d(object: &PictureObject, g: Geometry) -> Option<String> {
        let style = object.number(135)? as i64;
        if style == 0 {
            return None;
        }
        let width = object.number(136).unwrap_or(1.0).max(1.0);
        let shadow = object.number(138).map_or_else(|| "#808080".into(), color);
        let (top, bottom) = if style == 2 || style == 4 {
            (shadow, "#ffffff".to_owned())
        } else {
            ("#ffffff".to_owned(), shadow)
        };
        let Geometry { x, y, w, h } = g;
        let half = width / 2.0;
        let (l, t, r, b) = (x + half, y + half, x + w - half, y + h - half);
        Some(format!(
            r#"<polyline points="{l},{b} {l},{t} {r},{t}" fill="none" stroke="{top}" stroke-width="{width}"/><polyline points="{r},{t} {r},{b} {l},{b}" fill="none" stroke="{bottom}" stroke-width="{width}"/>"#
        ))
    }

    /// Hover text: link targets and event actions, so bindings can be read off the preview.
    fn title(object: &PictureObject) -> String {
        let mut parts: Vec<String> = object
            .props
            .iter()
            .flat_map(|prop| prop.links.iter())
            .filter_map(|link| link.get(1))
            .map(|target| unquote(target).to_owned())
            .collect();
        if !object.events.is_empty() {
            let events = object.events.join(" ");
            parts.push(events.chars().take(240).collect());
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!("<title>{}</title>", escape(&parts.join(" | ")))
        }
    }

    fn points(object: &PictureObject) -> String {
        polygon_vertices(object)
            .iter()
            .map(|[x, y]| format!("{x},{y}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn arc(object: &PictureObject, g: Geometry, close: &str) -> String {
        let start = object.number(5).unwrap_or(0.0);
        let end = object.number(6).unwrap_or(0.0);
        let (cx, cy) = (g.x + g.w / 2.0, g.y + g.h / 2.0);
        let at = |degrees: f64| {
            let radians = degrees.to_radians();
            (
                cx + g.w / 2.0 * radians.cos(),
                cy - g.h / 2.0 * radians.sin(),
            )
        };
        let (x0, y0) = at(start);
        let (x1, y1) = at(end);
        let large = u8::from((end - start).rem_euclid(360.0) > 180.0);
        let mut path = format!(
            "M{x0},{y0} A{},{} 0 {large} 0 {x1},{y1}",
            g.w / 2.0,
            g.h / 2.0
        );
        match close {
            "pie" => {
                let _ = write!(path, " L{cx},{cy} Z");
            }
            "chord" => path.push_str(" Z"),
            _ => {}
        }
        path
    }

    fn draw(&mut self, object: &PictureObject, parent: Geometry) {
        let g = Geometry::inherit(object, parent);
        // Design-time hidden: visibility is linked and its static value is 0.
        if object.number(120) == Some(0.0) && object.link_target(120).is_some() {
            return;
        }
        let title = Self::title(object);
        let Geometry { x, y, w, h } = g;
        match object.kind {
            1001 => object.children.iter().for_each(|child| self.draw(child, g)),
            101 => {
                let fill = color(object.number(28).unwrap_or(0.0));
                let _ = writeln!(
                    self.body,
                    r#"<rect x="0" y="0" width="{w}" height="{h}" fill="{fill}"/>"#
                );
                object.children.iter().for_each(|child| self.draw(child, g));
            }
            100 | 103 => {
                let _ = writeln!(self.body, "<g>{title}");
                object.children.iter().for_each(|child| self.draw(child, g));
                if !title.is_empty() {
                    let _ = writeln!(
                        self.body,
                        r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="transparent" stroke="none"/>"#
                    );
                }
                self.body.push_str("</g>\n");
            }
            11 => {
                let fill = self.fill(object);
                let default_width = if object.prop(84).is_some() { 1.0 } else { 0.0 };
                let stroke = Self::stroke(object, default_width);
                let _ = writeln!(
                    self.body,
                    r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{fill}" {stroke}>{title}</rect>"#
                );
                // Level bar: 7:24 is the linked fill ratio, 7:29 the fill colour.
                if let (Some(percent), Some(bar), Some(_)) =
                    (object.number(24), object.number(29), object.link_target(24))
                {
                    let ratio = percent / 100.0;
                    let _ = writeln!(
                        self.body,
                        r#"<rect x="{x}" y="{}" width="{w}" height="{}" fill="{}"/>"#,
                        y + h * (1.0 - ratio),
                        h * ratio,
                        color(bar)
                    );
                }
                // Horizontal level bar: 7:25 linked ratio, 7:23 direction (4 左到右, 5 右到左).
                if let (Some(percent), Some(bar), Some(_)) =
                    (object.number(25), object.number(29), object.link_target(25))
                {
                    let width = w * (percent / 100.0).clamp(0.0, 1.0);
                    let left = if object.number(23) == Some(5.0) {
                        x + w - width
                    } else {
                        x
                    };
                    let _ = writeln!(
                        self.body,
                        r#"<rect x="{left}" y="{y}" width="{width}" height="{h}" fill="{}"/>"#,
                        color(bar)
                    );
                }
                if let Some(border) = Self::border_3d(object, g) {
                    self.body.push_str(&border);
                    self.body.push('\n');
                }
            }
            12 => {
                let fill = self.fill(object);
                let _ = writeln!(
                    self.body,
                    r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{}" fill="{fill}" {}/>"#,
                    w.min(h) / 4.0,
                    Self::stroke(object, 0.0)
                );
            }
            13 => {
                let fill = self.fill(object);
                let _ = writeln!(
                    self.body,
                    r#"<ellipse cx="{}" cy="{}" rx="{}" ry="{}" fill="{fill}" {}>{title}</ellipse>"#,
                    x + w / 2.0,
                    y + h / 2.0,
                    w / 2.0,
                    h / 2.0,
                    Self::stroke(object, 1.0)
                );
            }
            14 | 15 | 18 => {
                let fill = self.fill(object);
                let (close, width) = if object.kind == 14 {
                    ("pie", 1.0)
                } else {
                    ("chord", 0.0)
                };
                let _ = writeln!(
                    self.body,
                    r#"<path d="{}" fill="{fill}" {}/>"#,
                    Self::arc(object, g, close),
                    Self::stroke(object, width)
                );
            }
            19 => {
                let fill = self.fill(object);
                let _ = writeln!(
                    self.body,
                    r#"<polygon points="{}" fill="{fill}" {}>{title}</polygon>"#,
                    Self::points(object),
                    Self::stroke(object, 0.0)
                );
            }
            20 => {
                let fill = self.fill(object);
                let points = triangle_vertices(object)
                    .iter()
                    .map(|[x, y]| format!("{x},{y}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = writeln!(
                    self.body,
                    r#"<polygon points="{points}" fill="{fill}" {}/>"#,
                    Self::stroke(object, 1.0)
                );
            }
            21 => {
                let fill = self.fill(object);
                let _ = writeln!(
                    self.body,
                    r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{fill}" {}/>"#,
                    Self::stroke(object, 0.0)
                );
            }
            1 => {
                let ends = line_ends(object, g);
                let n = |id: u32| ends[(id - 1000) as usize];
                let _ = writeln!(
                    self.body,
                    r#"<line x1="{}" y1="{}" x2="{}" y2="{}" {}>{title}</line>"#,
                    n(1000),
                    n(1001),
                    n(1002),
                    n(1003),
                    Self::stroke(object, 1.0)
                );
                if let Some(highlight) = Self::pipe_highlight(object) {
                    let _ = writeln!(
                        self.body,
                        r#"<line x1="{}" y1="{}" x2="{}" y2="{}" {highlight}/>"#,
                        n(1000),
                        n(1001),
                        n(1002),
                        n(1003)
                    );
                }
            }
            5 => {
                let _ = writeln!(
                    self.body,
                    r#"<polyline points="{}" fill="none" {}/>"#,
                    Self::points(object),
                    Self::stroke(object, 1.0)
                );
                if let Some(highlight) = Self::pipe_highlight(object) {
                    let _ = writeln!(
                        self.body,
                        r#"<polyline points="{}" fill="none" {highlight}/>"#,
                        Self::points(object)
                    );
                }
            }
            2 => {
                let _ = writeln!(
                    self.body,
                    r#"<path d="{}" fill="none" {}/>"#,
                    Self::arc(object, g, ""),
                    Self::stroke(object, 1.0)
                );
            }
            31 => self.draw_text(object, g, &title),
            41 => self.draw_image(object, g),
            104 => self.draw_special(object, g, &title),
            201 => {
                let _ = writeln!(
                    self.body,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="#1a1a2a" stroke="#88f" stroke-dasharray="6"/><text x="{}" y="{}" font-size="13" fill="#88f" dominant-baseline="central">[系统控件 {}]</text>"##,
                    x + 8.0,
                    y + h / 2.0,
                    object.value(310).unwrap_or("?")
                );
            }
            _ => {}
        }
    }

    fn draw_text(&mut self, object: &PictureObject, g: Geometry, title: &str) {
        let Geometry { x, y, w, h } = g;
        let text = object
            .mapped_value(100, self.points)
            .or_else(|| object.value(100))
            .unwrap_or("");
        // Windows DrawText prefix rule: "&&" shows a single "&".
        let text = text.replace("&&", "&");
        // 7:103 is in points.
        let pixels = object.number(103).unwrap_or(10.0) * 96.0 / 72.0;
        let family = object.value(101).unwrap_or("宋体");
        let fill = object.number(107).map_or_else(|| "#000".into(), color);
        // 7:105 = background transparent (default yes); 0 means opaque with 7:108.
        if let (Some(background), Some(0.0)) = (object.number(108), object.number(105)) {
            let _ = writeln!(
                self.body,
                r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{}"/>"#,
                color(background)
            );
        }
        let (anchor_x, anchor) = match object.number(117).unwrap_or(0.0) as u32 {
            4 => (x + w / 2.0, "middle"),
            2 => (x + w, "end"),
            _ => (x, "start"),
        };
        let weight = if object.number(110) == Some(1.0) {
            "bold"
        } else {
            "normal"
        };
        let _ = writeln!(
            self.body,
            r#"<text x="{anchor_x}" y="{}" font-family="{}, 'Microsoft YaHei'" font-size="{pixels:.1}" font-weight="{weight}" fill="{fill}" text-anchor="{anchor}" dominant-baseline="central">{title}{}</text>"#,
            y + h / 2.0,
            escape(family),
            escape(&text)
        );
    }

    fn draw_image(&mut self, object: &PictureObject, g: Geometry) {
        let Geometry { x, y, w, h } = g;
        // `$Project\Gallery\<name>.wmf`; the gallery folder ships an .svg twin of every .wmf.
        let file = object
            .value(71)
            .and_then(|source| source.rsplit('\\').next())
            .map(|name| match name.rsplit_once('.') {
                Some((stem, _)) => format!("{stem}.svg"),
                None => name.to_owned(),
            });
        let path = self
            .gallery
            .zip(file)
            .map(|(directory, file)| directory.join(file))
            .filter(|path| path.is_file());
        match path {
            Some(path) => {
                // Drop the Windows verbatim prefix that canonicalize() adds; browsers reject it.
                let shown = path.display().to_string();
                let shown = shown.strip_prefix(r"\\?\").unwrap_or(&shown);
                let uri = format!("file:///{}", shown.replace('\\', "/").replace(' ', "%20"));
                let _ = writeln!(
                    self.body,
                    r#"<image x="{x}" y="{y}" width="{w}" height="{h}" preserveAspectRatio="none" href="{}"/>"#,
                    escape(&uri)
                );
            }
            None => {
                let _ = writeln!(
                    self.body,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="none" stroke="#f0f" stroke-dasharray="3"/>"##
                );
            }
        }
    }

    fn draw_special(&mut self, object: &PictureObject, g: Geometry, title: &str) {
        let Geometry { x, y, w, h } = g;
        let record = object.instance_id().and_then(|id| self.dtx.get(&id));
        match record {
            // Button: text colour +12, face +16, font size*10 +32, caption +36, font +100.
            Some(record) if record.len() == 132 => {
                let face = color(f64::from(dtx_u32(record, 16)));
                let ink = color(f64::from(dtx_u32(record, 12)));
                let pixels = f64::from(dtx_u32(record, 32)) / 10.0 * 96.0 / 72.0 * 0.75;
                let caption = dtx_text(record, 36, 64);
                let font = dtx_text(record, 100, 32);
                let font = if font.is_empty() {
                    "宋体".to_owned()
                } else {
                    font
                };
                let _ = writeln!(
                    self.body,
                    r##"<g>{title}<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{face}" stroke="#fff" stroke-width="1"/><path d="M{x},{} h{w} v{}" fill="none" stroke="#404040" stroke-width="1.5"/><text x="{}" y="{}" font-family="{}" font-size="{pixels:.1}" fill="{ink}" text-anchor="middle" dominant-baseline="central">{}</text></g>"##,
                    y + h,
                    -h,
                    x + w / 2.0,
                    y + h / 2.0,
                    escape(&font),
                    escape(&caption)
                );
            }
            // Value box: decimals +4, unit +8, font size +48, value colour +92, unit colour +100,
            // tag +112, background +176. The live value is drawn as 88.8.
            Some(record) if record.len() == 208 => {
                let tag = dtx_text(record, 112, 64);
                let unit = dtx_text(record, 8, 32);
                let decimals = dtx_u32(record, 4).min(6) as usize;
                let value_ink = color(f64::from(dtx_u32(record, 92)));
                let unit_ink = color(f64::from(dtx_u32(record, 100)));
                let background = dtx_u32(record, 176);
                let background = if background == 0 {
                    "none".to_owned()
                } else {
                    color(f64::from(background))
                };
                let pixels = f64::from(dtx_u32(record, 48)) * 96.0 / 72.0 * 0.8;
                let _ = writeln!(
                    self.body,
                    r#"<g><title>{} [{}] packed_index={}</title><rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{background}"/><text x="{}" y="{mid}" font-family="Arial" font-size="{pixels:.1}" fill="{value_ink}" text-anchor="end" dominant-baseline="central">{:.decimals$}</text><text x="{}" y="{mid}" font-family="Arial" font-size="{:.1}" fill="{unit_ink}" dominant-baseline="central">{}</text></g>"#,
                    escape(&tag),
                    escape(&unit),
                    dtx_u32(record, 0),
                    x + w * 0.55,
                    88.8,
                    x + w * 0.58,
                    pixels * 0.7,
                    escape(&unit),
                    mid = y + h / 2.0,
                );
            }
            _ => {
                let _ = writeln!(
                    self.body,
                    r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="none" stroke="#f0f" stroke-dasharray="4"><title>special widget kind={} id={}</title></rect>"##,
                    object.value(310).unwrap_or("none"),
                    object.value(192).unwrap_or("?")
                );
            }
        }
    }
}

/// Redraw a picture as a standalone SVG document.
///
/// `dtx` supplies the special-widget records (pass an empty map to draw them as placeholders);
/// `gallery` is the project's `Data63/pic/Gallery` folder, used to reference image objects;
/// `points` gives assumed point values for value-mapped text (e.g. `CN_En.AV = 1` draws the
/// English side of bilingual labels). Unlisted points keep the stored design-time text.
pub fn render_svg(
    picture: &Picture,
    dtx: &HashMap<u32, Vec<u8>>,
    gallery: Option<&Path>,
    points: &HashMap<String, f64>,
) -> String {
    let mut renderer = Renderer {
        dtx,
        gallery,
        points,
        defs: String::new(),
        body: String::new(),
        gradients: 0,
    };
    let (width, height) = picture_size(picture);
    for root in &picture.roots {
        renderer.draw(root, Geometry::default());
    }
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}"><defs>{}</defs><rect width="{width}" height="{height}" fill="#000"/>
{}</svg>
"##,
        renderer.defs, renderer.body
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prop(id: u32, value: &str) -> String {
        format!("<P>\n7  \n{id}\n1\n0\n0\n30\n0\n{value}\n</P>\n")
    }

    fn sample() -> String {
        let rect = format!(
            "<O>\n11\n<Ps>\n{}{}{}{}{}{}</Ps>\n<Es>\n</Es>\n</O>\n",
            prop(1, "10"),
            prop(2, "20"),
            prop(3, "30"),
            prop(4, "40"),
            prop(28, "255"),
            prop(192, "7"),
        );
        // x/y omitted: inherits the canvas origin; text is linked to a point.
        let text = format!(
            "<O>\n31\n<Ps>\n{}{}<P>\n7  \n100\n6\n4\n13\n30\n0\n\"液位\"\n<L>\n5  \n\"TAG1102.AV\"\n0\n0\n\"\"\n1\n</L>\n</P>\n{}</Ps>\n<Es>\n<E>\n3\n1\n</E>\n</Es>\n</O>\n",
            prop(3, "50"),
            prop(4, "16"),
            prop(107, "16777215"),
        );
        let button = format!(
            "<O>\n104\n<Ps>\n{}{}{}{}{}{}</Ps>\n<Es>\n</Es>\n</O>\n",
            prop(1, "100"),
            prop(2, "100"),
            prop(3, "60"),
            prop(4, "24"),
            prop(192, "9"),
            prop(310, "11201"),
        );
        format!(
            "<sfz>\n0\n</sfz>\n<O>\n1001\n<Ps>\n{}{}</Ps>\n<Es>\n</Es>\n<O>\n101\n<Ps>\n{}{}{}</Ps>\n<Es>\n</Es>\n{rect}{text}{button}</O>\n</O>\n",
            prop(3, "800"),
            prop(4, "600"),
            prop(3, "800"),
            prop(4, "600"),
            prop(28, "0"),
        )
    }

    fn button_record() -> Vec<u8> {
        let mut record = vec![0u8; 132];
        record[12..16].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
        record[16..20].copy_from_slice(&0x00D2_7619u32.to_le_bytes()); // COLORREF of #1976d2
        record[32..36].copy_from_slice(&160u32.to_le_bytes());
        record[36..39].copy_from_slice(b"CLR");
        record
    }

    #[test]
    fn parses_tree_properties_links_and_events() {
        let picture = parse_picture(&sample()).unwrap();
        let canvas = &picture.roots[0].children[0];
        assert_eq!(canvas.kind, 101);
        assert_eq!(canvas.children.len(), 3);
        let text = &canvas.children[1];
        assert_eq!(text.value(100), Some("液位"));
        assert_eq!(text.link_target(100), Some("TAG1102.AV"));
        assert_eq!(text.events.len(), 4);
        assert_eq!(canvas.children[2].instance_id(), Some(9));
    }

    fn render_one(object: &str) -> String {
        let text = format!(
            "<O>\n1001\n<Ps>\n{}{}</Ps>\n<Es>\n</Es>\n{object}</O>\n",
            prop(3, "800"),
            prop(4, "600"),
        );
        render_svg(
            &parse_picture(&text).unwrap(),
            &HashMap::new(),
            None,
            &HashMap::new(),
        )
    }

    #[test]
    fn rebuilds_an_omitted_line_end_from_its_angle_and_box() {
        // Arrow-head stroke from the field picture: y2 omitted, 141.34° (up-left), box 4.83 × 3.62.
        let svg = render_one(&format!(
            "<O>\n1\n<Ps>\n{}{}{}{}{}{}</Ps>\n<Es>\n</Es>\n</O>\n",
            prop(3, "4.83"),
            prop(4, "3.62"),
            prop(16, "141.34"),
            prop(1000, "1290.34"),
            prop(1001, "505.79"),
            prop(1002, "1285.5"),
        ));
        assert!(
            svg.contains(r#"x1="1290.34" y1="505.79" x2="1285.5" y2="502.17""#),
            "{svg}"
        );
    }

    #[test]
    fn draws_dashes_pipes_and_3d_borders() {
        let dashed = render_one(&format!(
            "<O>\n1\n<Ps>\n{}{}{}{}{}{}</Ps>\n<Es>\n</Es>\n</O>\n",
            prop(80, "2"),
            prop(81, "2"),
            prop(1000, "0"),
            prop(1001, "0"),
            prop(1002, "10"),
            prop(1003, "0"),
        ));
        assert!(dashed.contains(r#"stroke-dasharray="8 4""#), "{dashed}");
        let pipe = render_one(&format!(
            "<O>\n1\n<Ps>\n{}{}{}{}{}{}{}</Ps>\n<Es>\n</Es>\n</O>\n",
            prop(80, "10"),
            prop(81, "5"),
            prop(85, "16777215"),
            prop(1000, "0"),
            prop(1001, "0"),
            prop(1002, "10"),
            prop(1003, "0"),
        ));
        assert!(pipe.contains(r#"stroke-opacity="0.6""#), "{pipe}");
        let sunken = render_one(&format!(
            "<O>\n11\n<Ps>\n{}{}{}{}{}{}</Ps>\n<Es>\n</Es>\n</O>\n",
            prop(1, "0"),
            prop(2, "0"),
            prop(3, "20"),
            prop(4, "10"),
            prop(135, "2"),
            prop(138, "0"),
        ));
        // Sunken: the top-left edge takes the shadow colour.
        assert!(
            sunken.contains(
                r##"<polyline points="0.5,9.5 0.5,0.5 19.5,0.5" fill="none" stroke="#000000""##
            ),
            "{sunken}"
        );
    }

    #[test]
    fn dtx_records_are_keyed_by_instance_id_and_checked_for_overrun() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&9u32.to_le_bytes());
        bytes.extend_from_slice(&132u32.to_le_bytes());
        bytes.extend_from_slice(&button_record());
        let records = parse_dtx(&bytes).unwrap();
        assert_eq!(records[&9].len(), 132);
        assert!(parse_dtx(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn renders_shapes_text_and_widgets() {
        let picture = parse_picture(&sample()).unwrap();
        let dtx = HashMap::from([(9u32, button_record())]);
        let svg = render_svg(&picture, &dtx, None, &HashMap::new());
        assert!(
            svg.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="600""#)
        );
        // COLORREF 255 is red.
        assert!(svg.contains(r##"<rect x="10" y="20" width="30" height="40" fill="#ff0000""##));
        // Inherited origin, link target in the hover title, white ink.
        assert!(svg.contains("<title>TAG1102.AV"));
        assert!(svg.contains(r##"fill="#ffffff" text-anchor="start""##));
        // Button face and caption come from the .dtx record.
        assert!(svg.contains(r##"fill="#1976d2""##));
        assert!(svg.contains(">CLR</text>"));

        let summary = summarize_picture(&picture, &dtx);
        assert_eq!(summary.objects, 5);
        assert_eq!(summary.dynamic_links, 1);
        assert_eq!(summary.objects_with_events, 1);
        assert_eq!(summary.special_widgets_without_dtx_record, 0);

        // Without the record the widget is still drawn, as a placeholder.
        let bare = render_svg(&picture, &HashMap::new(), None, &HashMap::new());
        assert!(bare.contains("special widget kind=11201 id=9"));
    }

    #[test]
    fn bilingual_text_follows_the_language_point() {
        // Layout as stored by the 1.07a editor: CN_En.AV 0 -> Chinese, 1 -> English.
        let text = format!(
            "<sfz>\n0\n</sfz>\n<O>\n31\n<Ps>\n{}{}<P>\n7  \n100\n6\n4\n13\n30\n0\n\"示例画面\"\n<L>\n5  \n\"CN_En.AV\"\n2\n0\n\"\"\n0\n<r_st>\n9  \n1\n4\n2\n0\n10\n\"示例画面\"\n1\n20\n\"Liq.&&Sac.\"\n</r_st>\n</L>\n</P>\n</Ps>\n<Es>\n</Es>\n</O>\n",
            prop(3, "88"),
            prop(4, "20"),
        );
        let picture = parse_picture(&text).unwrap();
        let object = &picture.roots[0];
        let english = HashMap::from([("CN_En.AV".to_owned(), 1.0)]);
        assert_eq!(object.mapped_value(100, &english), Some("Liq.&&Sac."));
        assert_eq!(object.mapped_value(100, &HashMap::new()), None);
        let missing = HashMap::from([("CN_En.AV".to_owned(), 7.0)]);
        assert_eq!(object.mapped_value(100, &missing), None);

        let svg = render_svg(&picture, &HashMap::new(), None, &english);
        assert!(svg.contains(">Liq.&amp;Sac.</text>"));
        let svg = render_svg(&picture, &HashMap::new(), None, &HashMap::new());
        assert!(svg.contains(">示例画面</text>"));
    }

    #[test]
    fn rejects_text_that_is_not_a_picture() {
        assert!(parse_picture("[Root*0]\nA=1\n").is_err());
        assert!(parse_picture("<O>\n11\n<Ps>\n").is_err());
    }
}
