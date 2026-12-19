//! Typed events / actions / dynamic links back to the raw lines of a `.pic`.
//!
//! This is the inverse of [`crate::picture_runtime`] for supported records.
//! The first field counts the values that follow. Strings are quoted verbatim
//! and floating-point values use `%g`.
//!
//! `parse → write` is byte-identical for every event, action and link of the two local
//! projects (checked by the ignored round-trip test); a record built from scratch is **not yet
//! verified** against a vendor save.

use crate::picture::{PictureObject, PictureProp};
use crate::picture_edit::serialize::{count_line, fmt_g};
use crate::picture_runtime::{
    parse_events, Action, ActionOp, AssignMethod, Event, EventKind, Link, LinkRule, Param,
    ScriptType, TableEntry, TableMode,
};

fn quote(text: &str) -> String {
    format!("\"{text}\"")
}

fn param_lines(param: &Param, out: &mut Vec<String>) {
    match param {
        Param::Float(v) => {
            out.push("0".into());
            out.push(fmt_g(*v));
        }
        Param::Int(v) => {
            out.push("3".into());
            out.push(v.to_string());
        }
        Param::Bool(v) => {
            out.push("5".into());
            out.push(v.to_string());
        }
        Param::Text(s) => {
            out.push("4".into());
            out.push(quote(s));
        }
        Param::Double(v) => {
            out.push("9".into());
            out.push(fmt_g(*v));
        }
        Param::U64(v) => {
            out.push("50".into());
            out.push(v.to_string());
        }
        Param::Unknown { value_type, raw } => {
            out.push(value_type.to_string());
            out.push(raw.clone());
        }
    }
}

/// `<A>` … `</A>` lines of one action.
pub fn action_lines(action: &Action) -> Vec<String> {
    let mut values: Vec<String> = vec![
        action.category.to_string(),
        action.code.to_string(),
        quote(&action.name),
        quote(&action.comment),
        quote(&action.script),
        quote(action.condition.as_deref().unwrap_or("")),
        quote(&action.target),
        action.params.len().to_string(),
    ];
    for param in &action.params {
        param_lines(param, &mut values);
    }
    values.push(action.delay_units.to_string());
    values.push(action.condition_type.to_string());
    let mut out = vec!["<A>".to_owned(), count_line(logical_len(&values))];
    out.extend(values);
    out.push("</A>".into());
    out
}

/// A value list entry that may hold several physical lines still counts once.
fn logical_len(values: &[String]) -> usize {
    values.len()
}

/// The `<E>` records of an object's `<Es>` block.
pub fn events_to_lines(events: &[Event]) -> Vec<String> {
    let mut out = Vec::new();
    for event in events {
        out.push("<E>".to_owned());
        out.push(count_line(3));
        out.push(event.kind.id().to_string());
        out.push(event.para.to_string());
        out.push(event.mode.to_string());
        out.push("<As>".into());
        for action in &event.actions {
            out.extend(action_lines(action));
        }
        out.push("</As>".into());
        out.push("</E>".into());
    }
    out
}

fn script_type_id(kind: ScriptType) -> i64 {
    match kind {
        ScriptType::SinglePoint => 0,
        ScriptType::Script => 1,
        ScriptType::SimpleExpression => 2,
        ScriptType::Unknown(id) => id,
    }
}

fn rule_id(rule: &LinkRule) -> i64 {
    match rule {
        LinkRule::Direct => 0,
        LinkRule::Linear { .. } => 1,
        LinkRule::Table { .. } => 2,
        LinkRule::Format { .. } => 3,
        LinkRule::DateTime { .. } => 5,
        LinkRule::Other(id) => *id,
    }
}

fn table_lines(value_type: i64, entries: &[TableEntry], out: &mut Vec<String>) {
    for entry in entries {
        out.push(fmt_g(entry.min));
        out.push(fmt_g(entry.max));
        match (&entry.value, value_type) {
            (Param::Float(v) | Param::Double(v), _) => out.push(fmt_g(*v)),
            (Param::Int(v) | Param::Bool(v), _) => out.push(v.to_string()),
            (Param::Text(s), _) => out.push(quote(s)),
            (Param::U64(v), _) => out.push(v.to_string()),
            (Param::Unknown { raw, .. }, _) => out.push(raw.clone()),
        }
    }
}

/// The lines between `<L>` and `</L>` of one link.
pub fn link_lines(link: &Link) -> Vec<String> {
    let mut head = vec![
        quote(&link.expression),
        rule_id(&link.rule).to_string(),
        link.source_type.to_string(),
        quote(""),
        script_type_id(link.script_type).to_string(),
    ];
    let mut out = vec![count_line(head.len())];
    out.append(&mut head);
    match &link.rule {
        LinkRule::Linear {
            src_min,
            src_max,
            dst_min,
            dst_max,
        } => {
            out.push("<r_l>".into());
            out.push(count_line(4));
            out.extend([src_min, src_max, dst_min, dst_max].map(|v| fmt_g(*v)));
            out.push("</r_l>".into());
        }
        LinkRule::Table {
            mode,
            value_type,
            entries,
        } => {
            out.push("<r_st>".into());
            let mut body = vec![
                match mode {
                    TableMode::Range => "0".to_owned(),
                    TableMode::Equal => "1".to_owned(),
                },
                value_type.to_string(),
                entries.len().to_string(),
            ];
            table_lines(*value_type, entries, &mut body);
            out.push(count_line(body.len()));
            out.extend(body);
            out.push("</r_st>".into());
        }
        LinkRule::Format {
            format_type,
            int_digits,
            decimal_digits,
            align,
            template,
        } => {
            out.push("<r_f>".into());
            out.push(count_line(5));
            out.extend([
                format_type.to_string(),
                int_digits.to_string(),
                decimal_digits.to_string(),
                align.to_string(),
                quote(template),
            ]);
            out.push("</r_f>".into());
        }
        LinkRule::DateTime {
            format,
            day_offset,
            hour_offset,
            min_offset,
            sec_offset,
        } => {
            out.push("<r_dt>".into());
            out.push(count_line(5));
            out.extend([
                format.to_string(),
                day_offset.to_string(),
                hour_offset.to_string(),
                min_offset.to_string(),
                sec_offset.to_string(),
            ]);
            out.push("</r_dt>".into());
        }
        LinkRule::Direct | LinkRule::Other(_) => {}
    }
    out
}

/// A plain "directly linked" dynamic link to a point attribute or expression.
pub fn direct_link(expression: &str, script_type: ScriptType) -> Link {
    Link {
        expression: expression.to_owned(),
        rule: LinkRule::Direct,
        source_type: 0,
        script_type,
    }
}

impl PictureObject {
    /// Replace this object's events (`<Es>` block) with `events`.
    pub fn set_typed_events(&mut self, events: &[Event]) {
        self.events = events_to_lines(events);
    }
}

impl PictureProp {
    /// Replace this property's dynamic link (a property carries at most one).
    pub fn set_typed_link(&mut self, link: &Link) {
        self.links = vec![link_lines(link)];
    }
    /// Remove the dynamic link.
    pub fn clear_link(&mut self) {
        self.links.clear();
    }
}

/// Convenience builders for the actions the editor's dialogs produce.
pub mod build {
    use super::*;

    fn base(category: i64, code: u32, name: &str) -> Action {
        Action {
            category,
            code,
            name: name.to_owned(),
            comment: String::new(),
            script: String::new(),
            condition: None,
            condition_type: 2,
            target: String::new(),
            op: ActionOp::Other {
                code,
                params: Vec::new(),
            },
            params: Vec::new(),
            delay_units: 0,
        }
    }

    /// 赋值 with the "预设值" method (code 18): write `value` to `target` (`TAG.AV`).
    /// `confirm` = "二次确认"; `delay_units` = 50 ms units before this action runs.
    pub fn assign_preset(target: &str, value: f64, confirm: bool, delay_units: i64) -> Action {
        let mut action = base(1, 18, "赋值");
        action.target = target.to_owned();
        action.params = vec![Param::Int(i64::from(confirm)), Param::Float(value)];
        action.delay_units = delay_units;
        action.op = ActionOp::Assign {
            target: target.to_owned(),
            method: AssignMethod::Preset(Param::Float(value)),
            confirm,
        };
        action
    }

    /// 打开画面 (code 1) with the picture name as the only parameter.
    pub fn open_picture(name: &str) -> Action {
        let mut action = base(2, 1, "打开画面");
        action.params = vec![Param::Text(name.to_owned())];
        action.op = ActionOp::OpenPicture {
            name: name.to_owned(),
        };
        action
    }

    /// A left-button-down event with the given actions.
    pub fn left_down(actions: Vec<Action>) -> Event {
        Event {
            kind: EventKind::LeftDown,
            para: 0,
            mode: 0,
            actions,
        }
    }
}

/// Re-parse helper for tests and callers: lines → typed events.
pub fn typed_events_of(lines: &[String]) -> Vec<Event> {
    parse_events(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PULSE: &str = "<E>\n3  \n1\n0\n0\n<As>\n<A>\n14 \n1\n18\n\"赋值\"\n\"\"\n\"\"\n\"\"\n\"X.AV\"\n2\n3\n0\n0\n1\n0\n2\n</A>\n</As>\n</E>";

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn events_round_trip_through_typed_form() {
        let raw = lines(PULSE);
        let events = parse_events(&raw);
        assert_eq!(events.len(), 1);
        assert_eq!(events_to_lines(&events), raw);
    }

    #[test]
    fn built_action_matches_vendor_shape() {
        let action = build::assign_preset("X.AV", 1.0, false, 0);
        let events = vec![build::left_down(vec![action])];
        let raw = events_to_lines(&events);
        assert_eq!(raw, lines(PULSE));
        let reread = parse_events(&raw);
        assert_eq!(reread[0].actions[0].delay_ms(), 0);
    }

    #[test]
    fn links_round_trip() {
        let linear = lines("5  \n\"TAG1102.AV\"\n1\n0\n\"\"\n0\n<r_l>\n4  \n0\n50\n0\n100\n</r_l>");
        let link = Link::parse(&linear);
        assert_eq!(link_lines(&link), linear);

        let table = lines(
            "5  \n\".Run\"\n2\n0\n\"\"\n1\n<r_st>\n9  \n1\n3\n2\n0\n0\n255\n1\n1\n65280\n</r_st>",
        );
        let link = Link::parse(&table);
        assert_eq!(link_lines(&link), table);

        let text = lines("5  \n\"A.AV\"\n3\n0\n\"\"\n0\n<r_f>\n5  \n0\n0\n0\n0\n\"%f\"\n</r_f>");
        assert_eq!(link_lines(&Link::parse(&text)), text);
    }
}
