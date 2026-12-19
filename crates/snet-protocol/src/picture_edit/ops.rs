//! Object-level edits on a parsed picture: find, add, delete, move, restyle, links, events.
//!
//! All functions mutate an in-memory [`PicDocument`]; nothing here touches the disk. The
//! vendor behaviour they imitate is described in local notes.
//!
//! * Properties are stored **sorted by property id** (the vendor keeps properties in an ordered
//!   list), and only those that differ from the shape's prototype. New properties therefore go
//!   in at their sorted position.
//! * Instance ids (`7:192`) come from a counter that only ever increases: the
//!   editor primes the counter from the largest picture id in `PicGroup.cfg` when it opens a
//!   project. [`IdAlloc`] does the same and additionally never
//!   hands out an id that already exists in the picture being edited.
//! * Children store absolute coordinates; a missing `7:1..4` means "same as the parent".

use crate::error::{Error, Result};
use crate::picture::{kind_name, Picture, PictureObject, PictureProp};
use crate::picture_edit::serialize::{fmt_g, recount_prop, PicDocument};
use crate::picture_runtime::{Event, Link};

/// Warnings of one operation. `verified` is always `false`: none of the operations has been
/// compared with a save made by the vendor editor yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditReport {
    pub warnings: Vec<String>,
    /// Always `false` for now (see local notes, reference saves).
    pub verified: bool,
}

impl EditReport {
    pub fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }
    pub fn merge(&mut self, other: EditReport) {
        self.warnings.extend(other.warnings);
    }
}

/// Instance-id allocator (the editor's monotonically increasing GUID counter).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdAlloc {
    last: u32,
}

impl IdAlloc {
    /// `base` = the counter value *before* the first allocation.
    pub fn new(base: u32) -> Self {
        Self { last: base }
    }
    /// Make sure no id `<= id` is handed out any more.
    pub fn observe(&mut self, id: u32) {
        self.last = self.last.max(id);
    }
    /// Raise the counter above every id of a picture.
    pub fn observe_picture(&mut self, picture: &Picture) {
        self.observe(max_instance_id(picture));
    }
    pub fn alloc(&mut self) -> u32 {
        self.last += 1;
        self.last
    }
    pub fn last(&self) -> u32 {
        self.last
    }
}

// ---------------------------------------------------------------------------------------
// Finding
// ---------------------------------------------------------------------------------------

fn walk_ids(object: &PictureObject, f: &mut dyn FnMut(&PictureObject)) {
    f(object);
    for child in &object.children {
        walk_ids(child, f);
    }
}

/// Largest `7:192` / `7:194` value in a picture (0 when none).
pub fn max_instance_id(picture: &Picture) -> u32 {
    let mut max = 0;
    for root in &picture.roots {
        walk_ids(root, &mut |object| {
            for id in [192, 194] {
                if let Some(value) = object.value(id).and_then(|v| v.parse::<u32>().ok()) {
                    max = max.max(value);
                }
            }
        });
    }
    max
}

/// Index path (root index first) of the object whose `7:192` is `id`.
pub fn find_path(picture: &Picture, id: u32) -> Option<Vec<usize>> {
    fn search(object: &PictureObject, id: u32, path: &mut Vec<usize>) -> bool {
        if object.instance_id() == Some(id) {
            return true;
        }
        for (index, child) in object.children.iter().enumerate() {
            path.push(index);
            if search(child, id, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    for (root_index, root) in picture.roots.iter().enumerate() {
        let mut path = vec![root_index];
        if search(root, id, &mut path) {
            return Some(path);
        }
    }
    None
}

/// Index path of the first object named `name` (`7:191`).
pub fn find_path_by_name(picture: &Picture, name: &str) -> Option<Vec<usize>> {
    fn search(object: &PictureObject, name: &str, path: &mut Vec<usize>) -> bool {
        if object.value(191) == Some(name) {
            return true;
        }
        for (index, child) in object.children.iter().enumerate() {
            path.push(index);
            if search(child, name, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    for (root_index, root) in picture.roots.iter().enumerate() {
        let mut path = vec![root_index];
        if search(root, name, &mut path) {
            return Some(path);
        }
    }
    None
}

pub fn object_at<'a>(picture: &'a Picture, path: &[usize]) -> Option<&'a PictureObject> {
    let (first, rest) = path.split_first()?;
    let mut object = picture.roots.get(*first)?;
    for index in rest {
        object = object.children.get(*index)?;
    }
    Some(object)
}

pub fn object_at_mut<'a>(
    picture: &'a mut Picture,
    path: &[usize],
) -> Option<&'a mut PictureObject> {
    let (first, rest) = path.split_first()?;
    let mut object = picture.roots.get_mut(*first)?;
    for index in rest {
        object = object.children.get_mut(*index)?;
    }
    Some(object)
}

pub fn require_path(picture: &Picture, id: u32) -> Result<Vec<usize>> {
    find_path(picture, id)
        .ok_or_else(|| Error::InvalidArgument(format!("no object with instance id {id}")))
}

// ---------------------------------------------------------------------------------------
// Property values
// ---------------------------------------------------------------------------------------

/// A property value in the vendor's text form.
#[derive(Clone, Debug, PartialEq)]
pub enum PropValue {
    /// `%g` float (positions, sizes, line width).
    Float(f64),
    /// Integer (colour as COLORREF `B<<16|G<<8|R`, enum, flag).
    Int(i64),
    /// Text, written between quotes without escaping.
    Text(String),
}

impl PropValue {
    pub fn to_line(&self) -> String {
        match self {
            PropValue::Float(v) => fmt_g(*v),
            PropValue::Int(v) => v.to_string(),
            PropValue::Text(s) => format!("\"{s}\""),
        }
    }
}

/// COLORREF from RGB.
pub fn colorref(r: u8, g: u8, b: u8) -> i64 {
    i64::from(r) | i64::from(g) << 8 | i64::from(b) << 16
}

/// The five header lines (`group, value type, editor kind, flags, emend type`) the vendor
/// writes in front of a class-7 property value, taken from the most frequent form in the
/// two local projects (see the findings document for what each number means). Properties
/// that exist on the object already keep their own header.
pub fn default_header(id: u32) -> Option<[&'static str; 5]> {
    Some(match id {
        1 => ["1", "0", "0", "30", "6"],
        2 => ["1", "0", "0", "30", "7"],
        3 => ["1", "0", "0", "30", "3"],
        4 => ["1", "0", "0", "30", "4"],
        5 | 6 => ["1", "0", "0", "30", "0"],
        16 => ["2", "0", "0", "30", "0"],
        21 | 40 => ["3", "3", "7", "30", "0"],
        22 | 23 => ["3", "3", "7", "31", "0"],
        24 | 25 => ["3", "0", "0", "31", "0"],
        28 | 41 | 42 => ["3", "3", "6", "30", "0"],
        29 | 31 => ["3", "3", "6", "31", "0"],
        80 | 82 | 83 => ["4", "3", "7", "30", "0"],
        81 => ["4", "0", "0", "30", "0"],
        84 | 85 => ["4", "3", "6", "30", "0"],
        98 => ["5", "3", "0", "1", "0"],
        100 => ["6", "4", "13", "30", "0"],
        101 => ["6", "4", "30", "26", "0"],
        103 => ["6", "0", "0", "26", "0"],
        105 | 117 => ["6", "3", "7", "26", "0"],
        107 | 108 => ["6", "3", "6", "30", "0"],
        110 | 119 => ["6", "5", "0", "26", "0"],
        120 => ["7", "5", "0", "30", "0"],
        131 => ["7", "3", "7", "30", "0"],
        134 => ["7", "5", "0", "2", "0"],
        135 => ["7", "3", "7", "26", "0"],
        136 => ["7", "3", "0", "30", "0"],
        137 | 138 => ["7", "3", "6", "30", "0"],
        180 | 192 | 194 | 197 | 199 | 200 => ["0", "3", "0", "1", "0"],
        191 => ["0", "4", "0", "10", "0"],
        193 => ["0", "4", "13", "10", "0"],
        198 => ["0", "4", "0", "8", "0"],
        230 => ["9", "5", "0", "2", "0"],
        310 => ["0", "3", "0", "27", "0"],
        _ => return None,
    })
}

fn new_prop(id: u32, header: [String; 5], value: &PropValue) -> PictureProp {
    let mut fields: Vec<String> = header.to_vec();
    fields.push(value.to_line());
    let mut prop = PictureProp {
        class: 0,
        id,
        fields,
        links: Vec::new(),
    };
    recount_prop(&mut prop);
    prop
}

/// Set (or create) class-7 property `id`. A newly created property takes its header from
/// `header`, else from [`default_header`]; an unknown id without header is an error.
pub fn set_prop(
    object: &mut PictureObject,
    id: u32,
    value: PropValue,
    header: Option<[String; 5]>,
) -> Result<()> {
    if let Some(prop) = object
        .props
        .iter_mut()
        .find(|prop| prop.id == id && is_plain(prop))
    {
        if let Some(last) = prop.fields.iter().rposition(|f| !f.starts_with('<')) {
            prop.fields[last] = value.to_line();
        }
        recount_prop(prop);
        return Ok(());
    }
    let header = match header {
        Some(h) => h,
        None => default_header(id)
            .map(|h| h.map(str::to_owned))
            .ok_or_else(|| {
                Error::InvalidArgument(format!(
                    "no known header for property {id}; copy it from an existing object"
                ))
            })?,
    };
    let prop = new_prop(id, header, &value);
    let at = object
        .props
        .iter()
        .position(|p| p.id > id)
        .unwrap_or(object.props.len());
    object.props.insert(at, prop);
    Ok(())
}

/// Class-7 style property (not the class-9 extension ones).
fn is_plain(prop: &PictureProp) -> bool {
    prop.id < 9000
}

/// Remove a property (it falls back to the prototype default).
pub fn remove_prop(object: &mut PictureObject, id: u32) -> bool {
    let before = object.props.len();
    object.props.retain(|p| !(p.id == id && is_plain(p)));
    before != object.props.len()
}

/// A named, typed set of style changes (the properties of the editor's property pages).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Style {
    /// 7:28 fill colour.
    pub fill: Option<i64>,
    /// 7:84 line colour.
    pub line_color: Option<i64>,
    /// 7:81 line width.
    pub line_width: Option<f64>,
    /// 7:80 line style (6 = none, 10 = pipe, see `[PropEnum80]`).
    pub line_style: Option<i64>,
    /// 7:107 text colour.
    pub text_color: Option<i64>,
    /// 7:101 font name.
    pub font_name: Option<String>,
    /// 7:103 font size (pt).
    pub font_size: Option<f64>,
    /// 7:110 bold.
    pub bold: Option<bool>,
    /// 7:117 alignment (4 centre, 2 right).
    pub align: Option<i64>,
    /// 7:120 visible (static value).
    pub visible: Option<bool>,
}

/// Apply [`Style`] to the object with instance id `id`.
pub fn restyle(doc: &mut PicDocument, id: u32, style: &Style) -> Result<EditReport> {
    let path = require_path(&doc.picture, id)?;
    let object = object_at_mut(&mut doc.picture, &path).expect("path found");
    let mut report = EditReport::default();
    let mut apply = |prop: u32, value: PropValue| {
        if let Err(error) = set_prop(object, prop, value, None) {
            report.warn(error.to_string());
        }
    };
    if let Some(v) = style.fill {
        apply(28, PropValue::Int(v));
    }
    if let Some(v) = style.line_color {
        apply(84, PropValue::Int(v));
    }
    if let Some(v) = style.line_width {
        apply(81, PropValue::Float(v));
    }
    if let Some(v) = style.line_style {
        apply(80, PropValue::Int(v));
    }
    if let Some(v) = style.text_color {
        apply(107, PropValue::Int(v));
    }
    if let Some(v) = &style.font_name {
        apply(101, PropValue::Text(v.clone()));
    }
    if let Some(v) = style.font_size {
        apply(103, PropValue::Float(v));
    }
    if let Some(v) = style.bold {
        apply(110, PropValue::Int(i64::from(v)));
    }
    if let Some(v) = style.align {
        apply(117, PropValue::Int(v));
    }
    if let Some(v) = style.visible {
        apply(120, PropValue::Int(i64::from(v)));
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------------------

/// Effective `(x, y, w, h)` of an object: its own `7:1..4`, else the parent's.
pub fn effective_geometry(picture: &Picture, path: &[usize]) -> Option<[f64; 4]> {
    let mut geometry = [0.0, 0.0, 0.0, 0.0];
    let (first, rest) = path.split_first()?;
    let mut object = picture.roots.get(*first)?;
    let read = |object: &PictureObject, geometry: &mut [f64; 4]| {
        for (slot, id) in [1u32, 2, 3, 4].into_iter().enumerate() {
            if let Some(v) = object.number(id) {
                geometry[slot] = v;
            }
        }
    };
    read(object, &mut geometry);
    for index in rest {
        object = object.children.get(*index)?;
        read(object, &mut geometry);
    }
    Some(geometry)
}

fn shift_number(object: &mut PictureObject, id: u32, delta: f64) -> bool {
    let Some(value) = object.number(id) else {
        return false;
    };
    set_prop(object, id, PropValue::Float(value + delta), None).is_ok()
        || shift_in_place(object, id, value + delta)
}

/// Rewrite the value of an existing property (also those without a known header).
fn shift_in_place(object: &mut PictureObject, id: u32, value: f64) -> bool {
    if let Some(prop) = object.props.iter_mut().find(|p| p.id == id && is_plain(p)) {
        if let Some(last) = prop.fields.iter().rposition(|f| !f.starts_with('<')) {
            prop.fields[last] = fmt_g(value);
            return true;
        }
    }
    false
}

fn shift_vertices(object: &mut PictureObject, dx: f64, dy: f64, report: &mut EditReport) {
    match object.kind {
        1 => {
            for (id, delta) in [(1000, dx), (1001, dy), (1002, dx), (1003, dy)] {
                shift_number(object, id, delta);
            }
        }
        5 | 19 => {
            let count = object.number(1000).unwrap_or(0.0) as u32;
            for i in 0..count {
                shift_number(object, 1001 + i, dx);
                shift_number(object, 1256 + i, dy);
            }
        }
        20 => {
            for i in 0..3 {
                shift_number(object, 1000 + i, dx);
                shift_number(object, 1003 + i, dy);
            }
        }
        2..=4 => {
            if object.props.iter().any(|p| (1000..1300).contains(&p.id)) {
                report.warn(format!(
                    "object kind {} has vertex properties 1000..; their layout is unverified, vertices not shifted",
                    object.kind
                ));
            }
        }
        _ => {}
    }
}

fn shift_subtree(object: &mut PictureObject, dx: f64, dy: f64, report: &mut EditReport) {
    shift_number(object, 1, dx);
    shift_number(object, 2, dy);
    shift_vertices(object, dx, dy, report);
    for child in &mut object.children {
        shift_subtree(child, dx, dy, report);
    }
}

/// Move an object (and everything below it) by `(dx, dy)`.
///
/// The object's own `7:1/7:2` is made explicit when it was inherited from the parent;
/// descendants with explicit coordinates and all vertex properties are shifted too.
pub fn move_object(doc: &mut PicDocument, id: u32, dx: f64, dy: f64) -> Result<EditReport> {
    let path = require_path(&doc.picture, id)?;
    if path.len() == 1 {
        return Err(Error::InvalidArgument(
            "the picture root cannot be moved".into(),
        ));
    }
    let geometry = effective_geometry(&doc.picture, &path).expect("path found");
    let mut report = EditReport::default();
    let object = object_at_mut(&mut doc.picture, &path).expect("path found");
    for (id, base, delta) in [(1u32, geometry[0], dx), (2, geometry[1], dy)] {
        if object.number(id).is_none() {
            set_prop(object, id, PropValue::Float(base), None)?;
        }
        shift_number(object, id, delta);
    }
    shift_vertices(object, dx, dy, &mut report);
    for child in &mut object.children {
        shift_subtree(child, dx, dy, &mut report);
    }
    Ok(report)
}

/// Resize an object (`7:3` / `7:4`). Children are not rescaled.
pub fn resize_object(
    doc: &mut PicDocument,
    id: u32,
    width: f64,
    height: f64,
) -> Result<EditReport> {
    let path = require_path(&doc.picture, id)?;
    let object = object_at_mut(&mut doc.picture, &path).expect("path found");
    set_prop(object, 3, PropValue::Float(width), None)?;
    set_prop(object, 4, PropValue::Float(height), None)?;
    let mut report = EditReport::default();
    if object.kind == 1 || object.kind == 5 || object.kind == 19 || object.kind == 20 {
        report
            .warn("vertex properties are not recomputed; edit the vertices for lines and polygons");
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------
// Add / delete / rename
// ---------------------------------------------------------------------------------------

/// A shape the editor writes with a small, well known property set.
#[derive(Clone, Debug, PartialEq)]
pub enum NewShape {
    Rect {
        fill: i64,
        line_color: i64,
    },
    Ellipse {
        fill: i64,
        line_color: i64,
    },
    Line {
        x2: f64,
        y2: f64,
        color: i64,
        width: f64,
    },
    Text {
        text: String,
        font: String,
        size_pt: f64,
        color: i64,
        align: i64,
    },
}

/// Default object name: vendor kind name + instance id (`rect1234567`).
pub fn default_name(kind: u32, id: u32) -> String {
    let base = match kind {
        201 => "Widget",
        other => kind_name(other),
    };
    format!("{base}{id}")
}

fn base_props(kind: u32, id: u32, parent: u32, name: &str) -> Vec<PictureProp> {
    let mut object = PictureObject {
        kind,
        ..PictureObject::default()
    };
    let _ = set_prop(&mut object, 191, PropValue::Text(name.to_owned()), None);
    let _ = set_prop(&mut object, 192, PropValue::Int(i64::from(id)), None);
    let _ = set_prop(&mut object, 194, PropValue::Int(i64::from(parent)), None);
    object.props
}

/// Build a new object of `shape` at `(x, y)` with size `(w, h)`.
pub fn build_shape(
    shape: &NewShape,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    id: u32,
    parent: u32,
) -> PictureObject {
    let (kind, prefix_name) = match shape {
        NewShape::Rect { .. } => (11, default_name(11, id)),
        NewShape::Ellipse { .. } => (13, default_name(13, id)),
        NewShape::Line { .. } => (1, default_name(1, id)),
        NewShape::Text { .. } => (31, default_name(31, id)),
    };
    let mut object = PictureObject {
        kind,
        props: base_props(kind, id, parent, &prefix_name),
        ..PictureObject::default()
    };
    let put = |o: &mut PictureObject, prop: u32, v: PropValue| {
        let _ = set_prop(o, prop, v, None);
    };
    put(&mut object, 1, PropValue::Float(x));
    put(&mut object, 2, PropValue::Float(y));
    match shape {
        NewShape::Rect { fill, line_color } | NewShape::Ellipse { fill, line_color } => {
            put(&mut object, 3, PropValue::Float(w));
            put(&mut object, 4, PropValue::Float(h));
            put(&mut object, 28, PropValue::Int(*fill));
            put(&mut object, 84, PropValue::Int(*line_color));
        }
        NewShape::Line {
            x2,
            y2,
            color,
            width,
        } => {
            put(&mut object, 3, PropValue::Float((x2 - x).abs()));
            put(&mut object, 4, PropValue::Float((y2 - y).abs()));
            put(&mut object, 84, PropValue::Int(*color));
            put(&mut object, 81, PropValue::Float(*width));
            // Vertices (x1, y1, x2, y2) and the length the vendor keeps in 7:1009.
            let vertex = |id: u32, value: f64| {
                new_prop(
                    id,
                    ["17", "0", "0", "25", if id % 2 == 0 { "6" } else { "7" }].map(str::to_owned),
                    &PropValue::Float(value),
                )
            };
            for (prop, value) in [(1000, x), (1001, y), (1002, *x2), (1003, *y2)] {
                let at = object
                    .props
                    .iter()
                    .position(|p| p.id > prop)
                    .unwrap_or(object.props.len());
                object.props.insert(at, vertex(prop, value));
            }
            let length = ((x2 - x).powi(2) + (y2 - y).powi(2)).sqrt();
            let at = object
                .props
                .iter()
                .position(|p| p.id > 1009)
                .unwrap_or(object.props.len());
            object.props.insert(
                at,
                new_prop(
                    1009,
                    ["17", "0", "0", "27", "0"].map(str::to_owned),
                    &PropValue::Float(length),
                ),
            );
        }
        NewShape::Text {
            text,
            font,
            size_pt,
            color,
            align,
        } => {
            put(&mut object, 3, PropValue::Float(w));
            put(&mut object, 4, PropValue::Float(h));
            put(&mut object, 100, PropValue::Text(text.clone()));
            put(&mut object, 101, PropValue::Text(font.clone()));
            put(&mut object, 103, PropValue::Float(*size_pt));
            put(&mut object, 107, PropValue::Int(*color));
            put(&mut object, 117, PropValue::Int(*align));
        }
    }
    object
}

/// Deep copy `source` with fresh instance ids, `7:194` parent ids and default names
/// renamed to the new ids. Returns the copy and the (old id, new id) pairs.
pub fn clone_with_new_ids(
    source: &PictureObject,
    parent_id: u32,
    alloc: &mut IdAlloc,
) -> (PictureObject, Vec<(u32, u32)>) {
    let mut copy = source.clone();
    let mut pairs = Vec::new();
    renumber(&mut copy, parent_id, alloc, &mut pairs);
    (copy, pairs)
}

fn renumber(
    object: &mut PictureObject,
    parent_id: u32,
    alloc: &mut IdAlloc,
    pairs: &mut Vec<(u32, u32)>,
) {
    let old = object.instance_id();
    let new = alloc.alloc();
    if let Some(old) = old {
        pairs.push((old, new));
    }
    let _ = set_prop(object, 192, PropValue::Int(i64::from(new)), None);
    if parent_id != 0 {
        let _ = set_prop(object, 194, PropValue::Int(i64::from(parent_id)), None);
    }
    // A default name carries the id it was created with: keep the convention.
    if let (Some(old), Some(name)) = (old, object.value(191).map(str::to_owned)) {
        if let Some(prefix) = name.strip_suffix(&old.to_string()) {
            if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_alphabetic()) {
                let _ = set_prop(object, 191, PropValue::Text(format!("{prefix}{new}")), None);
            }
        }
    }
    for child in &mut object.children {
        renumber(child, new, alloc, pairs);
    }
}

/// Append `object` as the last (top-most) child of the object `parent_id`.
pub fn add_child(
    doc: &mut PicDocument,
    parent_id: u32,
    object: PictureObject,
) -> Result<EditReport> {
    let path = require_path(&doc.picture, parent_id)?;
    let parent = object_at_mut(&mut doc.picture, &path).expect("path found");
    if !matches!(parent.kind, 100 | 101 | 1001) {
        return Err(Error::InvalidArgument(format!(
            "object {parent_id} (kind {}) cannot hold children; use the canvas (101) or a composite (100)",
            parent.kind
        )));
    }
    parent.children.push(object);
    Ok(EditReport::default())
}

/// Id of the picture's canvas (`101`), the usual parent of new objects.
pub fn canvas_id(picture: &Picture) -> Option<u32> {
    picture
        .roots
        .iter()
        .flat_map(|root| root.children.iter())
        .find(|object| object.kind == 101)
        .and_then(PictureObject::instance_id)
}

/// Remove an object subtree. Returns the instance ids of all removed `104` (special widget)
/// objects: their `.dtx` records have to go too.
pub fn delete_object(doc: &mut PicDocument, id: u32) -> Result<(Vec<u32>, EditReport)> {
    let path = require_path(&doc.picture, id)?;
    if path.len() == 1 {
        return Err(Error::InvalidArgument(
            "the picture root cannot be deleted; delete the picture instead".into(),
        ));
    }
    let (last, parent_path) = path.split_last().expect("non-empty");
    let parent = object_at_mut(&mut doc.picture, parent_path).expect("path found");
    let removed = parent.children.remove(*last);
    let mut widgets = Vec::new();
    walk_ids(&removed, &mut |o| {
        if o.kind == 104 {
            if let Some(id) = o.instance_id() {
                widgets.push(id);
            }
        }
    });
    let mut report = EditReport::default();
    if removed.kind == 101 {
        report.warn("deleted the canvas: the picture has no background any more");
    }
    Ok((widgets, report))
}

/// Move an object one step in z-order among its siblings (`+1` forward / `-1` backward).
pub fn reorder(doc: &mut PicDocument, id: u32, delta: i32) -> Result<()> {
    let path = require_path(&doc.picture, id)?;
    let (last, parent_path) = path.split_last().expect("non-empty");
    if parent_path.is_empty() {
        return Ok(());
    }
    let parent = object_at_mut(&mut doc.picture, parent_path).expect("path found");
    let to = (*last as i64 + i64::from(delta)).clamp(0, parent.children.len() as i64 - 1) as usize;
    let item = parent.children.remove(*last);
    parent.children.insert(to, item);
    Ok(())
}

/// Rename an object (`7:191`).
pub fn rename_object(doc: &mut PicDocument, id: u32, name: &str) -> Result<()> {
    let path = require_path(&doc.picture, id)?;
    let object = object_at_mut(&mut doc.picture, &path).expect("path found");
    set_prop(object, 191, PropValue::Text(name.to_owned()), None)
}

// ---------------------------------------------------------------------------------------
// Links and events
// ---------------------------------------------------------------------------------------

/// Attach (or replace) a dynamic link on property `prop_id` of the object.
///
/// The property must exist (a link is a decoration of a stored value); for a property that
/// is not stored yet, give its initial value in `initial` and the header is taken from
/// [`default_header`].
pub fn set_link(
    doc: &mut PicDocument,
    id: u32,
    prop_id: u32,
    link: &Link,
    initial: Option<PropValue>,
) -> Result<EditReport> {
    let path = require_path(&doc.picture, id)?;
    let object = object_at_mut(&mut doc.picture, &path).expect("path found");
    let mut report = EditReport::default();
    if !object.props.iter().any(|p| p.id == prop_id) {
        let value = initial.ok_or_else(|| {
            Error::InvalidArgument(format!(
                "property {prop_id} is not stored on object {id}; pass an initial value"
            ))
        })?;
        set_prop(object, prop_id, value, None)?;
        report.warn(format!(
            "created property {prop_id} with the typical header; check it against a vendor save"
        ));
    }
    let prop = object
        .props
        .iter_mut()
        .find(|p| p.id == prop_id)
        .expect("just ensured");
    prop.set_typed_link(link);
    Ok(report)
}

/// Remove the dynamic link of a property.
pub fn clear_link(doc: &mut PicDocument, id: u32, prop_id: u32) -> Result<bool> {
    let path = require_path(&doc.picture, id)?;
    let object = object_at_mut(&mut doc.picture, &path).expect("path found");
    Ok(object
        .props
        .iter_mut()
        .find(|p| p.id == prop_id)
        .map(|p| {
            let had = !p.links.is_empty();
            p.clear_link();
            had
        })
        .unwrap_or(false))
}

/// Replace the events of an object.
pub fn set_events(doc: &mut PicDocument, id: u32, events: &[Event]) -> Result<EditReport> {
    let path = require_path(&doc.picture, id)?;
    let object = object_at_mut(&mut doc.picture, &path).expect("path found");
    object.set_typed_events(events);
    let mut report = EditReport::default();
    if !events.is_empty() && object.number(230) != Some(1.0) {
        report.warn(
            "7:230 (响应事件) is not 1 on this object; the editor writes it for objects with events",
        );
    }
    Ok(report)
}

/// Rename every "打开画面 name" / "关闭画面 name" reference in a picture.
/// Returns how many actions changed.
pub fn rename_picture_references(doc: &mut PicDocument, old: &str, new: &str) -> usize {
    use crate::picture_runtime::Param;
    fn walk(object: &mut PictureObject, old: &str, new: &str, changed: &mut usize) {
        if !object.events.is_empty() {
            let mut events = object.typed_events();
            let mut touched = false;
            for event in &mut events {
                for action in &mut event.actions {
                    let slot = match action.code {
                        1 => 0,
                        2 => 1,
                        _ => continue,
                    };
                    if let Some(Param::Text(name)) = action.params.get_mut(slot) {
                        if name == old {
                            *name = new.to_owned();
                            touched = true;
                            *changed += 1;
                        }
                    }
                }
            }
            if touched {
                object.set_typed_events(&events);
            }
        }
        for child in &mut object.children {
            walk(child, old, new, changed);
        }
    }
    let mut changed = 0;
    for root in &mut doc.picture.roots {
        walk(root, old, new, &mut changed);
    }
    changed
}

/// Names of pictures opened or closed by actions of a picture (for delete warnings).
pub fn referenced_pictures(picture: &Picture) -> Vec<String> {
    use crate::picture_runtime::ActionOp;
    fn walk(object: &PictureObject, out: &mut Vec<String>) {
        for event in object.typed_events() {
            for action in &event.actions {
                match &action.op {
                    ActionOp::OpenPicture { name } | ActionOp::ClosePicture { name, .. }
                        if !name.is_empty() =>
                    {
                        out.push(name.clone());
                    }
                    _ => {}
                }
            }
        }
        for child in &object.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    for root in &picture.roots {
        walk(root, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_edit::serialize::PicDocument;

    fn sample() -> PicDocument {
        let mut root = PictureObject {
            kind: 1001,
            props: base_props(1001, 100, 0, "P1"),
            ..PictureObject::default()
        };
        set_prop(&mut root, 3, PropValue::Float(238.0), None).unwrap();
        set_prop(&mut root, 4, PropValue::Float(210.0), None).unwrap();
        let mut canvas = PictureObject {
            kind: 101,
            props: base_props(101, 101, 100, "canvas101"),
            ..PictureObject::default()
        };
        set_prop(&mut canvas, 3, PropValue::Float(238.0), None).unwrap();
        set_prop(&mut canvas, 4, PropValue::Float(210.0), None).unwrap();
        root.children.push(canvas);
        PicDocument::new(Picture { roots: vec![root] })
    }

    #[test]
    fn props_stay_sorted_and_counted() {
        let doc = sample();
        let ids: Vec<u32> = doc.picture.roots[0].props.iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![3, 4, 191, 192, 194]);
        let text = doc.to_text();
        assert!(text.contains("<P>\n7  \n3\n1\n0\n0\n30\n3\n238\n</P>"));
    }

    #[test]
    fn add_move_restyle_delete() {
        let mut doc = sample();
        let mut alloc = IdAlloc::new(max_instance_id(&doc.picture));
        let id = alloc.alloc();
        let rect = build_shape(
            &NewShape::Rect {
                fill: colorref(255, 0, 0),
                line_color: 0,
            },
            10.0,
            20.0,
            30.0,
            40.0,
            id,
            101,
        );
        add_child(&mut doc, 101, rect).unwrap();
        move_object(&mut doc, id, 5.0, -2.5).unwrap();
        let path = find_path(&doc.picture, id).unwrap();
        let object = object_at(&doc.picture, &path).unwrap();
        assert_eq!(object.number(1), Some(15.0));
        assert_eq!(object.number(2), Some(17.5));
        assert_eq!(object.value(191), Some(format!("rect{id}").as_str()));
        restyle(
            &mut doc,
            id,
            &Style {
                fill: Some(colorref(0, 255, 0)),
                ..Style::default()
            },
        )
        .unwrap();
        let object = object_at(&doc.picture, &path).unwrap();
        assert_eq!(object.number(28), Some(65280.0));
        let (widgets, _) = delete_object(&mut doc, id).unwrap();
        assert!(widgets.is_empty());
        assert!(find_path(&doc.picture, id).is_none());
        // The text survives a parse round trip.
        let text = doc.to_text();
        let again = PicDocument::parse(&text).unwrap();
        assert_eq!(again.to_text(), text);
    }

    #[test]
    fn clone_gets_fresh_ids_and_names() {
        let mut alloc = IdAlloc::new(500);
        let source = build_shape(
            &NewShape::Rect {
                fill: 1,
                line_color: 2,
            },
            0.0,
            0.0,
            1.0,
            1.0,
            42,
            41,
        );
        let (copy, pairs) = clone_with_new_ids(&source, 7, &mut alloc);
        assert_eq!(pairs, vec![(42, 501)]);
        assert_eq!(copy.instance_id(), Some(501));
        assert_eq!(copy.value(194), Some("7"));
        assert_eq!(copy.value(191), Some("rect501"));
    }

    #[test]
    fn line_move_shifts_vertices() {
        let mut doc = sample();
        let line = build_shape(
            &NewShape::Line {
                x2: 60.0,
                y2: 10.0,
                color: 0,
                width: 1.0,
            },
            10.0,
            10.0,
            0.0,
            0.0,
            200,
            101,
        );
        add_child(&mut doc, 101, line).unwrap();
        move_object(&mut doc, 200, 1.0, 2.0).unwrap();
        let path = find_path(&doc.picture, 200).unwrap();
        let line = object_at(&doc.picture, &path).unwrap();
        assert_eq!(
            [1000, 1001, 1002, 1003].map(|id| line.number(id).unwrap()),
            [11.0, 12.0, 61.0, 12.0]
        );
    }
}
