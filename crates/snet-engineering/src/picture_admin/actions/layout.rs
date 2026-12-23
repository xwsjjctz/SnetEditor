//! Validated geometry and style operations for offline copies.
use super::protocol_error;
use anyhow::{anyhow, ensure, Result};
use serde::{Deserialize, Serialize};
use snet_protocol::{
    picture::{Picture, PictureObject, PictureProp},
    picture_edit::{
        add_child, build_shape, canvas_id, effective_geometry, move_object, object_at, restyle,
        EditReport, NewShape, PicDocument, PictureProject, Style,
    },
};

fn default_shape_fill() -> i64 {
    0x00FF_FFFF
}

fn default_shape_line_width() -> f64 {
    1.0
}

fn default_shape_font() -> String {
    "宋体".to_owned()
}

fn default_shape_font_size() -> f64 {
    10.0
}

/// Shape description accepted by `add_shape`.
///
/// Rect / ellipse / text use `x`, `y`, `width`, `height`; line uses `x1`, `y1`, `x2`, `y2`.
/// Optional fields default to white fill / black lines, black text, `宋体`, 10 pt, left aligned
/// and a 1 px line. All coordinates and sizes are stored as single-precision floats.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShapeSpec {
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_shape_fill")]
        fill: i64,
        #[serde(default)]
        line_color: i64,
    },
    Ellipse {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_shape_fill")]
        fill: i64,
        #[serde(default)]
        line_color: i64,
    },
    Line {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        #[serde(default)]
        color: i64,
        #[serde(default = "default_shape_line_width")]
        width: f64,
    },
    Text {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        text: String,
        #[serde(default = "default_shape_font")]
        font: String,
        #[serde(default = "default_shape_font_size", alias = "font_size")]
        size_pt: f64,
        #[serde(default)]
        color: i64,
        #[serde(default)]
        align: i64,
    },
}

/// Style description accepted by `restyle`; every field is optional, and at least one
/// must be present. Colours are COLORREF (`B<<16 | G<<8 | R`, 0..=0xFFFFFF).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StyleSpec {
    pub fill: Option<i64>,
    pub line_color: Option<i64>,
    pub line_width: Option<f64>,
    pub line_style: Option<i64>,
    pub text_color: Option<i64>,
    pub font_name: Option<String>,
    pub font_size: Option<f64>,
    pub bold: Option<bool>,
    pub align: Option<i64>,
    pub visible: Option<bool>,
}

/// Shared preflight for layout suggestions and explicit object moves.
pub(crate) fn validate_moves(picture: &Picture, moves: &[(u32, f64, f64)]) -> Result<()> {
    let mut paths = Vec::with_capacity(moves.len());
    for &(id, dx, dy) in moves {
        validate_delta(dx, dy)?;
        let path = unique_object_path(picture, id)?;
        validate_movable_path(picture, &path, id)?;
        validate_move_subtree(picture, &path, id, dx, dy)?;
        paths.push((path, id));
    }
    // Sorting puts every subtree directly after its ancestor, and duplicates together.
    paths.sort_unstable();
    for pair in paths.windows(2) {
        let (a, id) = &pair[0];
        let (b, other) = &pair[1];
        ensure!(!b.starts_with(a), "objects {id} and {other} are duplicates or ancestor/descendant; refusing to move twice");
    }
    Ok(())
}

// Only the root tooltip may be dynamic. In particular, never transplant
// another device's status links or silently discard nested click actions.
fn check_body(node: &PictureObject, root: bool, target: bool) -> Result<()> {
    ensure!(
        !matches!(node.kind, 101 | 104 | 200 | 201 | 1001)
            && (root && target || node.events.is_empty())
            && node.props.iter().all(|p| p.class != 9
                && (p.links.is_empty() || root && p.class == 7 && p.id == 193)),
        "replace_appearance requires static graphics without controls, parameters or dynamic children"
    );
    for child in &node.children {
        check_body(child, false, target)?;
    }
    Ok(())
}

pub(super) fn replace_appearance(
    project: &mut PictureProject,
    picture: &str,
    id: u32,
    from: u32,
    dx: f64,
    dy: f64,
    behind: Option<u32>,
) -> Result<(String, Vec<String>)> {
    use snet_protocol::picture_edit::{clone_with_new_ids, object_at_mut, reorder};

    let pic = &project.picture(picture)?.doc.picture;
    let path = unique_object_path(pic, id)?;
    let (index, parent) = path.split_last().ok_or_else(|| anyhow!("missing target"))?;
    let sibling = |other| -> Result<Vec<usize>> {
        let p = unique_object_path(pic, other)?;
        ensure!(
            other != id && !parent.is_empty() && p.split_last().map(|(_, a)| a) == Some(parent),
            "object {other} must be a distinct sibling of {id}"
        );
        Ok(p)
    };
    let src = sibling(from)?;
    let layer = behind.map(sibling).transpose()?;
    for p in [&src, &path] {
        let node = object_at(pic, p).ok_or_else(|| anyhow!("missing gallery"))?;
        ensure!(
            node.kind == 103,
            "replace_appearance needs two galleries (103)"
        );
        check_body(node, true, p == &path)?;
    }
    let start = effective_geometry(pic, &src).ok_or_else(|| anyhow!("missing source geometry"))?;
    let end = effective_geometry(pic, &path).ok_or_else(|| anyhow!("missing target geometry"))?;
    let (tx, ty) = (end[0] - start[0] + dx, end[1] - start[1] + dy);
    validate_moves(pic, &[(from, tx, ty)])?;

    let report = project.edit(picture, |doc, _, alloc| {
        alloc.observe_picture(&doc.picture);
        edit_atomically(doc, |doc| {
            let source = object_at(&doc.picture, &src).unwrap();
            let mut body = source.clone();
            for child in &mut body.children {
                *child = clone_with_new_ids(child, id, alloc).0;
            }
            let target = object_at_mut(&mut doc.picture, &path).unwrap();
            let identity = |p: &PictureProp| p.class == 7 && matches!(p.id, 191..=194);
            body.props.retain(|p| !identity(p));
            body.props
                .extend(target.props.iter().filter(|p| identity(p)).cloned());
            body.props.sort_by_key(|p| (p.class, p.id));
            body.events.clone_from(&target.events);
            *target = body;
            let report = move_object(doc, id, tx, ty)?;
            if let Some(anchor) = &layer {
                let at = anchor[parent.len()];
                let delta = at as i32 - *index as i32 - i32::from(*index < at);
                reorder(doc, id, delta)?;
            }
            Ok(report)
        })
        .map_err(|e| protocol_error(e.to_string()))
    })?;
    Ok((
        format!("replaced appearance of {id} from {from}"),
        report.warnings,
    ))
}

pub(super) fn translate(
    project: &mut PictureProject,
    picture: &str,
    objects: &[u32],
    dx: f64,
    dy: f64,
) -> Result<(String, Vec<String>)> {
    ensure!(
        !objects.is_empty(),
        "move_objects needs at least one instance id"
    );
    let report = project.edit(picture, |doc, _, _| {
        let moves: Vec<_> = objects.iter().map(|&id| (id, dx, dy)).collect();
        validate_moves(&doc.picture, &moves).map_err(|e| protocol_error(e.to_string()))?;
        edit_atomically(doc, |doc| {
            let mut report = EditReport::default();
            for &id in objects {
                report.merge(move_object(doc, id, dx, dy)?);
            }
            Ok(report)
        })
        .map_err(|error| protocol_error(error.to_string()))
    })?;
    Ok((
        format!(
            "moved {} object(s) {objects:?} by ({dx}, {dy})",
            objects.len()
        ),
        report.warnings,
    ))
}

pub(super) fn add(
    project: &mut PictureProject,
    picture: &str,
    parent: Option<u32>,
    shape: &ShapeSpec,
) -> Result<(String, Vec<String>)> {
    shape.validate()?;
    let mut ids = None;
    let report = project.edit(picture, |doc, _, alloc| {
        edit_atomically(doc, |doc| {
            let parent = parent
                .or_else(|| canvas_id(&doc.picture))
                .ok_or_else(|| anyhow!("picture has no canvas; specify parent"))?;
            let path = unique_object_path(&doc.picture, parent)?;
            let object = object_at(&doc.picture, &path).expect("validated path");
            ensure!(
                matches!(object.kind, 100 | 101 | 1001),
                "parent {parent} must be a composite, canvas or picture root"
            );
            alloc.observe_picture(&doc.picture);
            ensure!(alloc.last() < u32::MAX, "picture instance IDs exhausted");
            let id = alloc.alloc();
            let (x, y, w, h) = shape.placement();
            let obj = build_shape(&shape.to_new_shape(), x, y, w, h, id, parent);
            ids = Some((id, parent));
            Ok(add_child(doc, parent, obj)?)
        })
        .map_err(|error| protocol_error(error.to_string()))
    })?;
    let (id, parent) = ids.expect("added shape");
    Ok((
        format!("added {} {id} under {parent}", shape.label()),
        report.warnings,
    ))
}

pub(super) fn style(
    project: &mut PictureProject,
    picture: &str,
    id: u32,
    style: &StyleSpec,
) -> Result<(String, Vec<String>)> {
    style.validate()?;
    let report = project.edit(picture, |doc, _, _| {
        edit_atomically(doc, |doc| {
            unique_object_path(&doc.picture, id)?;
            let changes = restyle(doc, id, &style.to_style())?;
            ensure!(
                changes.warnings.is_empty(),
                "could not apply style: {}",
                changes.warnings.join("; ")
            );
            Ok(changes)
        })
        .map_err(|error| protocol_error(error.to_string()))
    })?;
    Ok((
        format!("restyled {id} ({})", style.field_names().join(", ")),
        report.warnings,
    ))
}
impl ShapeSpec {
    fn label(&self) -> &'static str {
        match self {
            ShapeSpec::Rect { .. } => "rect",
            ShapeSpec::Ellipse { .. } => "ellipse",
            ShapeSpec::Line { .. } => "line",
            ShapeSpec::Text { .. } => "text",
        }
    }

    fn placement(&self) -> (f64, f64, f64, f64) {
        match self {
            ShapeSpec::Rect {
                x,
                y,
                width,
                height,
                ..
            }
            | ShapeSpec::Ellipse {
                x,
                y,
                width,
                height,
                ..
            }
            | ShapeSpec::Text {
                x,
                y,
                width,
                height,
                ..
            } => (*x, *y, *width, *height),
            ShapeSpec::Line { x1, y1, .. } => (*x1, *y1, 0.0, 0.0),
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            ShapeSpec::Rect {
                x,
                y,
                width,
                height,
                fill,
                line_color,
            }
            | ShapeSpec::Ellipse {
                x,
                y,
                width,
                height,
                fill,
                line_color,
            } => {
                let label = self.label();
                finite_number(*x, &format!("{label} x"))?;
                finite_number(*y, &format!("{label} y"))?;
                positive_number(*width, &format!("{label} width"))?;
                positive_number(*height, &format!("{label} height"))?;
                color_number(*fill, &format!("{label} fill"))?;
                color_number(*line_color, &format!("{label} line_color"))?;
            }
            ShapeSpec::Line {
                x1,
                y1,
                x2,
                y2,
                color,
                width,
            } => {
                finite_number(*x1, "line x1")?;
                finite_number(*y1, "line y1")?;
                finite_number(*x2, "line x2")?;
                finite_number(*y2, "line y2")?;
                finite_number((x2 - x1).hypot(y2 - y1), "line length")?;
                positive_number(*width, "line width")?;
                color_number(*color, "line color")?;
                ensure!(
                    *x1 as f32 != *x2 as f32 || *y1 as f32 != *y2 as f32,
                    "line must have two distinct endpoints (got zero-length line)"
                );
            }
            ShapeSpec::Text {
                x,
                y,
                width,
                height,
                text,
                font,
                size_pt,
                color,
                align,
            } => {
                finite_number(*x, "text x")?;
                finite_number(*y, "text y")?;
                positive_number(*width, "text width")?;
                positive_number(*height, "text height")?;
                validate_text(text, "text text", true)?;
                validate_text(font, "text font", false)?;
                positive_number(*size_pt, "text size_pt")?;
                color_number(*color, "text color")?;
                ensure!(*align >= 0, "text align must be non-negative, got {align}");
            }
        }
        Ok(())
    }

    fn to_new_shape(&self) -> NewShape {
        match self {
            ShapeSpec::Rect {
                fill, line_color, ..
            } => NewShape::Rect {
                fill: *fill,
                line_color: *line_color,
            },
            ShapeSpec::Ellipse {
                fill, line_color, ..
            } => NewShape::Ellipse {
                fill: *fill,
                line_color: *line_color,
            },
            ShapeSpec::Line {
                x2,
                y2,
                color,
                width,
                ..
            } => NewShape::Line {
                x2: *x2,
                y2: *y2,
                color: *color,
                width: *width,
            },
            ShapeSpec::Text {
                text,
                font,
                size_pt,
                color,
                align,
                ..
            } => NewShape::Text {
                text: text.clone(),
                font: font.clone(),
                size_pt: *size_pt,
                color: *color,
                align: *align,
            },
        }
    }
}

impl StyleSpec {
    fn field_names(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.fill.is_some() {
            names.push("fill");
        }
        if self.line_color.is_some() {
            names.push("line_color");
        }
        if self.line_width.is_some() {
            names.push("line_width");
        }
        if self.line_style.is_some() {
            names.push("line_style");
        }
        if self.text_color.is_some() {
            names.push("text_color");
        }
        if self.font_name.is_some() {
            names.push("font_name");
        }
        if self.font_size.is_some() {
            names.push("font_size");
        }
        if self.bold.is_some() {
            names.push("bold");
        }
        if self.align.is_some() {
            names.push("align");
        }
        if self.visible.is_some() {
            names.push("visible");
        }
        names
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            *self != Self::default(),
            "restyle style has no fields to change"
        );
        if let Some(fill) = self.fill {
            color_number(fill, "style fill")?;
        }
        if let Some(line_color) = self.line_color {
            color_number(line_color, "style line_color")?;
        }
        if let Some(line_width) = self.line_width {
            positive_number(line_width, "style line_width")?;
        }
        if let Some(line_style) = self.line_style {
            ensure!(
                line_style >= 0,
                "style line_style must be non-negative, got {line_style}"
            );
        }
        if let Some(text_color) = self.text_color {
            color_number(text_color, "style text_color")?;
        }
        if let Some(font_name) = &self.font_name {
            validate_text(font_name, "style font_name", false)?;
        }
        if let Some(font_size) = self.font_size {
            positive_number(font_size, "style font_size")?;
        }
        if let Some(align) = self.align {
            ensure!(align >= 0, "style align must be non-negative, got {align}");
        }
        Ok(())
    }

    fn to_style(&self) -> Style {
        Style {
            fill: self.fill,
            line_color: self.line_color,
            line_width: self.line_width,
            line_style: self.line_style,
            text_color: self.text_color,
            font_name: self.font_name.clone(),
            font_size: self.font_size,
            bold: self.bold,
            align: self.align,
            visible: self.visible,
        }
    }
}

const COLORREF_MAX: i64 = 0x00FF_FFFF;

fn finite_number(value: f64, what: &str) -> Result<f64> {
    ensure!(
        value.is_finite(),
        "{what} must be a finite number, got {value}"
    );
    ensure!(
        f64::from(value as f32).is_finite(),
        "{what} is outside the stored single-precision range: {value}"
    );
    Ok(value)
}

fn positive_number(value: f64, what: &str) -> Result<f64> {
    finite_number(value, what)?;
    ensure!(
        f64::from(value as f32) > 0.0,
        "{what} must be greater than zero, got {value}"
    );
    Ok(value)
}

fn color_number(value: i64, what: &str) -> Result<i64> {
    ensure!(
        (0..=COLORREF_MAX).contains(&value),
        "{what} must be a COLORREF in 0..={COLORREF_MAX}, got {value}"
    );
    Ok(value)
}

fn validate_text(value: &str, what: &str, allow_empty: bool) -> Result<()> {
    if !allow_empty {
        ensure!(!value.trim().is_empty(), "{what} must not be empty");
    }
    ensure!(
        !value.chars().any(char::is_control),
        "{what} must not contain control characters"
    );
    snet_protocol::picture_edit::encode_text(value).map_err(|error| anyhow!("{what}: {error}"))?;
    Ok(())
}

fn shifted_number(value: f64, delta: f64, what: &str) -> Result<()> {
    finite_number(value, what)?;
    finite_number(value + delta, what)?;
    Ok(())
}

fn validate_delta(dx: f64, dy: f64) -> Result<()> {
    finite_number(dx, "dx")?;
    finite_number(dy, "dy")?;
    Ok(())
}

fn unique_object_path(picture: &Picture, id: u32) -> Result<Vec<usize>> {
    fn walk(object: &PictureObject, id: u32, path: &mut Vec<usize>, found: &mut Vec<Vec<usize>>) {
        if object.instance_id() == Some(id) {
            found.push(path.clone());
        }
        for (index, child) in object.children.iter().enumerate() {
            path.push(index);
            walk(child, id, path, found);
            path.pop();
        }
    }
    let mut found = Vec::new();
    for (root_index, root) in picture.roots.iter().enumerate() {
        let mut path = vec![root_index];
        walk(root, id, &mut path, &mut found);
    }
    match found.len() {
        0 => Err(anyhow!("no object with instance id {id}")),
        1 => Ok(found.pop().expect("one path")),
        count => Err(anyhow!(
            "instance id {id} occurs {count} times in the picture; only unique instance ids are accepted"
        )),
    }
}

fn validate_movable_path(picture: &Picture, path: &[usize], id: u32) -> Result<()> {
    ensure!(
        path.len() > 1,
        "object {id} is the picture root and cannot be moved"
    );
    let object = object_at(picture, path).ok_or_else(|| anyhow!("object {id} vanished"))?;
    ensure!(
        object.kind != 101,
        "object {id} is the picture canvas (kind 101) and cannot be moved"
    );
    Ok(())
}

fn is_vertex_like(prop: &PictureProp) -> bool {
    (prop.class == 7 && prop.id >= 1000) || (1000..=2000).contains(&prop.id)
}

fn validate_vertex_layout(object: &PictureObject, dx: f64, dy: f64) -> Result<()> {
    let vertex: Vec<&PictureProp> = object
        .props
        .iter()
        .filter(|prop| is_vertex_like(prop))
        .collect();
    let mut seen = std::collections::HashSet::new();
    for prop in &vertex {
        ensure!(
            seen.insert(prop.id),
            "object kind {} has duplicate vertex property 7:{}",
            object.kind,
            prop.id
        );
    }
    match object.kind {
        1 => {
            for prop in &vertex {
                ensure!(
                    matches!(prop.id, 1000..=1003 | 1009),
                    "line has unsupported vertex property 7:{}",
                    prop.id
                );
                let value = object
                    .number(prop.id)
                    .ok_or_else(|| anyhow!("line vertex property 7:{} is not a number", prop.id))?;
                if prop.id == 1009 {
                    finite_number(value, "line length 7:1009")?;
                } else {
                    let delta = if matches!(prop.id, 1001 | 1003) {
                        dy
                    } else {
                        dx
                    };
                    shifted_number(value, delta, &format!("line vertex 7:{}", prop.id))?;
                }
            }
        }
        5 | 19 => {
            let count = object.number(1000).ok_or_else(|| {
                anyhow!("polygon has vertex properties without a numeric 7:1000 point count")
            })?;
            finite_number(count, "polygon point count 7:1000")?;
            ensure!(
                count >= (if object.kind == 5 { 2.0 } else { 3.0 }) && count.fract() == 0.0,
                "polygon point count 7:1000 must be a valid integer for this shape, got {count}"
            );
            ensure!(
                count <= 255.0,
                "polygon point count {count} exceeds the supported 255 points"
            );
            let count = count as u32;
            let expected = |id: u32| {
                id == 1000
                    || (count > 0
                        && ((id >= 1001 && id < 1001 + count) || (id >= 1256 && id < 1256 + count)))
            };
            for prop in &vertex {
                ensure!(
                    expected(prop.id),
                    "polygon has unsupported vertex property 7:{}",
                    prop.id
                );
            }
            for i in 0..count {
                let x_id = 1001 + i;
                let y_id = 1256 + i;
                let x = object
                    .number(x_id)
                    .ok_or_else(|| anyhow!("polygon point {i} is missing x property 7:{x_id}"))?;
                let y = object
                    .number(y_id)
                    .ok_or_else(|| anyhow!("polygon point {i} is missing y property 7:{y_id}"))?;
                shifted_number(x, dx, &format!("polygon vertex 7:{x_id}"))?;
                shifted_number(y, dy, &format!("polygon vertex 7:{y_id}"))?;
            }
        }
        20 => {
            ensure!(
                vertex.len() == 6,
                "triangle has an incomplete vertex layout (expected 7:1000..7:1005)"
            );
            for prop in &vertex {
                ensure!(
                    (1000..=1005).contains(&prop.id),
                    "triangle has unsupported vertex property 7:{}",
                    prop.id
                );
            }
            for id in 1000..=1005 {
                let value = object
                    .number(id)
                    .ok_or_else(|| anyhow!("triangle vertex property 7:{id} is not a number"))?;
                let delta = if id <= 1002 { dx } else { dy };
                shifted_number(value, delta, &format!("triangle vertex 7:{id}"))?;
            }
        }
        2..=4 => {
            let ids: Vec<u32> = vertex.iter().map(|prop| prop.id).collect();
            ensure!(
                ids.is_empty(),
                "object kind {} has vertex properties 7:{ids:?} with an unverified layout; refusing to move it partially",
                object.kind
            );
        }
        _ => {
            let ids: Vec<u32> = vertex.iter().map(|prop| prop.id).collect();
            ensure!(
                ids.is_empty(),
                "object kind {} has vertex properties 7:{ids:?} that move_object does not shift; refusing to move it partially",
                object.kind
            );
        }
    }
    Ok(())
}

fn validate_move_subtree(
    picture: &Picture,
    path: &[usize],
    id: u32,
    dx: f64,
    dy: f64,
) -> Result<()> {
    let target = object_at(picture, path).ok_or_else(|| anyhow!("object {id} vanished"))?;
    let geometry = effective_geometry(picture, path)
        .ok_or_else(|| anyhow!("object {id} has no effective geometry"))?;
    shifted_number(geometry[0], dx, &format!("object {id} x"))?;
    shifted_number(geometry[1], dy, &format!("object {id} y"))?;
    fn walk(object: &PictureObject, dx: f64, dy: f64) -> Result<()> {
        ensure!(
            object.kind != 101,
            "a picture canvas (kind 101) cannot be moved"
        );
        validate_vertex_layout(object, dx, dy)?;
        if let Some(x) = object.number(1) {
            shifted_number(x, dx, "object x (7:1)")?;
        }
        if let Some(y) = object.number(2) {
            shifted_number(y, dy, "object y (7:2)")?;
        }
        for child in &object.children {
            walk(child, dx, dy)?;
        }
        Ok(())
    }
    walk(target, dx, dy)?;
    Ok(())
}

fn edit_atomically<F>(doc: &mut PicDocument, edit: F) -> Result<EditReport>
where
    F: FnOnce(&mut PicDocument) -> Result<EditReport>,
{
    let before = doc.picture.clone();
    match edit(doc) {
        Ok(report) => Ok(report),
        Err(error) => {
            doc.picture = before;
            Err(error)
        }
    }
}
