//! The data side of the tag browser: the rows, the filter, the sort, the set
//! of rows on screen and the text the cells show. The page and the table call these functions;
//! the tests at the bottom run without a window.

use crate::model::{AlarmItem, IoLink, LiveValue, Tag, ValueKind};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;

/// One tag of the registry, with the keys the filter and the sort read.
#[derive(Debug, Clone)]
pub struct Row {
    pub tag: Tag,
    /// Upper-case name: the key of live values and of alarms.
    pub key: String,
    /// Lower-case name and comment on one line: the text the search matches.
    search: String,
}

impl Row {
    pub fn new(tag: Tag) -> Self {
        let key = tag.name.trim().to_uppercase();
        let search = format!(
            "{}\n{}",
            tag.name.to_lowercase(),
            tag.comment.as_deref().unwrap_or_default().to_lowercase()
        );
        Self { tag, key, search }
    }
}

/// The alarm state of one tag, from `GET /alarms/active`. A tag can have several alarms (for
/// example high and high-high). The one shown is the most severe; an unacknowledged one wins a
/// tie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlarmSummary {
    /// 0 general … 3 emergency.
    pub level: u8,
    /// Server status: `active_unacknowledged`, `active_acknowledged`,
    /// `returned_unacknowledged` or `shelved`.
    pub status: String,
    /// The kind of limit in Chinese, for example `高高限`.
    pub kind_zh: String,
}

impl AlarmSummary {
    /// The upper-case tag key and the summary of one listed alarm.
    pub fn from_item(item: &AlarmItem) -> (String, Self) {
        (
            item.tag.trim().to_uppercase(),
            Self {
                level: item.level,
                status: item.status.clone(),
                kind_zh: item.kind_zh.clone(),
            },
        )
    }

    pub fn status_zh(&self) -> &'static str {
        alarm_status_zh(&self.status)
    }

    fn rank(&self) -> (u8, bool) {
        let unacknowledged = matches!(
            self.status.as_str(),
            "active_unacknowledged" | "returned_unacknowledged"
        );
        (self.level, unacknowledged)
    }
}

/// Chinese name of a server alarm status.
pub fn alarm_status_zh(status: &str) -> &'static str {
    match status {
        "active_unacknowledged" => "未确认",
        "active_acknowledged" => "已确认",
        "returned_unacknowledged" => "已恢复未确认",
        "shelved" => "已屏蔽",
        _ => "其它",
    }
}

/// Keep the most severe alarm of each tag (see [`AlarmSummary`]).
pub fn summarize_alarms(
    items: impl IntoIterator<Item = (String, AlarmSummary)>,
) -> HashMap<String, AlarmSummary> {
    let mut out: HashMap<String, AlarmSummary> = HashMap::new();
    for (key, summary) in items {
        let replace = out
            .get(&key)
            .is_none_or(|current| summary.rank() > current.rank());
        if replace {
            out.insert(key, summary);
        }
    }
    out
}

/// The parts of a live value that the filter and the sort read. `value` is `None` when the
/// server had no number.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveSnap {
    pub value: Option<f64>,
    pub stale: bool,
    /// The raw quality word. Its bits are not decoded here yet.
    pub quality: Option<u16>,
}

impl From<&LiveValue> for LiveSnap {
    fn from(live: &LiveValue) -> Self {
        Self {
            value: Some(live.value).filter(|value| value.is_finite()),
            stale: live.stale,
            quality: live.quality,
        }
    }
}

impl LiveSnap {
    /// Not trustworthy now: stale, or no number. The quality bits are unconfirmed, so this is the
    /// closest honest test for "bad quality".
    pub fn abnormal(&self) -> bool {
        self.stale || self.value.is_none()
    }
}

/// What the list shows. Text and group are applied to the registry; the two toggles are applied
/// to the alarm state and the live state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    /// Words separated by spaces; each must appear in the name or the comment.
    pub text: String,
    /// Exact point group name. `None` = every group.
    pub group: Option<String>,
    /// Only tags with an alarm listed by the server.
    pub only_alarm: bool,
    /// Only tags whose value is stale or missing (see [`LiveSnap::abnormal`]).
    pub only_abnormal: bool,
}

impl Filter {
    /// True when some part of the filter narrows the list.
    pub fn is_active(&self) -> bool {
        !self.text.trim().is_empty()
            || self.group.is_some()
            || self.only_alarm
            || self.only_abnormal
    }

    /// The search words, lower-cased.
    pub fn terms(&self) -> Vec<String> {
        self.text
            .split_whitespace()
            .map(str::to_lowercase)
            .collect()
    }

    fn accepts(
        &self,
        row: &Row,
        terms: &[String],
        live: Option<LiveSnap>,
        alarm: Option<&AlarmSummary>,
    ) -> bool {
        if !terms.iter().all(|term| row.search.contains(term.as_str())) {
            return false;
        }
        if let Some(group) = &self.group {
            if row.tag.group.as_deref() != Some(group.as_str()) {
                return false;
            }
        }
        if self.only_alarm && alarm.is_none() {
            return false;
        }
        if self.only_abnormal && !live.is_none_or(|snap| snap.abnormal()) {
            return false;
        }
        true
    }
}

/// A column the list can be sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Tag,
    Comment,
    Value,
    Unit,
    Group,
    Alarm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
}

/// The sortable part of one row. Missing values sort last in both directions.
#[derive(Debug, Default)]
struct SortCell {
    text: Option<String>,
    number: Option<f64>,
}

fn sort_cell(
    key: SortKey,
    row: &Row,
    live: &dyn Fn(&str) -> Option<LiveSnap>,
    alarm: &dyn Fn(&str) -> Option<AlarmSummary>,
) -> SortCell {
    let text = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_lowercase)
    };
    match key {
        SortKey::Tag => SortCell {
            text: text(Some(&row.tag.name)),
            number: None,
        },
        SortKey::Comment => SortCell {
            text: text(row.tag.comment.as_deref()),
            number: None,
        },
        SortKey::Unit => SortCell {
            text: text(row.tag.unit.as_deref()),
            number: None,
        },
        SortKey::Group => SortCell {
            text: text(row.tag.group.as_deref()),
            number: None,
        },
        SortKey::Value => SortCell {
            text: None,
            number: live(&row.key).and_then(|snap| snap.value),
        },
        SortKey::Alarm => SortCell {
            text: None,
            number: alarm(&row.key).map(|summary| f64::from(summary.level)),
        },
    }
}

fn cmp_opt<T: PartialOrd>(a: Option<&T>, b: Option<&T>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            let order = a.partial_cmp(b).unwrap_or(Ordering::Equal);
            if descending {
                order.reverse()
            } else {
                order
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// The rows on screen, as indices into `rows`: the filter applied, then the sort. Without a sort
/// the registry order is kept. Sorting is stable.
pub fn build_view(
    rows: &[Row],
    filter: &Filter,
    sort: Option<Sort>,
    live: &dyn Fn(&str) -> Option<LiveSnap>,
    alarm: &dyn Fn(&str) -> Option<AlarmSummary>,
) -> Vec<usize> {
    let terms = filter.terms();
    let view: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| filter.accepts(row, &terms, live(&row.key), alarm(&row.key).as_ref()))
        .map(|(ix, _)| ix)
        .collect();
    let Some(sort) = sort else {
        return view;
    };
    let mut keyed: Vec<(usize, SortCell)> = view
        .into_iter()
        .map(|ix| (ix, sort_cell(sort.key, &rows[ix], live, alarm)))
        .collect();
    let numeric = matches!(sort.key, SortKey::Value | SortKey::Alarm);
    keyed.sort_by(|(_, a), (_, b)| {
        if numeric {
            cmp_opt(a.number.as_ref(), b.number.as_ref(), sort.descending)
        } else {
            cmp_opt(a.text.as_ref(), b.text.as_ref(), sort.descending)
        }
    });
    keyed.into_iter().map(|(ix, _)| ix).collect()
}

/// Names of the rows in `range` of the view. The range is clamped to what the view holds, so a
/// range that was right before a filter change is still safe to use.
pub fn visible_names(rows: &[Row], view: &[usize], range: Range<usize>) -> Vec<String> {
    let end = range.end.min(view.len());
    let start = range.start.min(end);
    view[start..end]
        .iter()
        .map(|&ix| rows[ix].tag.name.clone())
        .collect()
}

/// Distinct group names, sorted, with empty names left out.
pub fn group_options(rows: &[Row]) -> Vec<String> {
    let mut groups: Vec<String> = rows
        .iter()
        .filter_map(|row| row.tag.group.as_deref())
        .map(str::trim)
        .filter(|group| !group.is_empty())
        .map(str::to_owned)
        .collect();
    groups.sort();
    groups.dedup();
    groups
}

/// `0xC0` style text of the raw quality word, or a dash when there is none.
pub fn quality_text(quality: Option<u16>) -> String {
    match quality {
        Some(word) => format!("0x{word:04X}"),
        None => "——".to_owned(),
    }
}

/// `0 ~ 100` for the engineering range, or a dash.
pub fn range_text(range: Option<(f64, f64)>) -> String {
    match range {
        Some((low, high)) => format!("{low} ~ {high}"),
        None => "——".to_owned(),
    }
}

/// `槽 3 / 通道 5` for an I/O link, or a dash.
pub fn io_text(io: Option<IoLink>) -> String {
    match io {
        Some(link) => format!("槽 {} / 通道 {}", link.slot, link.channel),
        None => "——".to_owned(),
    }
}

/// Chinese name of the value kind.
pub fn kind_text(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Float => "浮点",
        ValueKind::Int => "整型",
        ValueKind::Other => "其它",
    }
}

/// Decimals to show for a value of this kind: integers have none.
pub fn decimals(kind: ValueKind) -> usize {
    match kind {
        ValueKind::Int => 0,
        ValueKind::Float | ValueKind::Other => 2,
    }
}

/// `—— ` for an empty text cell.
pub fn text_or_dash(text: Option<&str>) -> String {
    match text.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => text.to_owned(),
        None => "——".to_owned(),
    }
}

/// Limit rows of an analog alarm configuration, in a fixed order. Keys the server did not send
/// are left out; a null is a dash.
pub fn analog_limit_rows(analog: &Value) -> Vec<(&'static str, String)> {
    const NAMES: [(&str, &str); 6] = [
        ("high_high", "高高限"),
        ("high", "高限"),
        ("low", "低限"),
        ("low_low", "低低限"),
        ("deviation", "偏差"),
        ("deadband", "死区"),
    ];
    NAMES
        .iter()
        .filter_map(|(key, label)| analog.get(key).map(|value| (*label, json_text(value))))
        .collect()
}

fn json_text(value: &Value) -> String {
    match value {
        Value::Null => "——".to_owned(),
        Value::Number(number) => number
            .as_f64()
            .map_or_else(|| number.to_string(), |value| format!("{value}")),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `08:30:05` in local time, for when a value arrived.
pub fn time_text(at: DateTime<Utc>) -> String {
    at.with_timezone(&chrono::Local)
        .format("%H:%M:%S")
        .to_string()
}

/// `08:30` in local time, for the trend axis.
pub fn clock_text(unix: i64) -> String {
    DateTime::from_timestamp(unix, 0).map_or_else(
        || "——".to_owned(),
        |at| at.with_timezone(&chrono::Local).format("%H:%M").to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tag(name: &str, comment: &str, group: Option<&str>, unit: Option<&str>) -> Tag {
        Tag {
            id: crate::model::TagId {
                station: 0,
                index: 0,
            },
            name: name.to_owned(),
            comment: (!comment.is_empty()).then(|| comment.to_owned()),
            unit: unit.map(str::to_owned),
            kind: ValueKind::Float,
            range: None,
            io: None,
            group: group.map(str::to_owned),
            info_id: 0,
            alarm: None,
        }
    }

    fn rows() -> Vec<Row> {
        vec![
            Row::new(tag("FV1001", "进料流量", Some("工艺"), Some("m3/h"))),
            Row::new(tag("LI2001", "罐液位", Some("罐区"), Some("%"))),
            Row::new(tag("TI1002", "", None, None)),
            Row::new(tag("PI3001", "压力 高", Some("工艺"), Some("kPa"))),
        ]
    }

    fn snap(value: Option<f64>, stale: bool) -> LiveSnap {
        LiveSnap {
            value,
            stale,
            quality: None,
        }
    }

    fn no_live(_: &str) -> Option<LiveSnap> {
        None
    }

    fn no_alarm(_: &str) -> Option<AlarmSummary> {
        None
    }

    fn names(rows: &[Row], view: &[usize]) -> Vec<String> {
        view.iter().map(|&ix| rows[ix].tag.name.clone()).collect()
    }

    #[test]
    fn registry_order_is_kept_without_a_sort() {
        let rows = rows();
        let view = build_view(&rows, &Filter::default(), None, &no_live, &no_alarm);
        assert_eq!(
            names(&rows, &view),
            ["FV1001", "LI2001", "TI1002", "PI3001"]
        );
    }

    #[test]
    fn tag_sort_ignores_case_and_both_directions_work() {
        let rows = rows();
        let asc = Sort {
            key: SortKey::Tag,
            descending: false,
        };
        let view = build_view(&rows, &Filter::default(), Some(asc), &no_live, &no_alarm);
        assert_eq!(
            names(&rows, &view),
            ["FV1001", "LI2001", "PI3001", "TI1002"]
        );
        let desc = Sort {
            key: SortKey::Tag,
            descending: true,
        };
        let view = build_view(&rows, &Filter::default(), Some(desc), &no_live, &no_alarm);
        assert_eq!(
            names(&rows, &view),
            ["TI1002", "PI3001", "LI2001", "FV1001"]
        );
    }

    #[test]
    fn missing_comments_and_values_sort_last_in_both_directions() {
        let rows = rows();
        let live = |key: &str| match key {
            "FV1001" => Some(snap(Some(3.0), false)),
            "PI3001" => Some(snap(Some(9.5), false)),
            "LI2001" => Some(snap(None, false)),
            _ => None,
        };
        let by_value = |descending| Sort {
            key: SortKey::Value,
            descending,
        };
        let asc = build_view(
            &rows,
            &Filter::default(),
            Some(by_value(false)),
            &live,
            &no_alarm,
        );
        assert_eq!(names(&rows, &asc), ["FV1001", "PI3001", "LI2001", "TI1002"]);
        let desc = build_view(
            &rows,
            &Filter::default(),
            Some(by_value(true)),
            &live,
            &no_alarm,
        );
        assert_eq!(
            names(&rows, &desc),
            ["PI3001", "FV1001", "LI2001", "TI1002"]
        );

        let by_comment = Sort {
            key: SortKey::Comment,
            descending: false,
        };
        let view = build_view(
            &rows,
            &Filter::default(),
            Some(by_comment),
            &no_live,
            &no_alarm,
        );
        assert_eq!(names(&rows, &view).last().unwrap(), "TI1002");
    }

    #[test]
    fn alarm_sort_puts_the_most_severe_first_and_unalarmed_last() {
        let rows = rows();
        let alarm = |key: &str| match key {
            "LI2001" => Some(AlarmSummary {
                level: 1,
                status: "active_unacknowledged".into(),
                kind_zh: "高限".into(),
            }),
            "PI3001" => Some(AlarmSummary {
                level: 3,
                status: "active_acknowledged".into(),
                kind_zh: "高高限".into(),
            }),
            _ => None,
        };
        let sort = Sort {
            key: SortKey::Alarm,
            descending: true,
        };
        let view = build_view(&rows, &Filter::default(), Some(sort), &no_live, &alarm);
        assert_eq!(
            names(&rows, &view),
            ["PI3001", "LI2001", "FV1001", "TI1002"]
        );
    }

    #[test]
    fn text_search_matches_name_or_comment_with_every_word() {
        let rows = rows();
        let by = |text: &str| Filter {
            text: text.to_owned(),
            ..Filter::default()
        };
        let view = build_view(&rows, &by("fv1"), None, &no_live, &no_alarm);
        assert_eq!(names(&rows, &view), ["FV1001"]);
        let view = build_view(&rows, &by("流量"), None, &no_live, &no_alarm);
        assert_eq!(names(&rows, &view), ["FV1001"]);
        let view = build_view(&rows, &by("压力  高"), None, &no_live, &no_alarm);
        assert_eq!(names(&rows, &view), ["PI3001"]);
        let view = build_view(&rows, &by("压力 低"), None, &no_live, &no_alarm);
        assert!(view.is_empty());
        let view = build_view(&rows, &by("   "), None, &no_live, &no_alarm);
        assert_eq!(view.len(), 4, "a blank search is no filter");
    }

    #[test]
    fn group_filter_is_exact() {
        let rows = rows();
        let filter = Filter {
            group: Some("工艺".into()),
            ..Filter::default()
        };
        let view = build_view(&rows, &filter, None, &no_live, &no_alarm);
        assert_eq!(names(&rows, &view), ["FV1001", "PI3001"]);
        let filter = Filter {
            group: Some("工".into()),
            ..Filter::default()
        };
        assert!(build_view(&rows, &filter, None, &no_live, &no_alarm).is_empty());
    }

    #[test]
    fn only_alarm_and_only_abnormal_narrow_the_list() {
        let rows = rows();
        let live = |key: &str| match key {
            "FV1001" => Some(snap(Some(1.0), false)),
            "LI2001" => Some(snap(Some(2.0), true)),
            _ => None,
        };
        let alarm = |key: &str| {
            (key == "LI2001").then(|| AlarmSummary {
                level: 0,
                status: "shelved".into(),
                kind_zh: "低限".into(),
            })
        };
        let only_alarm = Filter {
            only_alarm: true,
            ..Filter::default()
        };
        let view = build_view(&rows, &only_alarm, None, &live, &alarm);
        assert_eq!(names(&rows, &view), ["LI2001"]);

        // Stale and missing values are abnormal; a fresh number is not.
        let only_abnormal = Filter {
            only_abnormal: true,
            ..Filter::default()
        };
        let view = build_view(&rows, &only_abnormal, None, &live, &alarm);
        assert_eq!(names(&rows, &view), ["LI2001", "TI1002", "PI3001"]);

        let both = Filter {
            only_alarm: true,
            only_abnormal: true,
            ..Filter::default()
        };
        let view = build_view(&rows, &both, None, &live, &alarm);
        assert_eq!(names(&rows, &view), ["LI2001"]);
    }

    #[test]
    fn a_nan_value_counts_as_no_value() {
        let live = LiveSnap::from(&LiveValue {
            value: f64::NAN,
            quality: Some(0x00c0),
            alarm_word: None,
            updated_at: Utc::now(),
            stale: false,
            source: "rx".into(),
        });
        assert_eq!(live.value, None);
        assert!(live.abnormal());
        assert_eq!(live.quality, Some(0x00c0));
    }

    #[test]
    fn visible_names_clamp_the_range_to_the_view() {
        let rows = rows();
        let view = vec![3, 1];
        assert_eq!(visible_names(&rows, &view, 0..10), ["PI3001", "LI2001"]);
        assert_eq!(visible_names(&rows, &view, 1..2), ["LI2001"]);
        assert!(visible_names(&rows, &view, 5..9).is_empty());
        assert!(visible_names(&rows, &[], 0..30).is_empty());
    }

    #[test]
    fn most_severe_alarm_per_tag_wins_and_ties_prefer_unacknowledged() {
        let summary = |level, status: &str| AlarmSummary {
            level,
            status: status.to_owned(),
            kind_zh: String::new(),
        };
        let map = summarize_alarms(vec![
            ("FV1001".to_owned(), summary(1, "active_acknowledged")),
            ("FV1001".to_owned(), summary(2, "active_acknowledged")),
            ("LI2001".to_owned(), summary(1, "active_acknowledged")),
            ("LI2001".to_owned(), summary(1, "active_unacknowledged")),
        ]);
        assert_eq!(map["FV1001"].level, 2);
        assert_eq!(map["LI2001"].status, "active_unacknowledged");
        assert_eq!(alarm_status_zh("shelved"), "已屏蔽");
        assert_eq!(alarm_status_zh("weird"), "其它");
    }

    #[test]
    fn group_options_are_distinct_sorted_and_non_empty() {
        let rows = rows();
        // Two groups; the unnamed tag adds nothing. Plain string order: 工 sorts before 罐.
        assert_eq!(group_options(&rows), ["工艺", "罐区"]);
        let mut repeated = rows.clone();
        repeated.push(Row::new(tag("FV1002", "", Some("工艺"), None)));
        assert_eq!(group_options(&repeated), ["工艺", "罐区"]);
    }

    #[test]
    fn text_helpers_show_dashes_for_missing_values() {
        assert_eq!(quality_text(Some(0xc0)), "0x00C0");
        assert_eq!(quality_text(None), "——");
        assert_eq!(range_text(Some((0.0, 100.5))), "0 ~ 100.5");
        assert_eq!(range_text(None), "——");
        assert_eq!(
            io_text(Some(IoLink {
                slot: 3,
                channel: 5
            })),
            "槽 3 / 通道 5"
        );
        assert_eq!(io_text(None), "——");
        assert_eq!(decimals(ValueKind::Int), 0);
        assert_eq!(decimals(ValueKind::Float), 2);
        assert_eq!(text_or_dash(Some("  ")), "——");
        assert_eq!(text_or_dash(Some("罐")), "罐");
    }

    #[test]
    fn analog_limits_follow_a_fixed_order_and_skip_absent_keys() {
        let rows = analog_limit_rows(&json!({
            "low": 5.0,
            "high": 80,
            "deadband": null,
            "unknown": 1
        }));
        assert_eq!(
            rows,
            vec![
                ("高限", "80".to_owned()),
                ("低限", "5".to_owned()),
                ("死区", "——".to_owned()),
            ]
        );
        assert!(analog_limit_rows(&json!({})).is_empty());
    }
}
