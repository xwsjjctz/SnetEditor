//! Special widgets (`<O>` kind 104) and their `.dtx` records.
//!
//! A kind-104 object in the `.pic` only carries geometry, name, id and `7:310` (the widget
//! kind); the widget's own data lives in the `.dtx` record whose key is the object's `7:192`.
//! Record layouts supported by this editor:
//!
//! | `7:310` | record | meaning |
//! |---|---|---|
//! | 11201 | 132 bytes | button: `+12` text colour, `+16` fill, `+32` font size x10, `+36` text[64], `+100` font[32] |
//! | 30000 | 208 bytes | value box: `+0` point packed index, `+4` decimals, `+8` unit[32], `+48` font size, `+92` value colour, `+96` alarm colour, `+112` tag[64], `+176` fill |
//! | 20001 | 20 bytes | bar: `+0` full scale, `+4` point packed index |
//!
//! The other bytes of a record are not understood, so a new widget is always made by
//! **copying an existing record** of the same kind and patching these fields.

use encoding_rs::GB18030;

use crate::error::{Error, Result};
use crate::picture::PictureObject;
use crate::picture_edit::ops::{
    add_child, clone_with_new_ids, find_path, object_at, require_path, EditReport, IdAlloc,
};
use crate::picture_edit::serialize::PicDocument;
use crate::picture_edit::{DtxFile, DtxRecord};

/// Record length of a known widget kind.
pub fn record_len(widget_kind: u32) -> Option<usize> {
    match widget_kind {
        11201 => Some(132),
        30000 => Some(208),
        20001 => Some(20),
        _ => None,
    }
}

fn put_u32(body: &mut [u8], at: usize, value: u32) -> Result<()> {
    body.get_mut(at..at + 4)
        .ok_or_else(|| Error::InvalidArgument(format!("record too short for offset {at}")))?
        .copy_from_slice(&value.to_le_bytes());
    Ok(())
}

fn put_text(body: &mut [u8], at: usize, len: usize, text: &str) -> Result<()> {
    let (bytes, _, errors) = GB18030.encode(text);
    if errors {
        return Err(Error::InvalidArgument(
            "widget text has characters outside GBK".into(),
        ));
    }
    if bytes.len() >= len {
        return Err(Error::InvalidArgument(format!(
            "widget text is {} bytes; the field holds {} plus a NUL",
            bytes.len(),
            len - 1
        )));
    }
    let field = body
        .get_mut(at..at + len)
        .ok_or_else(|| Error::InvalidArgument(format!("record too short for offset {at}")))?;
    field.fill(0);
    field[..bytes.len()].copy_from_slice(&bytes);
    Ok(())
}

fn get_text(body: &[u8], at: usize, len: usize) -> String {
    let Some(field) = body.get(at..at + len) else {
        return String::new();
    };
    let end = field.iter().position(|&b| b == 0).unwrap_or(len);
    GB18030.decode(&field[..end]).0.into_owned()
}

/// Button (`7:310 = 11201`) accessors over a 132-byte record.
pub struct ButtonRecord<'a>(pub &'a mut Vec<u8>);

impl ButtonRecord<'_> {
    pub fn text(&self) -> String {
        get_text(self.0, 36, 64)
    }
    pub fn set_text(&mut self, text: &str) -> Result<()> {
        put_text(self.0, 36, 64, text)
    }
    pub fn set_font(&mut self, font: &str, size_pt: f64) -> Result<()> {
        put_text(self.0, 100, 32, font)?;
        put_u32(self.0, 32, (size_pt * 10.0).round() as u32)
    }
    pub fn set_colors(&mut self, text_colorref: u32, fill_colorref: u32) -> Result<()> {
        put_u32(self.0, 12, text_colorref)?;
        put_u32(self.0, 16, fill_colorref)
    }
}

/// Value box (`7:310 = 30000`) accessors over a 208-byte record.
pub struct ValueBoxRecord<'a>(pub &'a mut Vec<u8>);

impl ValueBoxRecord<'_> {
    pub fn tag(&self) -> String {
        get_text(self.0, 112, 64)
    }
    pub fn set_tag(&mut self, tag: &str) -> Result<()> {
        put_text(self.0, 112, 64, tag)
    }
    /// `+0`: the point's packed index (the editor stores the number it resolved at design
    /// time; renaming a point does not change it).
    pub fn set_point_index(&mut self, packed_index: u32) -> Result<()> {
        put_u32(self.0, 0, packed_index)
    }
    pub fn set_decimals(&mut self, decimals: u32) -> Result<()> {
        put_u32(self.0, 4, decimals)
    }
    pub fn set_unit(&mut self, unit: &str) -> Result<()> {
        put_text(self.0, 8, 32, unit)
    }
}

/// Copy the kind-104 object `source_id` (and its `.dtx` record) as a child of `parent_id`,
/// shifted by `(dx, dy)`. Returns the new instance id.
pub fn clone_special_widget(
    doc: &mut PicDocument,
    dtx: &mut DtxFile,
    source_id: u32,
    parent_id: u32,
    dx: f64,
    dy: f64,
    alloc: &mut IdAlloc,
) -> Result<(u32, EditReport)> {
    let path = require_path(&doc.picture, source_id)?;
    let source: PictureObject = object_at(&doc.picture, &path).expect("path found").clone();
    if source.kind != 104 {
        return Err(Error::InvalidArgument(format!(
            "object {source_id} is kind {}, not a special widget (104)",
            source.kind
        )));
    }
    let mut report = EditReport::default();
    let body = match dtx.get(source_id) {
        Some(record) => record.body.clone(),
        None => {
            report.warn("source widget has no .dtx record; the copy will not have one either");
            Vec::new()
        }
    };
    let (copy, pairs) = clone_with_new_ids(&source, parent_id, alloc);
    let new_id = pairs.first().map(|p| p.1).expect("top-level id");
    add_child(doc, parent_id, copy)?;
    if !body.is_empty() {
        dtx.records.push(DtxRecord { id: new_id, body });
    }
    let new_path = find_path(&doc.picture, new_id).expect("just added");
    let _ = new_path;
    crate::picture_edit::ops::move_object(doc, new_id, dx, dy)?;
    Ok((new_id, report))
}

/// Drop the `.dtx` records of removed special widgets.
pub fn remove_widget_records(dtx: &mut DtxFile, ids: &[u32]) -> usize {
    ids.iter().map(|id| dtx.remove(*id)).sum()
}

/// Drop every record whose id no `104` object of the picture carries any more (a `.dtx` with
/// stale records loads fine but keeps growing).
pub fn prune_orphan_records(doc: &PicDocument, dtx: &mut DtxFile) -> usize {
    fn collect(object: &PictureObject, ids: &mut Vec<u32>) {
        if object.kind == 104 {
            ids.extend(object.instance_id());
        }
        for child in &object.children {
            collect(child, ids);
        }
    }
    let mut ids = Vec::new();
    for root in &doc.picture.roots {
        collect(root, &mut ids);
    }
    let before = dtx.records.len();
    dtx.records.retain(|r| ids.contains(&r.id));
    before - dtx.records.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_text_round_trips_in_gbk() {
        let mut body = vec![0u8; 132];
        let mut button = ButtonRecord(&mut body);
        button.set_text("启动").unwrap();
        assert_eq!(button.text(), "启动");
        assert!(button.set_text(&"字".repeat(40)).is_err());
        button.set_font("微软雅黑", 12.0).unwrap();
        assert_eq!(&body[32..36], &120u32.to_le_bytes());
    }
}
