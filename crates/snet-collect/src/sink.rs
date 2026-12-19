//! Event sinks for decoded AS/QS transitions.
//!
//! A sink is just a consumer of [`SnetEvent`] values, so adding another one (a
//! webhook, a message broker, an MQTT bridge) never touches the receiver.

use crate::event::SnetEvent;
use tokio::sync::mpsc;

/// Prints one JSON object per line to stdout.
///
/// This is the neutral default: any log collector, `jq` pipeline or file
/// redirect can consume it, and it carries no credential or network dependency.
#[derive(Debug, Default)]
pub struct StdoutSink;

/// Drain `receiver` until it closes, printing each event as one JSON line.
pub async fn run_stdout_sink(mut receiver: mpsc::Receiver<SnetEvent>) {
    while let Some(event) = receiver.recv().await {
        match serde_json::to_string(&event) {
            Ok(line) => println!("{line}"),
            Err(error) => eprintln!("failed to serialise SNet event: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::{PointAddress, StatusKind};

    #[tokio::test]
    async fn sink_drains_until_the_sender_is_dropped() {
        let (sender, receiver) = mpsc::channel(4);
        let sink = tokio::spawn(run_stdout_sink(receiver));
        sender
            .send(SnetEvent::status_changed(
                "c",
                "C",
                StatusKind::Quality,
                PointAddress {
                    station: 1,
                    packed_index: 2,
                },
                0,
                1,
                "192.0.2.1:46286",
            ))
            .await
            .unwrap();
        drop(sender);
        sink.await.unwrap();
    }

    #[test]
    fn event_payload_keeps_the_documented_field_names() {
        let event = SnetEvent::status_changed(
            "conn",
            "Connector",
            StatusKind::Alarm,
            PointAddress {
                station: 2,
                packed_index: 0x0401,
            },
            0,
            4,
            "192.0.2.10:46286",
        );
        assert_eq!(event.event_type, "control.rdb.alarm_status.changed");
        assert_eq!(event.source_id, "conn:station-2:point-0401");
        assert_eq!(event.payload["old_raw"], 0);
        assert_eq!(event.payload["new_raw"], 4);
        assert_eq!(event.payload["station"], 2);
        assert_eq!(event.payload["packed_index"], 0x0401);
        assert_eq!(event.payload["protocol"], "uwin_snet");
    }
}
