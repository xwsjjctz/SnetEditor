//! Retarget the first text parameter of a single open-picture action.
use super::{object_at_mut, require_path, EditReport, PictureProject, INVALID_NAME_CHARS};
use crate::{
    picture::PictureObject,
    picture_runtime::{parse_events, ActionOp, Param},
    Error, Result,
};

fn change(lines: &mut [String], event: i64, from: &str, target: &str) -> Result<()> {
    let invalid = |s: &str| Error::InvalidArgument(s.into());
    if from.is_empty()
        || from == target
        || target.trim() != target
        || target.is_empty()
        || target
            .chars()
            .any(|c| c.is_control() || INVALID_NAME_CHARS.contains(c))
    {
        return Err(invalid("invalid or unchanged popup target"));
    }
    let mut expected = parse_events(lines);
    let mut count = 0;
    for e in expected.iter_mut().filter(|e| e.kind.id() == event) {
        for a in &mut e.actions {
            if let ActionOp::OpenPicture { name } = &mut a.op {
                if name == from
                    && a.category == 2
                    && matches!(a.params.first(),Some(Param::Text(t)) if t==from)
                {
                    count += 1;
                    *name = target.to_owned();
                    a.params[0] = Param::Text(target.to_owned());
                }
            }
        }
    }
    if count != 1 {
        return Err(invalid("expected exactly one matching open-picture action"));
    }
    // Only accept a one-line substitution which re-parses to the exact expected
    // model. Keep unknown fields, other events and formatting byte for byte.
    let quoted = format!("\"{from}\"");
    for i in 0..lines.len() {
        if lines[i].trim() != quoted {
            continue;
        }
        let original = lines[i].clone();
        lines[i] = original.replacen(&quoted, &format!("\"{target}\""), 1);
        if parse_events(lines) == expected {
            return Ok(());
        }
        lines[i] = original;
    }
    Err(invalid(
        "cannot isolate the popup target in this action format",
    ))
}

fn occurrences(objects: &[PictureObject], id: u32) -> usize {
    objects
        .iter()
        .map(|o| usize::from(o.instance_id() == Some(id)) + occurrences(&o.children, id))
        .sum()
}

impl PictureProject {
    /// Require an existing target picture and an unambiguous instance and action.
    pub fn set_popup_target(
        &mut self,
        picture: &str,
        object: u32,
        event: i64,
        from: &str,
        target: &str,
    ) -> Result<EditReport> {
        for name in [picture, target] {
            if name.is_empty()
                || matches!(name, "." | "..")
                || name
                    .chars()
                    .any(|c| c.is_control() || INVALID_NAME_CHARS.contains(c))
            {
                return Err(Error::InvalidArgument("invalid picture name".into()));
            }
        }
        self.picture(target)?;
        self.edit(picture, |doc, _, _| {
            if occurrences(&doc.picture.roots, object) != 1 {
                return Err(Error::InvalidArgument(
                    "expected one instance with this id".into(),
                ));
            }
            let path = require_path(&doc.picture, object)?;
            let obj = object_at_mut(&mut doc.picture, &path)
                .ok_or_else(|| Error::InvalidArgument("missing instance".into()))?;
            change(&mut obj.events, event, from, target)?;
            Ok(EditReport::default())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_edit::{build, events_to_lines};
    #[test]
    fn changes_only_the_selected_parameter() {
        let mut open = build::open_picture("OLD");
        open.comment = "OLD".into();
        let set = build::assign_preset("OLD", 1.0, false, 0);
        let mut lines = events_to_lines(&[build::left_down(vec![set, open])]);
        let before = lines.clone();
        assert!(change(&mut lines, 2, "OLD", "NEW").is_err());
        assert!(change(&mut lines, 1, "WRONG", "NEW").is_err());
        assert_eq!(lines, before);
        change(&mut lines, 1, "OLD", "NEW").unwrap();
        assert_eq!(lines.iter().zip(&before).filter(|(a, b)| a != b).count(), 1);
        let actions = &parse_events(&lines)[0].actions;
        assert_eq!(actions[0].target, "OLD");
        assert_eq!(actions[1].comment, "OLD");
        assert_eq!(actions[1].params[0], Param::Text("NEW".into()));
    }
    #[test]
    fn ambiguous_open_fails_without_editing() {
        let mut lines = events_to_lines(&[build::left_down(vec![build::open_picture("OLD"); 2])]);
        let original = lines.clone();
        assert!(change(&mut lines, 1, "OLD", "NEW").is_err());
        assert_eq!(lines, original);
    }
}
