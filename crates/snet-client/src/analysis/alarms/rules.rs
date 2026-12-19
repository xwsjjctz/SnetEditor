//! Rules of the alarms page: labels, the gates that disable an action and
//! say why, the history time ranges, input checks, error text and the CSV export. Everything here
//! is a plain function, so it is unit-tested directly.

use crate::model::{AlarmEvent, AlarmItem};
use crate::ClientError;
use chrono::{DateTime, Duration, Local, Utc};
use serde_json::Value;
use std::collections::HashSet;

/// The three tabs of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlarmTab {
    /// 当前: active alarms and the local actions.
    Active,
    /// 历史: the alarm event log.
    History,
    /// 状态: how the alarms are computed, and the shelved, suppressed and out-of-service tags.
    Status,
}

impl AlarmTab {
    pub const ALL: [AlarmTab; 3] = [AlarmTab::Active, AlarmTab::History, AlarmTab::Status];

    pub fn label(self) -> &'static str {
        match self {
            AlarmTab::Active => "当前",
            AlarmTab::History => "历史",
            AlarmTab::Status => "状态",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default()
    }

    pub fn from_index(index: usize) -> AlarmTab {
        Self::ALL.get(index).copied().unwrap_or(AlarmTab::Active)
    }
}

/// True for the two states that still need an acknowledgement.
pub fn is_unacknowledged(status: &str) -> bool {
    matches!(status, "active_unacknowledged" | "returned_unacknowledged")
}

/// Chinese name of an active alarm's status (`AlarmItem::status`).
pub fn status_label(status: &str) -> &'static str {
    match status {
        "active_unacknowledged" => "报警·未确认",
        "active_acknowledged" => "报警·已确认",
        "returned_unacknowledged" => "已恢复·未确认",
        "shelved" => "已搁置",
        _ => "未知状态",
    }
}

/// `HH 高高`, `L 低` and so on, from the kind code; the server's own name when the code is new.
pub fn kind_label(kind: &str, kind_zh: Option<&str>) -> String {
    let short = match kind {
        "high_high" => "HH 高高",
        "high" => "H 高",
        "low" => "L 低",
        "low_low" => "LL 低低",
        "deviation" => "变差",
        "switch_on" => "数开",
        "switch_off" => "数关",
        "switch_change" => "数变",
        _ => return kind_zh.unwrap_or(kind).to_owned(),
    };
    short.to_owned()
}

/// Chinese name of an engine action in the event log.
pub fn action_label(action: &str) -> String {
    let text = match action {
        "raise" => "报警产生",
        "present" => "启动时已报警",
        "return" => "恢复",
        "ack" => "确认",
        "shelve" => "搁置",
        "unshelve" => "撤销搁置",
        "suppress" => "切除",
        "unsuppress" => "撤销切除",
        "out_of_service" => "停用",
        "in_service" => "恢复投入",
        "removed" => "配置移除",
        other => return other.to_owned(),
    };
    text.to_owned()
}

/// Who evaluated the alarm: this machine or the controller.
pub fn source_label(source: Option<&str>) -> &'static str {
    match source {
        Some("local") => "本机",
        Some("controller") => "控制器",
        _ => "—",
    }
}

/// Name of a tag-level state (`TagStateItem::state`).
pub fn state_label(state: &str) -> &'static str {
    match state {
        "shelved" => "搁置",
        "suppressed" => "切除",
        "out_of_service" => "停用",
        _ => "未知",
    }
}

/// Name of how a station computes its alarms (`mode` of `AlarmStatus::stations`).
pub fn mode_label(mode: &str) -> &'static str {
    match mode {
        "controller" => "控制器计算",
        "local" => "本机计算",
        _ => "未知",
    }
}

/// A number with up to three decimals and no trailing zeros: `12.5`, `3`, `0.125`.
pub fn trim_number(value: f64) -> String {
    let text = format!("{value:.3}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// A value for a table cell: a dash when missing, with the unit after it.
pub fn fmt_value(value: Option<f64>, unit: Option<&str>) -> String {
    match value {
        Some(number) if number.is_finite() => match unit.filter(|unit| !unit.is_empty()) {
            Some(unit) => format!("{} {unit}", trim_number(number)),
            None => trim_number(number),
        },
        _ => "——".to_owned(),
    }
}

/// A value for a CSV cell: empty when missing.
pub fn csv_number(value: Option<f64>) -> String {
    match value {
        Some(number) if number.is_finite() => trim_number(number),
        _ => String::new(),
    }
}

/// A timestamp in the operator's local time zone.
pub fn fmt_time(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Note of a history row: the reason the engine recorded, or `到期` for a shelve that ended.
pub fn event_note(detail: &Value) -> String {
    match detail.get("reason").and_then(Value::as_str) {
        Some("expired") => "到期自动恢复".to_owned(),
        Some(reason) => reason.to_owned(),
        None => String::new(),
    }
}

/// Time ranges offered for the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRange {
    Hour1,
    Hour8,
    Day1,
    Day7,
    Day30,
}

impl HistoryRange {
    pub const ALL: [HistoryRange; 5] = [
        HistoryRange::Hour1,
        HistoryRange::Hour8,
        HistoryRange::Day1,
        HistoryRange::Day7,
        HistoryRange::Day30,
    ];

    pub fn label(self) -> &'static str {
        match self {
            HistoryRange::Hour1 => "1 小时",
            HistoryRange::Hour8 => "8 小时",
            HistoryRange::Day1 => "24 小时",
            HistoryRange::Day7 => "7 天",
            HistoryRange::Day30 => "30 天",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|range| *range == self)
            .unwrap_or_default()
    }

    pub fn from_index(index: usize) -> HistoryRange {
        Self::ALL.get(index).copied().unwrap_or(HistoryRange::Day1)
    }

    /// Where the range starts, counted back from `now`.
    pub fn start(self, now: DateTime<Utc>) -> DateTime<Utc> {
        let span = match self {
            HistoryRange::Hour1 => Duration::hours(1),
            HistoryRange::Hour8 => Duration::hours(8),
            HistoryRange::Day1 => Duration::hours(24),
            HistoryRange::Day7 => Duration::days(7),
            HistoryRange::Day30 => Duration::days(30),
        };
        now - span
    }
}

/// The action filters of the history: label and the engine's action name (`None` = all).
pub const HISTORY_ACTIONS: [(&str, Option<&str>); 7] = [
    ("全部", None),
    ("报警", Some("raise")),
    ("恢复", Some("return")),
    ("确认", Some("ack")),
    ("搁置", Some("shelve")),
    ("切除", Some("suppress")),
    ("停用", Some("out_of_service")),
];

/// Rows the history asks the server for on screen.
pub const HISTORY_LIMIT: i64 = 500;
/// Rows an export asks the server for (the server's maximum).
pub const EXPORT_LIMIT: i64 = 10_000;

/// A tag-level action that the page can run on the selected tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagAction {
    Shelve,
    Unshelve,
    Suppress,
    Unsuppress,
    OutOfService,
    InService,
}

impl TagAction {
    /// Title of the dialog and the button.
    pub fn title(self) -> &'static str {
        match self {
            TagAction::Shelve => "搁置报警",
            TagAction::Unshelve => "撤销搁置",
            TagAction::Suppress => "切除报警",
            TagAction::Unsuppress => "撤销切除",
            TagAction::OutOfService => "停用报警",
            TagAction::InService => "恢复投入",
        }
    }

    /// One line on what the action does, shown in its dialog.
    pub fn hint(self) -> &'static str {
        match self {
            TagAction::Shelve => "搁置期间这些位号的报警不再显示，到时间自动恢复。",
            TagAction::Unshelve => "立即取消搁置，报警重新显示。",
            TagAction::Suppress => "切除后这些位号不再产生报警。",
            TagAction::Unsuppress => "撤销切除，位号重新参与报警判断。",
            TagAction::OutOfService => "停用后这些位号退出报警计算。",
            TagAction::InService => "恢复投入，位号重新参与报警计算。",
        }
    }

    /// Capability the session needs.
    pub fn capability(self) -> &'static str {
        match self {
            TagAction::Shelve | TagAction::Unshelve => "alarm.shelve",
            _ => "alarm.suppress",
        }
    }

    /// The tag state this action sets or clears (`TagStateItem::state`).
    pub fn state(self) -> &'static str {
        match self {
            TagAction::Shelve | TagAction::Unshelve => "shelved",
            TagAction::Suppress | TagAction::Unsuppress => "suppressed",
            TagAction::OutOfService | TagAction::InService => "out_of_service",
        }
    }

    /// Word for the toast after a successful action.
    pub fn done_word(self) -> &'static str {
        match self {
            TagAction::Shelve => "已搁置",
            TagAction::Unshelve => "已撤销搁置",
            TagAction::Suppress => "已切除",
            TagAction::Unsuppress => "已撤销切除",
            TagAction::OutOfService => "已停用",
            TagAction::InService => "已恢复投入",
        }
    }

    /// Only shelving takes a duration.
    pub fn needs_minutes(self) -> bool {
        self == TagAction::Shelve
    }
}

/// Chinese name of a capability, for the reason an action is disabled.
pub fn capability_label(capability: &str) -> &'static str {
    match capability {
        "alarm.ack" => "报警确认",
        "alarm.shelve" => "报警搁置",
        _ => "报警切除与停用",
    }
}

/// Why an action cannot run now. The page shows the reason as the button's tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    SignedOut,
    Forbidden(&'static str),
    Busy,
    NothingSelected,
    NothingToAcknowledge,
    /// The selection holds no tag of the state this action needs.
    NoTagInState(&'static str),
}

impl Gate {
    pub fn reason(&self) -> String {
        match self {
            Gate::SignedOut => "未登录：请先在「连接与登录」页登录，报警操作需要会话".to_owned(),
            Gate::Forbidden(capability) => {
                format!(
                    "当前用户没有「{}」权限，需要操作员或更高角色",
                    capability_label(capability)
                )
            }
            Gate::Busy => "正在执行上一个操作，请稍候".to_owned(),
            Gate::NothingSelected => "先在列表中勾选报警".to_owned(),
            Gate::NothingToAcknowledge => "没有未确认的报警".to_owned(),
            Gate::NoTagInState(state) => format!("先勾选{state}的位号"),
        }
    }
}

/// The gate every action shares: a session, the capability, and no action running.
pub fn session_gate(
    signed_in: bool,
    has_capability: bool,
    capability: &'static str,
    busy: bool,
) -> Option<Gate> {
    if !signed_in {
        Some(Gate::SignedOut)
    } else if !has_capability {
        Some(Gate::Forbidden(capability))
    } else if busy {
        Some(Gate::Busy)
    } else {
        None
    }
}

/// The first gate that applies, if any.
pub fn first_gate(gates: impl IntoIterator<Item = Option<Gate>>) -> Option<Gate> {
    gates.into_iter().flatten().next()
}

/// The set of ids that still need an acknowledgement.
pub fn unacknowledged_ids(alarms: &[AlarmItem]) -> HashSet<u64> {
    alarms
        .iter()
        .filter(|alarm| is_unacknowledged(&alarm.status))
        .map(|alarm| alarm.id)
        .collect()
}

/// How many unacknowledged alarms appeared since the last look. The first look counts nothing,
/// so opening the page with alarms already active does not ring.
pub fn new_unacknowledged(previous: Option<&HashSet<u64>>, now: &HashSet<u64>) -> usize {
    match previous {
        None => 0,
        Some(previous) => now.difference(previous).count(),
    }
}

/// Minutes typed for a shelve: a whole number from 1 to 1440.
pub fn parse_minutes(text: &str) -> Result<u32, String> {
    match text.trim().parse::<u32>() {
        Ok(minutes) if (1..=1440).contains(&minutes) => Ok(minutes),
        _ => Err("搁置时长须为 1 到 1440 之间的整数（分钟）".to_owned()),
    }
}

/// The reason typed for an action: required, at most 200 characters.
pub fn validate_reason(text: &str) -> Result<String, String> {
    let reason = text.trim();
    if reason.is_empty() {
        Err("原因不能为空，它会写入审计记录".to_owned())
    } else if reason.chars().count() > 200 {
        Err("原因不超过 200 个字".to_owned())
    } else {
        Ok(reason.to_owned())
    }
}

/// Chinese text for an acknowledgement the server skipped.
pub fn skip_reason_label(reason: &str) -> &'static str {
    match reason {
        "not found" => "已不在列表中",
        "shelved" => "已搁置",
        "already acknowledged" => "已确认",
        "duplicate id" => "重复的编号",
        _ => "未确认",
    }
}

/// A failed request, in words for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
    /// The session is missing or expired.
    pub unauthorized: bool,
}

/// The operator's text for a client error.
pub fn describe_error(error: &ClientError) -> String {
    match error {
        ClientError::InvalidServer(_) => "服务器地址无效".to_owned(),
        ClientError::Transport(_) => "无法连接服务器，请检查地址与网络".to_owned(),
        ClientError::Api { status: 401, .. } => "会话已失效，请重新登录".to_owned(),
        ClientError::Api { status: 403, .. } => "没有执行该操作的权限".to_owned(),
        ClientError::Api {
            status, message, ..
        } => format!("服务端拒绝（{status}）：{message}"),
        ClientError::Decode { .. } => "服务端返回的数据格式不符，请检查服务版本".to_owned(),
        ClientError::WebSocket(_) | ClientError::Closed => "实时通道异常".to_owned(),
    }
}

/// One CSV cell: quoted when it holds a separator, a quote or a line break.
pub fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// A text CSV cell that a spreadsheet must not read as a formula: a leading `=`, `+`, `-`, `@`
/// or tab gets a quote mark in front.
pub fn csv_text(text: &str) -> String {
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        csv_field(&format!("'{text}"))
    } else {
        csv_field(text)
    }
}

/// The history as CSV, with a header row. The caller adds the byte order mark for Excel.
pub fn history_csv(events: &[AlarmEvent]) -> String {
    let mut out = String::from("时间,动作,等级,位号,类型,数值,限值,操作人,来源,说明\r\n");
    for event in events {
        let kind = event
            .kind
            .as_deref()
            .map(|kind| kind_label(kind, event.kind_zh.as_deref()))
            .unwrap_or_default();
        let cells = [
            fmt_time(event.at),
            action_label(&event.action),
            event.level_zh.clone().unwrap_or_default(),
            event.tag.clone(),
            kind,
            csv_number(event.value),
            csv_number(event.limit),
            event.user.clone().unwrap_or_default(),
            source_label(event.source.as_deref()).to_owned(),
            event_note(&event.detail),
        ];
        let line: Vec<String> = cells.iter().map(|cell| csv_text(cell)).collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn trailing_zeros_go_and_missing_values_are_dashes() {
        assert_eq!(trim_number(12.5), "12.5");
        assert_eq!(trim_number(3.0), "3");
        assert_eq!(trim_number(0.125), "0.125");
        assert_eq!(trim_number(-0.0001), "0");
        assert_eq!(fmt_value(Some(80.0), Some("%")), "80 %");
        assert_eq!(fmt_value(Some(80.0), None), "80");
        assert_eq!(fmt_value(None, Some("%")), "——");
        assert_eq!(fmt_value(Some(f64::NAN), None), "——");
        assert_eq!(csv_number(None), "");
    }

    #[test]
    fn kinds_and_actions_are_named_in_chinese() {
        assert_eq!(kind_label("high_high", Some("高高")), "HH 高高");
        assert_eq!(kind_label("low_low", None), "LL 低低");
        assert_eq!(kind_label("deviation", None), "变差");
        assert_eq!(kind_label("new_kind", Some("新类型")), "新类型");
        assert_eq!(kind_label("new_kind", None), "new_kind");
        assert_eq!(action_label("raise"), "报警产生");
        assert_eq!(action_label("in_service"), "恢复投入");
        assert_eq!(action_label("mystery"), "mystery");
    }

    #[test]
    fn unacknowledged_means_the_two_states_that_wait_for_an_ack() {
        assert!(is_unacknowledged("active_unacknowledged"));
        assert!(is_unacknowledged("returned_unacknowledged"));
        assert!(!is_unacknowledged("active_acknowledged"));
        assert!(!is_unacknowledged("shelved"));
    }

    #[test]
    fn the_first_look_rings_for_nothing_and_later_looks_count_new_ids() {
        let now: HashSet<u64> = [1, 2, 3].into_iter().collect();
        assert_eq!(new_unacknowledged(None, &now), 0);
        let before: HashSet<u64> = [1, 2].into_iter().collect();
        assert_eq!(new_unacknowledged(Some(&before), &now), 1);
        assert_eq!(new_unacknowledged(Some(&now), &before), 0);
    }

    #[test]
    fn a_gate_names_the_first_missing_thing() {
        assert_eq!(
            session_gate(false, true, "alarm.ack", false),
            Some(Gate::SignedOut)
        );
        assert_eq!(
            session_gate(true, false, "alarm.ack", false),
            Some(Gate::Forbidden("alarm.ack"))
        );
        assert_eq!(
            session_gate(true, true, "alarm.ack", true),
            Some(Gate::Busy)
        );
        assert_eq!(session_gate(true, true, "alarm.ack", false), None);
        let combined = first_gate([None, Some(Gate::NothingSelected), Some(Gate::Busy)]);
        assert_eq!(combined, Some(Gate::NothingSelected));
        assert!(Gate::SignedOut.reason().contains("连接与登录"));
        assert!(Gate::Forbidden("alarm.suppress").reason().contains("切除"));
    }

    #[test]
    fn minutes_and_reasons_are_checked_before_the_request() {
        assert_eq!(parse_minutes(" 60 "), Ok(60));
        assert_eq!(parse_minutes("1440"), Ok(1440));
        assert!(parse_minutes("0").is_err());
        assert!(parse_minutes("1441").is_err());
        assert!(parse_minutes("abc").is_err());
        assert!(parse_minutes("1.5").is_err());
        assert_eq!(validate_reason("  换仪表  ").as_deref(), Ok("换仪表"));
        assert!(validate_reason("   ").is_err());
        assert!(validate_reason(&"字".repeat(201)).is_err());
    }

    #[test]
    fn ranges_count_back_from_now() {
        let now = Utc::now();
        assert_eq!(HistoryRange::Hour1.start(now), now - Duration::hours(1));
        assert_eq!(HistoryRange::Day7.start(now), now - Duration::days(7));
        assert_eq!(HistoryRange::from_index(2), HistoryRange::Day1);
        assert_eq!(HistoryRange::Day30.index(), 4);
    }

    #[test]
    fn tab_indexes_round_trip() {
        for tab in AlarmTab::ALL {
            assert_eq!(AlarmTab::from_index(tab.index()), tab);
        }
        assert_eq!(AlarmTab::from_index(9), AlarmTab::Active);
    }

    #[test]
    fn csv_quotes_separators_and_neutralises_formulas() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_text("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(csv_text("-3"), "'-3");
    }

    #[test]
    fn history_csv_has_a_header_and_one_line_per_event() {
        let event: AlarmEvent = serde_json::from_value(json!({
            "id": 7,
            "alarm_id": 3,
            "at": "2026-11-18T08:00:00.000Z",
            "tag": "AL_TEST_01",
            "station": 1,
            "index": 12,
            "action": "shelve",
            "kind": "high",
            "kind_zh": "高",
            "level": 2,
            "level_zh": "严重",
            "value": 81.25,
            "limit": 80.0,
            "user": "operator1",
            "source": "local",
            "detail": {"reason": "测试, 原因", "minutes": 60}
        }))
        .expect("synthetic event");
        let csv = history_csv(&[event]);
        let mut lines = csv.lines();
        assert_eq!(
            lines.next(),
            Some("时间,动作,等级,位号,类型,数值,限值,操作人,来源,说明")
        );
        let row = lines.next().expect("one data row");
        assert!(row.contains(",搁置,严重,AL_TEST_01,H 高,81.25,80,operator1,本机,\"测试, 原因\""));
        assert!(lines.next().is_none());
    }
}
