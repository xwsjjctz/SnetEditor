//! History (`GET /history`), vendor and operation events (`GET /events`), and trend groups.

use super::f64_or_nan;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Query for `GET /history`. `tags` is required; unset fields are not sent.
#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    /// Tag names (at most 64 per request).
    pub tags: Vec<String>,
    /// Window start. The server default is one hour before `to`.
    pub from: Option<DateTime<Utc>>,
    /// Window end. The server default is now.
    pub to: Option<DateTime<Utc>>,
    /// Seconds per step; required for the statistics modes.
    pub step: Option<i64>,
    /// `data` (default), `avg`, `max`, `min`, `prespan` or `nextspan`.
    pub mode: Option<String>,
    /// Hold the last value across gaps (`data` mode only).
    pub fill_hold: bool,
    /// Rows per point (the server default is 50 000).
    pub limit: Option<usize>,
    /// `vendor` (the project's `.hdb`) or `snet` (own SQLite history). Default: vendor if present.
    pub source: Option<String>,
    /// Which vendor data folder to read, when the project has more than one (`Data01`…).
    pub data: Option<String>,
}

/// One sample: `[time, value, qs]` on the wire. `time` is Unix seconds, `value` is NaN where the
/// server had no number, `qs` the raw quality word when the source carries one.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct HistoryPoint(
    pub i64,
    #[serde(deserialize_with = "f64_or_nan")] pub f64,
    pub Option<u16>,
);

/// The samples of one point.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HistorySeries {
    pub tag: String,
    pub comment: Option<String>,
    pub unit: Option<String>,
    pub range: Option<(f64, f64)>,
    pub count: usize,
    pub truncated: bool,
    pub points: Vec<HistoryPoint>,
    /// Vendor source only: seconds per recorded slot of the point.
    pub period_seconds: Option<u32>,
}

/// `GET /history` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HistoryResponse {
    /// `vendor` or `snet`.
    pub source: String,
    pub step: Option<i64>,
    pub mode: String,
    /// `gap` or `hold`.
    pub fill: String,
    pub from: i64,
    pub to: i64,
    pub from_time: String,
    pub to_time: String,
    pub limit: usize,
    pub truncated: bool,
    pub series: Vec<HistorySeries>,
    /// Non-fatal notes (for example a skipped vendor file).
    pub warnings: Vec<String>,
}

/// Query for `GET /events`.
#[derive(Debug, Clone, Default)]
pub struct EventQuery {
    /// `op` (operation log), `sys` (system log) or `all` (default).
    pub kind: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    /// Case-insensitive text over the event text and name.
    pub grep: Option<String>,
    /// The newest rows are kept when capped (server default 1000).
    pub limit: Option<usize>,
}

/// One vendor event record (`events[]` of `GET /events`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EventRecord {
    /// RFC 3339 UTC with milliseconds.
    pub time: String,
    pub unix: i64,
    pub millis: u32,
    /// `op` or `sys`.
    pub kind: String,
    /// SNet node (`net.host`): operator station or controller.
    pub node: String,
    /// `op`: `module.object.operation`; `sys`: the event id in hex.
    pub code: String,
    /// Event name (needs the install folder; otherwise the code).
    pub event: String,
    pub user: Option<u8>,
    /// `op`: point index or user number the operation targets.
    pub target: Option<i32>,
    /// `op`: the logged message; `sys`: empty.
    pub text: String,
    /// `sys`: the raw `+0x10` word.
    pub source: Option<String>,
    /// The controller time is its uptime, not wall-clock time.
    pub clock_unsynced: bool,
}

/// `GET /events` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EventsResponse {
    pub events: Vec<EventRecord>,
    /// Matches before the limit was applied.
    pub total: usize,
    pub limit: usize,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

/// One pen of a trend group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendPen {
    pub tag: String,
    /// `#RRGGBB`, `#RGB`, `#RRGGBBAA` or `#RGBA`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

/// A named set of pens kept per user (or shared with everyone).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TrendGroup {
    pub id: i64,
    pub name: String,
    pub owner: String,
    /// The caller owns the group.
    pub mine: bool,
    pub shared: bool,
    /// Default time span in seconds; `None` = not set.
    pub span_seconds: Option<i64>,
    pub pens: Vec<TrendPen>,
    pub created_at: String,
    pub updated_at: String,
}

/// Body of `POST /trends/groups` (all fields) and `PUT /trends/groups/{id}` (only the fields set).
#[derive(Debug, Clone, Default, Serialize)]
pub struct TrendGroupRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pens: Option<Vec<TrendPen>>,
    /// `0` clears the span; leaving it `None` keeps the stored value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
}
