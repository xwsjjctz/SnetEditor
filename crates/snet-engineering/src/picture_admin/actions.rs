//! Picture operations shared by standalone pic edit and offline engineering batches.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use snet_protocol::{
    picture_edit::{
        add_child, canvas_id, clear_link, clone_special_widget, clone_with_new_ids, delete_object,
        find_path_by_name, move_object, object_at, object_at_mut, remove_widget_records,
        require_path, resize_object, set_link, set_prop, EditReport, NewPicture, PictureProject,
        PropValue,
    },
    picture_runtime::{Link, LinkRule, ScriptType},
};

mod layout;
pub(crate) use layout::validate_moves;
pub use layout::{ShapeSpec, StyleSpec};

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PicKind {
    #[default]
    Popup,
    Main,
}

fn root_group() -> String {
    "Root".to_owned()
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PicOp {
    /// Retarget one OpenPicture action on the specified instance and event.
    SetPopupTarget {
        picture: String,
        object: u32,
        event: String,
        from: String,
        target: String,
    },
    NewPicture {
        name: String,
        #[serde(default)]
        kind: PicKind,
        /// Group of a popup (a main picture always goes to `Root`).
        group: Option<String>,
        width: f64,
        height: f64,
        position: Option<[f64; 2]>,
        /// COLORREF of the canvas, default `0xC0C0C0`.
        background: Option<i64>,
        #[serde(default)]
        comment: String,
    },
    DeletePicture {
        name: String,
        #[serde(default = "default_true")]
        check_references: bool,
    },
    RenamePicture {
        from: String,
        to: String,
        #[serde(default = "default_true")]
        update_references: bool,
    },
    CopyPicture {
        from: String,
        to: String,
        group: String,
    },
    MovePicture {
        name: String,
        group: String,
    },
    AddGroup {
        #[serde(default = "root_group")]
        parent: String,
        name: String,
    },
    DeleteGroup {
        name: String,
    },
    RenameGroup {
        from: String,
        to: String,
    },
    SetStartup {
        name: String,
    },
    SetOrder {
        names: Vec<String>,
    },
    /// Give one property of an object a dynamic link (`7:<prop>` → expression).
    SetLink {
        picture: String,
        object: ObjectRef,
        prop: u32,
        /// Link text exactly as the vendor stores it, e.g. `TAG_A.AV` or `not P0102_Y`.
        expression: String,
    },
    /// Set one plain (`7:<prop>` < 9000) property: number, string or boolean.
    SetValue {
        picture: String,
        object: ObjectRef,
        prop: u32,
        value: Value,
    },
    /// Copy an object (with its children, `.dtx` record, links and events) inside the same
    /// picture, offset by `dx`/`dy`, optionally resized. The new instance ids are allocated
    /// like the vendor editor does.
    CloneObject {
        picture: String,
        /// Picture the object is taken from; the target picture when omitted.
        from_picture: Option<String>,
        from_id: u32,
        /// Parent instance id; the picture canvas when omitted.
        parent: Option<u32>,
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
        width: Option<f64>,
        height: Option<f64>,
    },
    /// Replace a static gallery body, keeping the target identity, tooltip and events.
    ReplaceAppearance {
        picture: String,
        object: u32,
        from_id: u32,
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
        behind: Option<u32>,
    },
    /// Remove the dynamic link of one property (the object falls back to its static value).
    ClearLink {
        picture: String,
        object: ObjectRef,
        prop: u32,
    },
    /// Delete an object (with its children) and the `.dtx` records of special widgets.
    DeleteObject {
        picture: String,
        object: ObjectRef,
    },
    /// Drop every event of an object (its actions go with them).
    ClearEvents {
        picture: String,
        object: ObjectRef,
    },
    /// Rewrite the target (and the 预设值) of the 赋值 actions of one event, leaving every
    /// other line — including the fields `snet` does not model — byte-for-byte.
    /// `event` takes `left_click`/`left_down`/… or the raw event number.
    SetEventTarget {
        picture: String,
        object: ObjectRef,
        event: String,
        /// Assignment target as the vendor stores it, e.g. `TAG_RUN.AV`.
        target: String,
        value: Option<f64>,
        /// Assignment method: `preset` (default), `add`, `sub`, `mul`, `div`, `and`, `or`,
        /// `xor`, `not`.
        method: Option<String>,
    },
    /// Move one object (and its subtree) by `(dx, dy)` pixels. `object` must be a unique
    /// instance id; the picture root and canvas are refused.
    MoveObject {
        picture: String,
        object: u32,
        dx: f64,
        dy: f64,
    },
    /// Move several disjoint objects by the same `(dx, dy)`. Duplicate ids and
    /// ancestor/descendant pairs are refused.
    MoveObjects {
        picture: String,
        objects: Vec<u32>,
        dx: f64,
        dy: f64,
    },
    /// Add a rect / ellipse / line / text shape under `parent` (default: the picture canvas).
    AddShape {
        picture: String,
        #[serde(default)]
        parent: Option<u32>,
        shape: ShapeSpec,
    },
    /// Restyle one unique instance id through the library `Style` properties.
    Restyle {
        picture: String,
        object: u32,
        style: StyleSpec,
    },
}

/// An object selector: its instance id (`7:192`) or its 屏显名称 (`7:191`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ObjectRef {
    Id(u32),
    Name(String),
}

/// Apply one picture op; returns a one-line result and the library's warnings.
pub fn apply_pic_op(project: &mut PictureProject, op: &PicOp) -> Result<(String, Vec<String>)> {
    Ok(match op {
        PicOp::NewPicture {
            name,
            kind,
            group,
            width,
            height,
            position,
            background,
            comment,
        } => {
            let mut spec = match kind {
                PicKind::Popup => NewPicture::popup(
                    name,
                    group
                        .as_deref()
                        .context("a popup picture needs \"group\" (a main picture goes to Root)")?,
                    *width,
                    *height,
                ),
                PicKind::Main => {
                    ensure!(
                        group.as_deref().is_none_or(|g| g == "Root"),
                        "a main picture always goes to Root"
                    );
                    NewPicture::main(name, *width, *height)
                }
            };
            spec.position = position.map(|[x, y]| (x, y));
            if let Some(background) = background {
                spec.background = *background;
            }
            spec.comment = comment.clone();
            let (id, report) = project.new_picture(&spec)?;
            (format!("created, root id {id}"), report.warnings)
        }
        PicOp::DeletePicture {
            name,
            check_references,
        } => {
            let report = project.delete_picture(name, *check_references)?;
            ("deleted".to_owned(), report.warnings)
        }
        PicOp::RenamePicture {
            from,
            to,
            update_references,
        } => {
            let report = project.rename_picture(from, to, *update_references)?;
            ("renamed".to_owned(), report.warnings)
        }
        PicOp::CopyPicture { from, to, group } => {
            let (id, report) = project.copy_picture(from, to, group)?;
            (format!("copied, root id {id}"), report.warnings)
        }
        PicOp::MovePicture { name, group } => {
            let report = project.move_picture(name, group)?;
            ("moved".to_owned(), report.warnings)
        }
        PicOp::AddGroup { parent, name } => {
            let (gid, report) = project.add_group(parent, name)?;
            (format!("group id {gid}"), report.warnings)
        }
        PicOp::DeleteGroup { name } => {
            let report = project.delete_group(name)?;
            ("deleted with its pictures".to_owned(), report.warnings)
        }
        PicOp::RenameGroup { from, to } => {
            let report = project.rename_group(from, to)?;
            ("renamed".to_owned(), report.warnings)
        }
        PicOp::SetStartup { name } => {
            let report = project.set_startup_picture(name)?;
            ("startup picture set".to_owned(), report.warnings)
        }
        PicOp::SetOrder { names } => {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let report = project.set_picture_order(&refs)?;
            ("main-picture order set".to_owned(), report.warnings)
        }
        PicOp::SetLink {
            picture,
            object,
            prop,
            expression,
        } => {
            let expression = expression.clone();
            let report = project.edit(picture, |doc, _dtx, _alloc| {
                let id = resolve_object(doc, object)?;
                let link = Link {
                    expression: expression.clone(),
                    rule: LinkRule::Direct,
                    source_type: 0,
                    script_type: ScriptType::SinglePoint,
                };
                set_link(doc, id, *prop, &link, None)
            })?;
            (format!("7:{prop} linked to {expression}"), report.warnings)
        }
        PicOp::SetValue {
            picture,
            object,
            prop,
            value,
        } => {
            let value = prop_value(value)?;
            let shown = value.to_line();
            let report = project.edit(picture, |doc, _dtx, _alloc| {
                let id = resolve_object(doc, object)?;
                let path = require_path(&doc.picture, id)?;
                let obj = object_at_mut(&mut doc.picture, &path)
                    .ok_or_else(|| protocol_error("object vanished"))?;
                set_prop(obj, *prop, value.clone(), None)?;
                Ok(EditReport::default())
            })?;
            (format!("7:{prop} = {shown}"), report.warnings)
        }
        PicOp::CloneObject {
            picture,
            from_picture,
            from_id,
            parent,
            dx,
            dy,
            width,
            height,
        } => {
            let (dx, dy) = (*dx, *dy);
            let (width, height) = (*width, *height);
            // A cross-picture clone reads the source first: the edit borrows the target.
            let external = match from_picture {
                Some(other) if other != picture => {
                    let slot = project.picture(other)?;
                    let path = require_path(&slot.doc.picture, *from_id)?;
                    let object = object_at(&slot.doc.picture, &path)
                        .ok_or_else(|| protocol_error("source object vanished"))?
                        .clone();
                    ensure!(
                        object.kind != 104,
                        "cross-picture cloning of a special widget (104, with its .dtx record) is not supported; use the vendor editor"
                    );
                    Some(object)
                }
                _ => None,
            };
            let mut new_id = 0u32;
            let report = project.edit(picture, |doc, dtx, alloc| {
                let source = match &external {
                    Some(object) => object.clone(),
                    None => {
                        let path = require_path(&doc.picture, *from_id)?;
                        object_at(&doc.picture, &path)
                            .ok_or_else(|| protocol_error("object vanished"))?
                            .clone()
                    }
                };
                let parent_id = match parent {
                    Some(id) => *id,
                    None => canvas_id(&doc.picture)
                        .ok_or_else(|| protocol_error("the picture has no canvas"))?,
                };
                let mut report = EditReport::default();
                new_id = if source.kind == 104 {
                    clone_special_widget(doc, dtx, *from_id, parent_id, dx, dy, alloc)?.0
                } else {
                    let (copy, pairs) = clone_with_new_ids(&source, parent_id, alloc);
                    let id = pairs
                        .first()
                        .map(|pair| pair.1)
                        .ok_or_else(|| protocol_error("the clone got no instance id"))?;
                    add_child(doc, parent_id, copy)?;
                    report.merge(move_object(doc, id, dx, dy)?);
                    id
                };
                if let (Some(w), Some(h)) = (width, height) {
                    report.merge(resize_object(doc, new_id, w, h)?);
                }
                Ok(report)
            })?;
            (format!("cloned {from_id} as {new_id}"), report.warnings)
        }
        PicOp::ReplaceAppearance {
            picture,
            object,
            from_id,
            dx,
            dy,
            behind,
        } => layout::replace_appearance(project, picture, *object, *from_id, *dx, *dy, *behind)?,
        PicOp::ClearLink {
            picture,
            object,
            prop,
        } => {
            let mut had = false;
            let report = project.edit(picture, |doc, _dtx, _alloc| {
                let id = resolve_object(doc, object)?;
                had = clear_link(doc, id, *prop)?;
                Ok(EditReport::default())
            })?;
            let result = if had {
                format!("7:{prop} link removed")
            } else {
                format!("7:{prop} had no link")
            };
            (result, report.warnings)
        }
        PicOp::DeleteObject { picture, object } => {
            let mut removed = 0usize;
            let mut records = 0usize;
            let report = project.edit(picture, |doc, dtx, _alloc| {
                let id = resolve_object(doc, object)?;
                let (ids, report) = delete_object(doc, id)?;
                removed = ids.len();
                records = remove_widget_records(dtx, &ids);
                Ok(report)
            })?;
            (
                format!("{removed} object(s) deleted, {records} .dtx record(s) removed"),
                report.warnings,
            )
        }
        PicOp::ClearEvents { picture, object } => {
            let mut dropped = 0usize;
            let report = project.edit(picture, |doc, _dtx, _alloc| {
                let id = resolve_object(doc, object)?;
                let path = require_path(&doc.picture, id)?;
                let obj = object_at_mut(&mut doc.picture, &path)
                    .ok_or_else(|| protocol_error("object vanished"))?;
                dropped = obj
                    .events
                    .iter()
                    .filter(|line| line.trim() == "<E>")
                    .count();
                obj.events.clear();
                Ok(EditReport::default())
            })?;
            (format!("{dropped} event(s) removed"), report.warnings)
        }
        PicOp::SetPopupTarget {
            picture,
            object,
            event,
            from,
            target,
        } => {
            let report =
                project.set_popup_target(picture, *object, event_id(event)?, from, target)?;
            (format!("open picture {from} -> {target}"), report.warnings)
        }
        PicOp::SetEventTarget {
            picture,
            object,
            event,
            target,
            value,
            method,
        } => {
            let kind = event_id(event)?;
            let code = assign_code(method.as_deref())?;
            let (target, value) = (target.clone(), *value);
            let mut count = 0usize;
            let report = project.edit(picture, |doc, _dtx, _alloc| {
                let id = resolve_object(doc, object)?;
                let path = require_path(&doc.picture, id)?;
                let obj = object_at_mut(&mut doc.picture, &path)
                    .ok_or_else(|| protocol_error("object vanished"))?;
                count = retarget_assign(&mut obj.events, kind, &target, value, code)?;
                let mut report = EditReport::default();
                report.warn("仅替换了目标与预设值，动作记录里 snet 未建模的尾部字段原样保留");
                Ok(report)
            })?;
            (
                format!("{count} assignment(s) retargeted to {target}"),
                report.warnings,
            )
        }
        PicOp::MoveObject {
            picture,
            object,
            dx,
            dy,
        } => layout::translate(project, picture, &[*object], *dx, *dy)?,
        PicOp::MoveObjects {
            picture,
            objects,
            dx,
            dy,
        } => layout::translate(project, picture, objects, *dx, *dy)?,
        PicOp::AddShape {
            picture,
            parent,
            shape,
        } => layout::add(project, picture, *parent, shape)?,
        PicOp::Restyle {
            picture,
            object,
            style,
        } => layout::style(project, picture, *object, style)?,
    })
}

/// Resolve an [`ObjectRef`] to the object's instance id.
fn protocol_error(message: impl Into<String>) -> snet_protocol::Error {
    snet_protocol::Error::InvalidArgument(message.into())
}

fn resolve_object(
    doc: &snet_protocol::picture_edit::PicDocument,
    object: &ObjectRef,
) -> snet_protocol::Result<u32> {
    match object {
        ObjectRef::Id(id) => {
            require_path(&doc.picture, *id)?;
            Ok(*id)
        }
        ObjectRef::Name(name) => {
            let path = find_path_by_name(&doc.picture, name)
                .ok_or_else(|| protocol_error(format!("no object whose 屏显名称 is {name:?}")))?;
            object_at(&doc.picture, &path)
                .and_then(|obj| obj.instance_id())
                .ok_or_else(|| protocol_error(format!("object {name:?} has no 7:192 id")))
        }
    }
}

/// JSON value → picture property value (numbers without a fraction stay integers).
fn prop_value(value: &Value) -> anyhow::Result<PropValue> {
    Ok(match value {
        Value::Bool(flag) => PropValue::Int(i64::from(*flag)),
        Value::Number(number) => match number.as_i64() {
            Some(int) if number.as_f64() == Some(int as f64) => PropValue::Int(int),
            _ => PropValue::Float(number.as_f64().context("number out of range")?),
        },
        Value::String(text) => PropValue::Text(text.clone()),
        other => anyhow::bail!("unsupported property value {other}"),
    })
}

/// Event name (`left_click`) or raw event number → the stored event id.
fn event_id(event: &str) -> anyhow::Result<i64> {
    super::model::event_id(event).map_err(anyhow::Error::msg)
}

/// Assignment method name → the vendor action code (`18` 预设值, `19` 加, `20` 减, …).
fn assign_code(method: Option<&str>) -> anyhow::Result<i64> {
    Ok(
        match method.unwrap_or("preset").to_ascii_lowercase().as_str() {
            "preset" => 18,
            "add" => 19,
            "sub" => 20,
            "mul" => 21,
            "div" => 22,
            "and" => 24,
            "or" => 25,
            "xor" => 26,
            "not" => 27,
            other => anyhow::bail!("unknown assignment method {other:?}"),
        },
    )
}

/// Rewrite the method, the target and the 预设值 of the 赋值 actions of one event.
///
/// Each parameter is a (type, value) pair. Keep the first pair (confirmation)
/// and the operand type intact. Validate all actions before publishing any edit.
fn retarget_assign(
    lines: &mut [String],
    kind: i64,
    target: &str,
    value: Option<f64>,
    code: i64,
) -> snet_protocol::Result<usize> {
    use snet_protocol::picture_runtime::parse_events;
    if target.trim().is_empty()
        || target.contains('"')
        || target.chars().any(char::is_control)
        || value.is_some_and(|v| !v.is_finite() || code == 27)
    {
        return Err(protocol_error("invalid assignment target or operand"));
    }
    let before = parse_events(lines);
    let mut edited = lines.to_vec();
    let mut changed = 0;
    let mut current = None;
    let number = |i: usize| lines.get(i)?.trim().parse::<i64>().ok();
    for (index, line) in lines.iter().enumerate() {
        match line.trim() {
            "<E>" => current = number(index + 2),
            "</E>" => current = None,
            "<A>" if current == Some(kind) && number(index + 2) == Some(1) => {
                let at = index + 1;
                let count = number(at)
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|&n| n < lines.len() - at)
                    .ok_or_else(|| protocol_error("invalid assignment length"))?;
                let params = match (number(at + 2), number(at + 8)) {
                    (Some(18..=22 | 24..=27), Some(2)) => 2,
                    (Some(27), Some(1)) if code == 27 => 1,
                    _ => {
                        return Err(protocol_error(
                            "unsupported assignment method or parameters",
                        ))
                    }
                };
                if count < 8 + 2 * params
                    || lines.get(at + count + 1).is_none_or(|s| s.trim() != "</A>")
                    || lines[at + 1..=at + count]
                        .iter()
                        .any(|s| s.trim() == "</A>")
                    || !matches!(number(at + 9), Some(3 | 5))
                    || number(at + 10).is_none()
                {
                    return Err(protocol_error("unsupported or truncated assignment record"));
                }
                edited[at + 2] = code.to_string();
                edited[at + 7] = format!("\"{target}\"");
                if let Some(v) = value {
                    let operand = v.to_string();
                    match number(at + 11) {
                        Some(0 | 9) => (),
                        Some(3) if operand.parse::<i64>().is_ok() => (),
                        Some(5) if v == 0.0 || v == 1.0 => (),
                        Some(50) if operand.parse::<u64>().is_ok() => (),
                        _ => {
                            return Err(protocol_error(
                                "operand does not fit the stored parameter type",
                            ))
                        }
                    }
                    edited[at + 12] = operand;
                }
                changed += 1;
            }
            _ => (),
        }
    }
    if changed == 0 {
        return Err(protocol_error(format!(
            "no 赋值 action for event {kind} on that object"
        )));
    }
    // Tokenization can span physical lines. Reject any edit that changes the
    // parsed structure, confirmation, delay or an unrelated action.
    let mut after = parse_events(&edited);
    let mut matched = 0;
    for (old, new) in before
        .iter()
        .zip(&mut after)
        .filter(|(e, _)| e.kind.id() == kind)
    {
        for (a, b) in old
            .actions
            .iter()
            .zip(&mut new.actions)
            .filter(|(a, _)| a.category == 1)
        {
            if b.code != code as u32 || b.target != target {
                return Err(protocol_error("assignment did not round-trip"));
            }
            if let Some(v) = value {
                if b.params.get(1).and_then(|p| p.as_f64()) != Some(v) || a.params.len() != 2 {
                    return Err(protocol_error("assignment operand did not round-trip"));
                }
                b.params[1] = a.params[1].clone();
            }
            b.code = a.code;
            b.target.clone_from(&a.target);
            b.op.clone_from(&a.op);
            matched += 1;
        }
    }
    if matched != changed || before != after {
        return Err(protocol_error(
            "cannot isolate assignment in this event format",
        ));
    }
    lines.clone_from_slice(&edited);
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retarget_assign_keeps_the_unmodelled_trailing_fields() {
        // A real `<A>` record: count, category 1, code 20, ... target, 2 params, 4 trailing values.
        let mut lines: Vec<String> = [
            "<E>",
            "3",
            "1",
            "0",
            "0",
            "<As>",
            "<A>",
            "14",
            "1",
            "20",
            "\"赋值\"",
            "\"\"",
            "\"\"",
            "\"\"",
            "\"S1_2_1.MV\"",
            "2",
            "3",
            "0",
            "0",
            "1",
            "0",
            "2",
            "</A>",
            "</As>",
            "</E>",
        ]
        .iter()
        .map(|line| (*line).to_owned())
        .collect();
        let before = lines.clone();
        let changed =
            retarget_assign(&mut lines, 1, "TAG_RUN.AV", Some(3.25), 18).expect("retarget");
        assert_eq!(changed, 1);
        assert_eq!(lines[14], "\"TAG_RUN.AV\"");
        assert_eq!(lines[17], "0");
        assert_eq!(lines[19], "3.25");
        let events = snet_protocol::picture_runtime::parse_events(&lines);
        let params = &events[0].actions[0].params;
        assert!(!params[0].as_flag());
        assert_eq!(params[1].as_f64(), Some(3.25));
        assert_eq!(lines[9], "18");
        assert_eq!(lines[16], "3");
        // Everything else, including the two trailing values the parser does not model.
        for (index, (was, now)) in before.iter().zip(&lines).enumerate() {
            if !matches!(index, 9 | 14 | 19) {
                assert_eq!(was, now, "line {index} should not change");
            }
        }
        // A different event number leaves the record alone and says so.
        assert!(retarget_assign(&mut lines, 2, "X.AV", None, 18).is_err());
    }

    #[test]
    fn invalid_assignment_preserves_all_actions() {
        use snet_protocol::picture_edit::{build, events_to_lines};
        let valid = build::assign_preset("X.AV", 2.0, true, 4);
        let mut dialog = valid.clone();
        dialog.code = 10;
        let original = events_to_lines(&[build::left_down(vec![valid, dialog])]);
        let mut lines = original.clone();
        assert!(retarget_assign(&mut lines, 1, "Y.AV", Some(3.0), 18).is_err());
        assert_eq!(lines, original);
        assert!(retarget_assign(&mut lines, 1, "X\nY", None, 18).is_err());
        assert_eq!(lines, original);
    }

    #[test]
    fn event_names_and_property_values_map_to_the_stored_forms() {
        assert_eq!(event_id("left_click").unwrap(), 2);
        assert_eq!(event_id("Left-Down").unwrap(), 1);
        assert_eq!(event_id("7").unwrap(), 7);
        assert!(event_id("nope").is_err());
        assert_eq!(prop_value(&serde_json::json!(3)).unwrap().to_line(), "3");
        assert_eq!(
            prop_value(&serde_json::json!(2.5)).unwrap().to_line(),
            "2.5"
        );
        assert_eq!(prop_value(&serde_json::json!(true)).unwrap().to_line(), "1");
        assert_eq!(
            prop_value(&serde_json::json!("切除")).unwrap().to_line(),
            "\"切除\""
        );
    }
}

#[cfg(test)]
mod object_tests;
