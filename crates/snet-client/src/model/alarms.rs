//! Alarms: the active list, the event history, configuration, engine status, tag states, and the
//! local acknowledge / shelve / suppress / out-of-service actions.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Counts per alarm status (`counts` of `GET /alarms/active`, `alarms` of `GET /alarms/status`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct AlarmCounts {
    pub active_unacknowledged: usize,
    pub active_acknowledged: usize,
    pub returned_unacknowledged: usize,
    pub shelved: usize,
}

/// One listed alarm (`alarms[]` of `GET /alarms/active`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AlarmItem {
    pub id: u64,
    pub tag: String,
    pub station: u8,
    pub index: u16,
    pub comment: Option<String>,
    pub unit: Option<String>,
    /// `deviation`, `low_low`, `low`, `high`, `high_high`, `switch_on`, `switch_off` or
    /// `switch_change`.
    pub kind: String,
    pub kind_zh: String,
    /// 0 general, 1 important, 2 severe, 3 emergency.
    pub level: u8,
    pub level_zh: String,
    /// `active_unacknowledged`, `active_acknowledged`, `returned_unacknowledged` or `shelved`.
    pub status: String,
    pub returned: bool,
    pub acknowledged: bool,
    pub raised_at: DateTime<Utc>,
    pub returned_at: Option<DateTime<Utc>>,
    pub acked_at: Option<DateTime<Utc>>,
    pub acked_by: Option<String>,
    pub value: Option<f64>,
    pub limit: Option<f64>,
    /// The point's live value at the time of the answer (shape of `LiveValue`), if any.
    pub current_value: Option<Value>,
    /// `local` (evaluated here) or `controller`.
    pub source: String,
    /// Already in alarm when the engine first saw the point (start-up or restart).
    pub baseline: bool,
}

/// `GET /alarms/active` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ActiveAlarms {
    pub count: usize,
    pub counts: AlarmCounts,
    pub alarms: Vec<AlarmItem>,
}

/// Query for `GET /alarms/active`.
#[derive(Debug, Clone, Default)]
pub struct ActiveAlarmFilter {
    pub tag: Option<String>,
    /// Exact status name (see [`AlarmItem::status`]).
    pub status: Option<String>,
    /// Also list alarms hidden by a shelve.
    pub include_shelved: bool,
}

/// One row of the alarm event history (`events[]` of `GET /alarms/history`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AlarmEvent {
    pub id: Option<i64>,
    pub alarm_id: Option<u64>,
    pub at: DateTime<Utc>,
    pub tag: String,
    pub station: u8,
    pub index: u16,
    /// `raised`, `returned`, `acknowledged`, `shelved`, `suppressed`, … (the engine's action).
    pub action: String,
    pub kind: Option<String>,
    pub kind_zh: Option<String>,
    pub level: Option<u8>,
    pub level_zh: Option<String>,
    pub value: Option<f64>,
    pub limit: Option<f64>,
    pub user: Option<String>,
    pub source: Option<String>,
    pub detail: Value,
}

/// `GET /alarms/history` answer, newest first.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AlarmHistory {
    pub count: usize,
    pub events: Vec<AlarmEvent>,
}

/// Query for `GET /alarms/history`.
#[derive(Debug, Clone, Default)]
pub struct AlarmHistoryQuery {
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub tag: Option<String>,
    pub action: Option<String>,
    /// The server clamps this to 1..=10 000 (default 500).
    pub limit: Option<i64>,
}

/// Alarm configuration of one point (`GET /alarms/config`). A point without configuration only
/// has `tag`, `station`, `index` and `enabled: false`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct AlarmConfigPoint {
    pub tag: String,
    pub station: u8,
    pub index: u16,
    pub enabled: bool,
    /// `analog`, `switch` or `other`.
    pub class: Option<String>,
    pub level: Option<u8>,
    pub level_zh: Option<String>,
    pub mask: Option<u16>,
    /// Limits and dead band of an analog point (`high_high`, `high`, `low`, `low_low`,
    /// `deviation`, `deadband`).
    pub analog: Option<Value>,
    /// `on`, `off`, `change`, or `null`.
    pub switch: Option<String>,
}

/// `GET /alarms/config` without a tag.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AlarmConfigList {
    pub count: usize,
    pub points: Vec<AlarmConfigPoint>,
}

/// `GET /alarms/status`: how the alarms are computed and what the engine sees. Parts that are
/// not needed for the list views stay as JSON.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AlarmStatus {
    /// `auto`.
    pub path: String,
    pub path_note: String,
    pub controller_flag_decoded: bool,
    /// Per station: `mode` (`controller` or `local`), `reason`, counters and timestamps.
    pub stations: Vec<Value>,
    /// Loaded `alarm.db`: `loaded`, `path`, `note`, `records`, `points`, `unregistered_records`.
    pub config: Value,
    pub alarms: AlarmCounts,
    /// Tag states: `shelved`, `suppressed`, `out_of_service` counts.
    pub tags: Value,
}

/// A tag-level state (shelved, suppressed or out of service).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TagStateItem {
    pub tag: String,
    pub station: u8,
    pub index: u16,
    /// `shelved`, `suppressed` or `out_of_service`.
    pub state: String,
    /// When a shelve ends on its own; `None` for the other states.
    pub until: Option<DateTime<Utc>>,
    pub reason: String,
    pub user: String,
    pub since: DateTime<Utc>,
}

/// `GET /alarms/states` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TagStateList {
    pub count: usize,
    pub states: Vec<TagStateItem>,
}

/// `POST /alarms/{id}/ack` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AckOne {
    pub ok: bool,
    pub alarm_id: u64,
    /// `acknowledged` (still listed) or `cleared` (a returned alarm left the list).
    pub result: String,
    pub alarm: Option<Value>,
}

/// An alarm that `POST /alarms/ack` did not acknowledge, and why.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SkippedAlarm {
    pub id: u64,
    /// `not found`, `shelved`, `already acknowledged` or `duplicate id`.
    pub reason: String,
}

/// `POST /alarms/ack` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AckMany {
    pub ok: bool,
    pub acknowledged: Vec<u64>,
    pub skipped: Vec<SkippedAlarm>,
}

/// Answer of the shelve, suppress and out-of-service requests: the resulting state.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StateChange {
    pub ok: bool,
    pub state: TagStateItem,
}

/// `POST /alarms/shelve` body.
#[derive(Debug, Clone, Serialize)]
pub struct ShelveRequest<'a> {
    pub tag: &'a str,
    pub minutes: u32,
    pub reason: &'a str,
}

/// Body of suppress, unsuppress, out-of-service, in-service and unshelve.
#[derive(Debug, Clone, Serialize)]
pub struct TagReasonRequest<'a> {
    pub tag: &'a str,
    pub reason: &'a str,
}
