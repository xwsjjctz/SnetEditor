//! The pending edits of the points page: a list of queued changes, turned into the library's
//! `PointsSpec` for a preview or a write. The form values become edits here, as plain data, so the
//! rules (what is optional, what is refused) are tested without a window.

use snet_protocol::{
    alarm_config::{AlarmEdit, LevelEdit, LimitEdit},
    project_points::GroupRename,
    project_points::{NewPoint, PointAttributes, PointChange, PointType, PointsSpec, UnitSpec},
    project_range::ConversionEdit,
};

/// One queued change. Nothing is written until the operator previews and writes the copy.
#[derive(Clone, Debug)]
pub enum PendingEdit {
    AddGroup(String),
    RenameGroup { from: String, to: String },
    DeleteGroup(String),
    AddPoint(NewPoint),
    ChangePoint(PointChange),
    DeletePoint { tag: String, packed_index: u16 },
    Attributes(PointAttributes),
}

impl PendingEdit {
    /// One line for the pending list.
    pub fn title(&self) -> String {
        match self {
            Self::AddGroup(name) => format!("新增组 {name}"),
            Self::RenameGroup { from, to } => format!("组 {from} 改名为 {to}"),
            Self::DeleteGroup(name) => format!("删除组 {name}"),
            Self::AddPoint(point) => {
                format!("新增点 {}（{}）", point.tag, type_text(point.value_type))
            }
            Self::ChangePoint(change) => format!("修改点 {}：{}", change.tag, change_text(change)),
            Self::DeletePoint { tag, packed_index } => {
                format!("删除点 {tag}（点号 {packed_index}）")
            }
            Self::Attributes(attributes) => format!(
                "点属性 {}：{}",
                attributes.tag,
                attribute_names(attributes).join("、")
            ),
        }
    }

    /// True for the operations the library has not compared with a vendor save (deletes and point
    /// attributes). They are flagged `未核对` wherever they show.
    pub fn unverified(&self) -> bool {
        matches!(
            self,
            Self::DeleteGroup(_) | Self::DeletePoint { .. } | Self::Attributes(_)
        )
    }
}

fn type_text(value_type: PointType) -> &'static str {
    match value_type {
        PointType::Float => "浮点",
        PointType::Int => "整型",
    }
}

fn change_text(change: &PointChange) -> String {
    let mut parts = Vec::new();
    if let Some(rename) = &change.rename {
        parts.push(format!("改名为 {rename}"));
    }
    if change.comment.is_some() {
        parts.push("注释".to_owned());
    }
    if let Some(group) = &change.group {
        parts.push(format!("移到组 {group}"));
    }
    if change.initial.is_some() {
        parts.push("初值".to_owned());
    }
    parts.join("、")
}

/// The attribute names set in `attributes`, in the order the dialog shows them.
pub fn attribute_names(attributes: &PointAttributes) -> Vec<&'static str> {
    let mut names = Vec::new();
    if attributes.unit.is_some() || attributes.clear_unit {
        names.push("单位");
    }
    if attributes.retain.is_some() {
        names.push("掉电保持");
    }
    if attributes.feature.is_some() {
        names.push("特征标识");
    }
    if attributes.alarm.is_some() {
        names.push("报警");
    }
    if attributes.conversion.is_some() {
        names.push("量程转换");
    }
    names
}

/// The library's spec for a list of edits, in the order the library applies them.
pub fn to_spec(edits: &[PendingEdit]) -> PointsSpec {
    let mut spec = PointsSpec::default();
    for edit in edits {
        match edit {
            PendingEdit::AddGroup(name) => spec.add_groups.push(name.clone()),
            PendingEdit::RenameGroup { from, to } => spec.rename_groups.push(GroupRename {
                from: from.clone(),
                to: to.clone(),
            }),
            PendingEdit::DeleteGroup(name) => spec.delete_groups.push(name.clone()),
            PendingEdit::AddPoint(point) => spec.add_points.push(point.clone()),
            PendingEdit::ChangePoint(change) => spec.set_points.push(change.clone()),
            PendingEdit::DeletePoint { tag, .. } => spec.delete_points.push(tag.clone()),
            PendingEdit::Attributes(attributes) => spec.point_attributes.push(attributes.clone()),
        }
    }
    spec
}

/// A three-way choice in a form: leave as it is, switch on, or switch off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tri {
    #[default]
    Keep,
    On,
    Off,
}

impl Tri {
    pub fn next(self) -> Self {
        match self {
            Self::Keep => Self::On,
            Self::On => Self::Off,
            Self::Off => Self::Keep,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Keep => "不改",
            Self::On => "开",
            Self::Off => "关",
        }
    }
}

/// The values of the "new point" dialog.
#[derive(Clone, Debug, Default)]
pub struct NewPointInput {
    pub tag: String,
    pub int_point: bool,
    pub comment: String,
    pub group: String,
    pub low: String,
    pub high: String,
    pub initial: String,
    pub alarm: bool,
}

/// The values of the "edit point" dialog. An empty text, or `Tri::Keep`, leaves the attribute as
/// it is.
#[derive(Clone, Debug, Default)]
pub struct PointEditInput {
    pub tag: String,
    pub rename: String,
    pub comment: String,
    pub group: String,
    pub initial: String,
    pub unit: String,
    pub retain: Tri,
    pub feature: String,
    pub conversion: Tri,
    pub range_low: String,
    pub range_high: String,
    pub alarm: Tri,
    pub alarm_level: String,
    pub limit_high_high: String,
    pub limit_high: String,
    pub limit_low: String,
    pub limit_low_low: String,
    pub switch: String,
    pub deadband: String,
}

fn optional(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn parse_f32(text: &str, what: &str) -> Result<Option<f32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<f32>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Some)
        .ok_or_else(|| format!("{what} 要是数字，例如 12.5"))
}

fn parse_f64(text: &str, what: &str) -> Result<Option<f64>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Some)
        .ok_or_else(|| format!("{what} 要是数字"))
}

/// One edit of a new point. The group must already exist (the library does not create groups
/// implicitly), and an integer point has no range.
pub fn new_point_edit(
    input: &NewPointInput,
    known_groups: &[String],
) -> Result<PendingEdit, String> {
    let tag = input.tag.trim();
    if tag.is_empty() {
        return Err("请填写位号（字母、数字、下划线，不以数字开头）".to_owned());
    }
    let group = optional(&input.group);
    if let Some(group) = &group {
        if !known_groups.iter().any(|known| known == group) {
            return Err(format!("组 {group} 不存在；先新增这个组，或留空"));
        }
    }
    let low = parse_f32(&input.low, "量程下限")?;
    let high = parse_f32(&input.high, "量程上限")?;
    let range = match (low, high) {
        (Some(low), Some(high)) => Some([low, high]),
        (None, None) => None,
        _ => return Err("量程要同时填上下限和上限".to_owned()),
    };
    if input.int_point && range.is_some() {
        return Err("整型点不设量程".to_owned());
    }
    let initial = parse_f64(&input.initial, "初值")?;
    Ok(PendingEdit::AddPoint(NewPoint {
        tag: tag.to_owned(),
        value_type: if input.int_point {
            PointType::Int
        } else {
            PointType::Float
        },
        comment: optional(&input.comment),
        initial,
        range,
        group,
        alarm: input.alarm,
        alarm_like: None,
    }))
}

/// The edits of the "edit point" dialog: a `ChangePoint` for the name, comment, group and initial
/// value, and an `Attributes` for unit, retain, feature, conversion and alarm. Each one is present
/// only when the dialog changes something in it.
pub fn point_edits(input: &PointEditInput) -> Result<Vec<PendingEdit>, String> {
    let tag = input.tag.trim().to_owned();
    if tag.is_empty() {
        return Err("没有选中点".to_owned());
    }
    let mut edits = Vec::new();

    let change = PointChange {
        tag: tag.clone(),
        rename: optional(&input.rename),
        comment: optional(&input.comment),
        initial: parse_f64(&input.initial, "初值")?,
        group: optional(&input.group),
    };
    if change.rename.is_some()
        || change.comment.is_some()
        || change.initial.is_some()
        || change.group.is_some()
    {
        edits.push(PendingEdit::ChangePoint(change));
    }

    let attributes = PointAttributes {
        tag: tag.clone(),
        unit: unit_of(&input.unit),
        clear_unit: input.unit.trim() == "-",
        retain: match input.retain {
            Tri::Keep => None,
            Tri::On => Some(true),
            Tri::Off => Some(false),
        },
        feature: optional(&input.feature),
        alarm: alarm_of(input)?,
        conversion: conversion_of(input)?,
    };
    let touched = attributes.unit.is_some()
        || attributes.clear_unit
        || attributes.retain.is_some()
        || attributes.feature.is_some()
        || attributes.alarm.is_some()
        || attributes.conversion.is_some();
    if touched {
        edits.push(PendingEdit::Attributes(attributes));
    }

    if edits.is_empty() {
        return Err("没有要改的内容：填一项或切换一个开关".to_owned());
    }
    Ok(edits)
}

/// `""` keeps the unit, `-` removes it, digits are the packed unit id, anything else is a symbol
/// (which needs the unit table in `System`).
fn unit_of(text: &str) -> Option<UnitSpec> {
    let text = text.trim();
    if text.is_empty() || text == "-" {
        return None;
    }
    match text.parse::<u32>() {
        Ok(id) => Some(UnitSpec::Id(id)),
        Err(_) => Some(UnitSpec::Name(text.to_owned())),
    }
}

fn limit_of(text: &str, what: &str) -> Result<Option<LimitEdit>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if matches!(text, "off" | "关" | "无") {
        return Ok(Some(LimitEdit::Enabled(false)));
    }
    parse_f32(text, what).map(|value| value.map(LimitEdit::Value))
}

/// The alarm edit: `Tri::Off` removes the alarm; `Tri::On`, or any alarm field set, enables it.
fn alarm_of(input: &PointEditInput) -> Result<Option<AlarmEdit>, String> {
    let fields = [
        &input.alarm_level,
        &input.limit_high_high,
        &input.limit_high,
        &input.limit_low,
        &input.limit_low_low,
        &input.switch,
        &input.deadband,
    ]
    .iter()
    .any(|text| !text.trim().is_empty());
    match input.alarm {
        Tri::Off => Ok(Some(AlarmEdit {
            enabled: false,
            level: None,
            switch: None,
            high_high: None,
            high: None,
            low: None,
            low_low: None,
            deviation: None,
            deadband: None,
        })),
        Tri::Keep if !fields => Ok(None),
        Tri::Keep | Tri::On => {
            let switch = optional(&input.switch);
            if let Some(switch) = &switch {
                if !matches!(switch.as_str(), "on" | "off" | "change") {
                    return Err(
                        "开关量报警类型填 on（数开）、off（数关）或 change（数变）".to_owned()
                    );
                }
            }
            Ok(Some(AlarmEdit {
                enabled: true,
                level: optional(&input.alarm_level).map(LevelEdit::Name),
                switch,
                high_high: limit_of(&input.limit_high_high, "高高限")?,
                high: limit_of(&input.limit_high, "高限")?,
                low: limit_of(&input.limit_low, "低限")?,
                low_low: limit_of(&input.limit_low_low, "低低限")?,
                deviation: None,
                deadband: parse_f32(&input.deadband, "死区")?,
            }))
        }
    }
}

/// The conversion edit: `Tri::Off` switches it off; `Tri::On` switches it on with the range; a
/// range alone changes the range of a conversion that is already on.
fn conversion_of(input: &PointEditInput) -> Result<Option<ConversionEdit>, String> {
    let low = parse_f32(&input.range_low, "量程下限")?;
    let high = parse_f32(&input.range_high, "量程上限")?;
    match input.conversion {
        Tri::Off => Ok(Some(ConversionEdit {
            enabled: Some(false),
            ..ConversionEdit::default()
        })),
        Tri::On => {
            if low.is_none() || high.is_none() {
                return Err("打开量程转换时要填下限和上限".to_owned());
            }
            Ok(Some(ConversionEdit {
                enabled: Some(true),
                low,
                high,
                ..ConversionEdit::default()
            }))
        }
        Tri::Keep if low.is_some() || high.is_some() => Ok(Some(ConversionEdit {
            enabled: None,
            low,
            high,
            ..ConversionEdit::default()
        })),
        Tri::Keep => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit_input(tag: &str) -> PointEditInput {
        PointEditInput {
            tag: tag.to_owned(),
            ..PointEditInput::default()
        }
    }

    #[test]
    fn a_new_point_needs_a_known_group_and_a_whole_range() {
        let groups = vec!["CALC".to_owned()];
        let mut input = NewPointInput {
            tag: "FV1003".to_owned(),
            low: "0".to_owned(),
            high: "100".to_owned(),
            group: "CALC".to_owned(),
            ..NewPointInput::default()
        };
        let edit = new_point_edit(&input, &groups).expect("valid");
        let PendingEdit::AddPoint(point) = edit else {
            panic!("add point expected");
        };
        assert_eq!(point.range, Some([0.0, 100.0]));
        assert_eq!(point.value_type, PointType::Float);

        input.group = "NOPE".to_owned();
        assert!(new_point_edit(&input, &groups).is_err());
        input.group = String::new();
        input.high = String::new();
        assert!(
            new_point_edit(&input, &groups).is_err(),
            "only the low bound"
        );
        input.high = "100".to_owned();
        input.int_point = true;
        assert!(
            new_point_edit(&input, &groups).is_err(),
            "int point has no range"
        );
    }

    #[test]
    fn an_empty_edit_is_refused_and_a_name_change_is_a_change_point() {
        assert!(point_edits(&edit_input("FV1001")).is_err());
        let input = PointEditInput {
            rename: "FV1002".to_owned(),
            ..edit_input("FV1001")
        };
        let edits = point_edits(&input).expect("rename");
        assert_eq!(edits.len(), 1);
        assert!(
            matches!(&edits[0], PendingEdit::ChangePoint(c) if c.rename.as_deref() == Some("FV1002"))
        );
        assert!(!edits[0].unverified(), "renames are verified operations");
    }

    #[test]
    fn units_are_ids_symbols_or_removed() {
        assert!(matches!(unit_of("2049"), Some(UnitSpec::Id(2049))));
        assert!(matches!(unit_of("℃"), Some(UnitSpec::Name(ref name)) if name == "℃"));
        assert!(unit_of("").is_none());
        let input = PointEditInput {
            unit: "-".to_owned(),
            ..edit_input("FV1001")
        };
        let edits = point_edits(&input).expect("clear unit");
        assert!(
            matches!(&edits[0], PendingEdit::Attributes(a) if a.clear_unit && a.unit.is_none())
        );
        assert!(edits[0].unverified());
    }

    #[test]
    fn alarm_fields_enable_the_alarm_and_limits_switch_on_or_off() {
        let input = PointEditInput {
            alarm_level: "严重".to_owned(),
            limit_high_high: "95".to_owned(),
            limit_low_low: "off".to_owned(),
            ..edit_input("PI1002")
        };
        let edits = point_edits(&input).expect("alarm");
        let PendingEdit::Attributes(attributes) = &edits[0] else {
            panic!("attributes expected");
        };
        let alarm = attributes.alarm.as_ref().expect("alarm edit");
        assert!(alarm.enabled, "a limit implies the alarm is on");
        assert_eq!(alarm.high_high, Some(LimitEdit::Value(95.0)));
        assert_eq!(alarm.low_low, Some(LimitEdit::Enabled(false)));
        assert_eq!(alarm.level, Some(LevelEdit::Name("严重".to_owned())));

        let off = PointEditInput {
            alarm: Tri::Off,
            ..edit_input("PI1002")
        };
        let edits = point_edits(&off).expect("alarm off");
        let PendingEdit::Attributes(attributes) = &edits[0] else {
            panic!("attributes expected");
        };
        assert!(!attributes.alarm.as_ref().expect("alarm edit").enabled);

        let bad_switch = PointEditInput {
            switch: "sometimes".to_owned(),
            ..edit_input("MOT2001")
        };
        assert!(point_edits(&bad_switch).is_err());
    }

    #[test]
    fn conversion_on_needs_the_range_and_off_stands_alone() {
        let on_without_range = PointEditInput {
            conversion: Tri::On,
            ..edit_input("FV1001")
        };
        assert!(point_edits(&on_without_range).is_err());
        let on = PointEditInput {
            conversion: Tri::On,
            range_low: "0".to_owned(),
            range_high: "100".to_owned(),
            ..edit_input("FV1001")
        };
        let edits = point_edits(&on).expect("on");
        let PendingEdit::Attributes(attributes) = &edits[0] else {
            panic!("attributes expected");
        };
        let conversion = attributes.conversion.as_ref().expect("conversion");
        assert_eq!(conversion.enabled, Some(true));
        assert_eq!(conversion.high, Some(100.0));
    }

    #[test]
    fn the_spec_keeps_the_order_and_the_kinds_of_edits() {
        let edits = vec![
            PendingEdit::AddGroup("NEW".to_owned()),
            PendingEdit::AddPoint(NewPoint {
                tag: "FV1003".to_owned(),
                value_type: PointType::Float,
                comment: None,
                initial: None,
                range: None,
                group: Some("NEW".to_owned()),
                alarm: false,
                alarm_like: None,
            }),
            PendingEdit::DeletePoint {
                tag: "OLD1".to_owned(),
                packed_index: 4,
            },
            PendingEdit::RenameGroup {
                from: "A".to_owned(),
                to: "B".to_owned(),
            },
        ];
        let spec = to_spec(&edits);
        assert_eq!(spec.add_groups, ["NEW"]);
        assert_eq!(spec.add_points.len(), 1);
        assert_eq!(spec.delete_points, ["OLD1"]);
        assert_eq!(spec.rename_groups[0].to, "B");
        assert!(spec.set_points.is_empty() && spec.point_attributes.is_empty());
        assert!(edits[2].unverified() && !edits[0].unverified());
        assert!(edits[2].title().contains("OLD1"));
    }
}
