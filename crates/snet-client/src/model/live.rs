//! Live values: `GET /live` and the values pushed on the WebSocket.

use super::f64_or_nan;
use chrono::{DateTime, Utc};
use serde::Deserialize;

/// The latest value of one point. `quality` and `alarm_word` are the raw words from the wire;
/// their bit meanings are not decoded here, so show them as they are.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LiveValue {
    #[serde(deserialize_with = "f64_or_nan")]
    pub value: f64,
    pub quality: Option<u16>,
    pub alarm_word: Option<u16>,
    pub updated_at: DateTime<Utc>,
    /// No update within the receiver's stale window.
    pub stale: bool,
    /// Receiver (connector) id the value came from.
    pub source: String,
}

/// A live value with its tag, as sent by `/live` and by the WebSocket `values` messages.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LiveItem {
    pub tag: String,
    pub station: u8,
    pub index: u16,
    #[serde(flatten)]
    pub live: LiveValue,
}

/// `GET /live` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LiveResponse {
    pub generated_at: DateTime<Utc>,
    pub values: Vec<LiveItem>,
    /// Requested names that are not in the registry.
    pub unknown: Vec<String>,
    /// Known points that have not been received yet.
    pub missing: Vec<String>,
}
