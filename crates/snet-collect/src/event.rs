//! AS/QS transitions as self-contained event values.
//!
//! The receiver originally emitted platform-specific event records; this crate
//! has no dependency on any event platform, so a transition is described by
//! [`SnetEvent`] and handed to whatever sink the caller configured. The wire
//! payload is unchanged from the original implementation so existing downstream
//! consumers keep parsing the same fields.

use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use serde_json::json;
use snet_protocol::{PointAddress, StatusKind};

/// Severity of one observed transition.
///
/// AS/QS bit semantics are not fully named yet, so every transition stays
/// informational: a catalogue has to supply business meaning before a raw status
/// word can raise an alarm.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SnetEventLevel {
    Info,
}

/// One observed AS or QS change for a single point.
#[derive(Clone, Debug, Serialize)]
pub struct SnetEvent {
    /// `control.rdb.alarm_status.changed` or `control.rdb.quality_status.changed`.
    pub event_type: String,
    /// `<connector>:station-<n>:point-<hex>`.
    pub source_id: String,
    /// `<connector name> station <n> point 0x<hex>`.
    pub source_name: String,
    pub level: SnetEventLevel,
    pub timestamp: DateTime<FixedOffset>,
    pub payload: serde_json::Value,
}

impl SnetEvent {
    pub(crate) fn status_changed(
        connector_id: &str,
        connector_name: &str,
        kind: StatusKind,
        address: PointAddress,
        previous: u16,
        current: u16,
        sender: &str,
    ) -> Self {
        let status_kind = match kind {
            StatusKind::Alarm => "alarm",
            StatusKind::Quality => "quality",
        };
        Self {
            event_type: format!("control.rdb.{status_kind}_status.changed"),
            source_id: format!(
                "{connector_id}:station-{}:point-{:04X}",
                address.station, address.packed_index
            ),
            source_name: format!(
                "{connector_name} station {} point 0x{:04X}",
                address.station, address.packed_index
            ),
            level: SnetEventLevel::Info,
            timestamp: chrono::Utc::now().fixed_offset(),
            payload: json!({
                "protocol": "uwin_snet",
                "status_kind": status_kind,
                "station": address.station,
                "packed_index": address.packed_index,
                "old_raw": previous,
                "new_raw": current,
                "sender": sender,
                "connector_id": connector_id,
            }),
        }
    }
}
