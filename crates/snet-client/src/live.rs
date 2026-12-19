//! The push channel `/api/v2/ws`.
//!
//! The client sends `{"subscribe": [...]}` and `{"unsubscribe": [...]}`. The server answers with
//! `subscribed` / `unsubscribed`, a `values` snapshot for newly subscribed points, then `values`
//! updates (coalesced to about 250 ms), and it pushes `alarm`, `operation`, `system` events to
//! every connection and `audit` events only to those with `audit.read`.
//!
//! The socket does not reconnect by itself: when [`LiveSocket::next_event`] returns `Ok(None)` or
//! an error, open a new one with [`SnetClient::connect_live`] and subscribe again.

use crate::client::SnetClient;
use crate::error::{ClientError, ClientResult};
use crate::model::LiveItem;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

/// An open push channel.
pub struct LiveSocket {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

/// One message from the server.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// Answer to a subscribe. `unknown` lists the names that are not in the registry.
    Subscribed {
        tags: Vec<String>,
        unknown: Vec<String>,
    },
    Unsubscribed {
        tags: Vec<String>,
    },
    /// Live values. `snapshot` is true for the values sent right after a subscribe.
    Values {
        snapshot: bool,
        values: Vec<LiveItem>,
    },
    /// An alarm was raised, returned, acknowledged, shelved … (payload shape: `AlarmEvent`).
    Alarm {
        payload: Value,
    },
    /// An operation was prepared, committed or finished.
    Operation {
        payload: Value,
    },
    /// An audit record was written (only sent to `audit.read` connections).
    Audit {
        payload: Value,
    },
    /// A service status change (receiver up or down, write capability …).
    System {
        payload: Value,
    },
    /// The server did not understand a client message.
    Error {
        message: String,
    },
    /// A message type this client does not know yet, kept as JSON.
    Other {
        kind: String,
        raw: Value,
    },
}

#[derive(Deserialize)]
struct Subscribed {
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    unknown: Vec<String>,
}

impl LiveEvent {
    /// Parse one text frame of the channel.
    pub fn parse(text: &str) -> ClientResult<Self> {
        let raw: Value = serde_json::from_str(text).map_err(|error| ClientError::Decode {
            endpoint: "ws".to_owned(),
            message: error.to_string(),
        })?;
        let kind = raw
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let payload = || raw.get("payload").cloned().unwrap_or(Value::Null);
        let decode_error = |error: serde_json::Error| ClientError::Decode {
            endpoint: "ws".to_owned(),
            message: error.to_string(),
        };
        Ok(match kind.as_str() {
            "subscribed" => {
                let Subscribed { tags, unknown } =
                    serde_json::from_value(raw.clone()).map_err(decode_error)?;
                Self::Subscribed { tags, unknown }
            }
            "unsubscribed" => {
                let tags = raw
                    .get("tags")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(decode_error)?
                    .unwrap_or_default();
                Self::Unsubscribed { tags }
            }
            "values" => {
                let snapshot = raw
                    .get("snapshot")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let values = serde_json::from_value(raw.get("values").cloned().unwrap_or_default())
                    .map_err(decode_error)?;
                Self::Values { snapshot, values }
            }
            "alarm" => Self::Alarm { payload: payload() },
            "operation" => Self::Operation { payload: payload() },
            "audit" => Self::Audit { payload: payload() },
            "system" => Self::System { payload: payload() },
            "error" => Self::Error {
                message: raw
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            },
            _ => Self::Other { kind, raw },
        })
    }
}

impl SnetClient {
    /// Open the push channel. The session token (if any) goes in the `Authorization: Bearer`
    /// header of the upgrade request. (The server also accepts `?token=` for browsers, but a URL
    /// can end up in logs, so this native client never puts the token there.) Nothing is
    /// subscribed yet.
    pub async fn connect_live(&self) -> ClientResult<LiveSocket> {
        use tokio_tungstenite::tungstenite::{
            client::IntoClientRequest,
            http::{header::AUTHORIZATION, HeaderValue},
        };
        let url = self.websocket_url();
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|error| ClientError::WebSocket(error.to_string()))?;
        if let Some(token) = self.token() {
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|error| ClientError::WebSocket(error.to_string()))?;
            request.headers_mut().insert(AUTHORIZATION, value);
        }
        let (stream, _response) = connect_async(request)
            .await
            .map_err(|error| ClientError::WebSocket(error.to_string()))?;
        Ok(LiveSocket { stream })
    }
}

impl LiveSocket {
    /// Subscribe to tags by name. The answer arrives as events (`Subscribed`, then a snapshot).
    pub async fn subscribe(&mut self, tags: &[&str]) -> ClientResult<()> {
        self.send_message(json!({ "subscribe": tags })).await
    }

    /// Stop receiving updates for tags.
    pub async fn unsubscribe(&mut self, tags: &[&str]) -> ClientResult<()> {
        self.send_message(json!({ "unsubscribe": tags })).await
    }

    /// Wait for the next event. `Ok(None)` means the server closed the channel; pings are answered
    /// by the protocol layer and never returned.
    pub async fn next_event(&mut self) -> ClientResult<Option<LiveEvent>> {
        loop {
            match self.stream.next().await {
                None | Some(Ok(Message::Close(_))) => return Ok(None),
                Some(Err(error)) => return Err(ClientError::WebSocket(error.to_string())),
                Some(Ok(Message::Text(text))) => return LiveEvent::parse(text.as_str()).map(Some),
                Some(Ok(_)) => continue,
            }
        }
    }

    /// Close the channel politely.
    pub async fn close(&mut self) -> ClientResult<()> {
        self.stream
            .close(None)
            .await
            .map_err(|error| ClientError::WebSocket(error.to_string()))
    }

    async fn send_message(&mut self, value: Value) -> ClientResult<()> {
        self.stream
            .send(Message::Text(value.to_string().into()))
            .await
            .map_err(|error| ClientError::WebSocket(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_snapshot_flag() {
        let text = r#"{"type":"values","snapshot":true,"values":[{"tag":"FV1001","station":0,"index":10,"value":12.5,"quality":192,"alarm_word":null,"updated_at":"2026-01-01T00:00:00Z","stale":false,"source":"rx1"}]}"#;
        match LiveEvent::parse(text).unwrap() {
            LiveEvent::Values { snapshot, values } => {
                assert!(snapshot);
                assert_eq!(values.len(), 1);
                assert_eq!(values[0].tag, "FV1001");
                assert_eq!(values[0].live.value, 12.5);
                assert_eq!(values[0].live.quality, Some(192));
                assert_eq!(values[0].live.alarm_word, None);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn null_value_reads_as_nan() {
        let text = r#"{"type":"values","values":[{"tag":"X","station":0,"index":1,"value":null,"quality":null,"alarm_word":null,"updated_at":"2026-01-01T00:00:00Z","stale":true,"source":"rx1"}]}"#;
        let LiveEvent::Values { snapshot, values } = LiveEvent::parse(text).unwrap() else {
            panic!("expected values");
        };
        assert!(!snapshot);
        assert!(values[0].live.value.is_nan());
        assert!(values[0].live.stale);
    }

    #[test]
    fn subscription_answers_and_pushed_events() {
        let event =
            LiveEvent::parse(r#"{"type":"subscribed","tags":["FV1001"],"unknown":["NOPE"]}"#)
                .unwrap();
        assert_eq!(
            event,
            LiveEvent::Subscribed {
                tags: vec!["FV1001".into()],
                unknown: vec!["NOPE".into()],
            }
        );
        let alarm = LiveEvent::parse(r#"{"type":"alarm","payload":{"id":3}}"#).unwrap();
        assert_eq!(
            alarm,
            LiveEvent::Alarm {
                payload: json!({"id": 3})
            }
        );
        let future = LiveEvent::parse(r#"{"type":"something_new","x":1}"#).unwrap();
        assert!(matches!(future, LiveEvent::Other { ref kind, .. } if kind == "something_new"));
        assert!(LiveEvent::parse("not json").is_err());
    }
}
