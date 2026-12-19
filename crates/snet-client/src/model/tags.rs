//! Tag registry entries (`GET /tags`, `GET /tags/{name}`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A record point: control-station number plus packed point index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TagId {
    pub station: u8,
    pub index: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    Float,
    Int,
    Other,
}

/// Physical I/O channel a point is linked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IoLink {
    pub slot: u8,
    pub channel: u8,
}

/// One point of the registry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Tag {
    pub id: TagId,
    pub name: String,
    pub comment: Option<String>,
    pub unit: Option<String>,
    pub kind: ValueKind,
    /// Engineering range `(low, high)` when the point has a conversion block.
    pub range: Option<(f64, f64)>,
    pub io: Option<IoLink>,
    /// Point group name (`dgrp.db`).
    pub group: Option<String>,
    /// Full InfoID from `base.db`.
    pub info_id: u32,
    /// Alarm configuration summary (`{"kind": "analog", "high": …, "level": …}`), if any.
    pub alarm: Option<Value>,
}

/// `GET /tags` answer. `total` counts every match, `tags` is one page of them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TagPage {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub tags: Vec<Tag>,
}

/// Query for `GET /tags`. Unset fields are not sent.
#[derive(Debug, Clone, Default)]
pub struct TagQuery {
    /// Case-insensitive substring of the name or the comment.
    pub text: Option<String>,
    /// Exact point group name.
    pub group: Option<String>,
    /// The server default is 500 and the maximum 20 000.
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}
