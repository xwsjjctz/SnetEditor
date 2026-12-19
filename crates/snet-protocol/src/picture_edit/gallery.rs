//! Gallery libraries (`*.glr`) and gallery instances (`<O>` kind 103) in pictures.
//!
//! A `.glr` is a CRLF text with one `<sfz>` header per element; every top-level `<O>` (kind
//! 103) is one library element with its own children, `7:198` = library group name. Inserting
//! an element into a picture is a deep copy: the instance carries all of its children (there
//! is no reference to the library), with fresh instance ids and **absolute picture
//! coordinates** - an element sits at its own origin in the library, an instance's children
//! are positioned in the picture (checked on the local projects).
//!
//! The `Gallery/*.svg|*.wmf` files next to the libraries are the element icons of the editor's
//! library panel; a picture does not need them.

use crate::error::{Error, Result};
use crate::picture::{Picture, PictureObject};
use crate::picture_edit::ops::{
    add_child, clone_with_new_ids, set_prop, EditReport, IdAlloc, PropValue,
};
use crate::picture_edit::serialize::PicDocument;

/// Names of the elements of a library document.
pub fn element_names(library: &PicDocument) -> Vec<String> {
    library
        .picture
        .roots
        .iter()
        .filter_map(|root| root.value(191).map(str::to_owned))
        .collect()
}

/// The element called `name` (`7:191`).
pub fn find_element<'a>(library: &'a Picture, name: &str) -> Option<&'a PictureObject> {
    library
        .roots
        .iter()
        .find(|root| root.value(191) == Some(name))
}

fn affine(value: f64, origin: f64, scale: f64, target: f64) -> f64 {
    target + (value - origin) * scale
}

fn put(object: &mut PictureObject, id: u32, value: f64) {
    // The property exists (we only transform stored ones).
    let _ = set_prop(object, id, PropValue::Float(value), None);
}

fn transform(
    object: &mut PictureObject,
    from: (f64, f64),
    scale: (f64, f64),
    to: (f64, f64),
    report: &mut EditReport,
) {
    let map_x = |v: f64| affine(v, from.0, scale.0, to.0);
    let map_y = |v: f64| affine(v, from.1, scale.1, to.1);
    if let Some(v) = object.number(1) {
        put(object, 1, map_x(v));
    }
    if let Some(v) = object.number(2) {
        put(object, 2, map_y(v));
    }
    if let Some(v) = object.number(3) {
        put(object, 3, v * scale.0);
    }
    if let Some(v) = object.number(4) {
        put(object, 4, v * scale.1);
    }
    match object.kind {
        1 => {
            for (id, is_x) in [(1000, true), (1001, false), (1002, true), (1003, false)] {
                if let Some(v) = object.number(id) {
                    put(object, id, if is_x { map_x(v) } else { map_y(v) });
                }
            }
            if object.number(1009).is_some() && scale != (1.0, 1.0) {
                report.warn("line length 7:1009 not rescaled");
            }
        }
        5 | 19 => {
            let count = object.number(1000).unwrap_or(0.0) as u32;
            for i in 0..count {
                if let Some(v) = object.number(1001 + i) {
                    put(object, 1001 + i, map_x(v));
                }
                if let Some(v) = object.number(1256 + i) {
                    put(object, 1256 + i, map_y(v));
                }
            }
        }
        20 => {
            for i in 0..3 {
                if let Some(v) = object.number(1000 + i) {
                    put(object, 1000 + i, map_x(v));
                }
                if let Some(v) = object.number(1003 + i) {
                    put(object, 1003 + i, map_y(v));
                }
            }
        }
        2..=4 => {
            if object.props.iter().any(|p| (1000..1300).contains(&p.id)) {
                report.warn(format!(
                    "kind {} vertices are not transformed (layout unverified)",
                    object.kind
                ));
            }
        }
        _ => {}
    }
    for child in &mut object.children {
        transform(child, from, scale, to, report);
    }
}

/// Insert library element `element` into the object `parent_id` of `doc`, with its top-left
/// corner at `(x, y)`; `size` rescales it (children are mapped proportionally), `None` keeps
/// the library size. Returns the new instance id.
pub fn insert_gallery_instance(
    doc: &mut PicDocument,
    parent_id: u32,
    element: &PictureObject,
    x: f64,
    y: f64,
    size: Option<(f64, f64)>,
    alloc: &mut IdAlloc,
) -> Result<(u32, EditReport)> {
    if element.kind != 103 {
        return Err(Error::InvalidArgument(format!(
            "library element is kind {}, expected 103",
            element.kind
        )));
    }
    let mut report = EditReport::default();
    let (mut copy, pairs) = clone_with_new_ids(element, parent_id, alloc);
    let new_id = pairs.first().map(|p| p.1).ok_or_else(|| {
        Error::InvalidArgument("library element has no instance id (7:192)".into())
    })?;
    let from = (
        element.number(1).unwrap_or(0.0),
        element.number(2).unwrap_or(0.0),
    );
    let (w, h) = (
        element.number(3).unwrap_or(1.0),
        element.number(4).unwrap_or(1.0),
    );
    let (nw, nh) = size.unwrap_or((w, h));
    let scale = (
        if w.abs() > f64::EPSILON { nw / w } else { 1.0 },
        if h.abs() > f64::EPSILON { nh / h } else { 1.0 },
    );
    transform(&mut copy, from, scale, (x, y), &mut report);
    // The instance itself always stores its box.
    set_prop(&mut copy, 1, PropValue::Float(x), None)?;
    set_prop(&mut copy, 2, PropValue::Float(y), None)?;
    set_prop(&mut copy, 3, PropValue::Float(nw), None)?;
    set_prop(&mut copy, 4, PropValue::Float(nh), None)?;
    add_child(doc, parent_id, copy)?;
    report.warn(
        "7:197 / 7:198 / 9:* of the element are copied as they are; whether the editor rewrites 7:197 on insertion is unverified",
    );
    Ok((new_id, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_edit::ops::{build_shape, find_path, object_at, NewShape};

    #[test]
    fn instance_is_moved_and_scaled() {
        // A library element: 10x10 at (0,0) holding a 5x5 rectangle at (1,1).
        let mut element = PictureObject {
            kind: 103,
            ..PictureObject::default()
        };
        for (id, v) in [(1, 0.0), (2, 0.0), (3, 10.0), (4, 10.0)] {
            set_prop(&mut element, id, PropValue::Float(v), None).unwrap();
        }
        set_prop(&mut element, 191, PropValue::Text("E".into()), None).unwrap();
        set_prop(&mut element, 192, PropValue::Int(900), None).unwrap();
        element.children.push(build_shape(
            &NewShape::Rect {
                fill: 1,
                line_color: 2,
            },
            1.0,
            1.0,
            5.0,
            5.0,
            901,
            900,
        ));
        let canvas = build_shape(
            &NewShape::Rect {
                fill: 0,
                line_color: 0,
            },
            0.0,
            0.0,
            100.0,
            100.0,
            2,
            1,
        );
        let mut canvas = canvas;
        canvas.kind = 101;
        let mut root = PictureObject {
            kind: 1001,
            ..PictureObject::default()
        };
        set_prop(&mut root, 192, PropValue::Int(1), None).unwrap();
        root.children.push(canvas);
        let mut doc = PicDocument::new(Picture { roots: vec![root] });
        let mut alloc = IdAlloc::new(1000);
        let (id, _) = insert_gallery_instance(
            &mut doc,
            2,
            &element,
            50.0,
            60.0,
            Some((20.0, 20.0)),
            &mut alloc,
        )
        .unwrap();
        let path = find_path(&doc.picture, id).unwrap();
        let instance = object_at(&doc.picture, &path).unwrap();
        assert_eq!(instance.number(1), Some(50.0));
        assert_eq!(instance.number(3), Some(20.0));
        let rect = &instance.children[0];
        assert_eq!(rect.number(1), Some(52.0));
        assert_eq!(rect.number(2), Some(62.0));
        assert_eq!(rect.number(3), Some(10.0));
        assert_ne!(rect.instance_id(), Some(901));
        assert_eq!(rect.value(194), Some(id.to_string().as_str()));
    }
}
