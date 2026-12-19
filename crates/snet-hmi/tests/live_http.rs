//! `/live` and `/ws` fed through a synthetic receiver tap.

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use snet_collect::{snapshot_tap, SnapshotTap, SnetSnapshotBatch};
use snet_hmi::{
    core::{Capability, HmiEvent},
    testing::{memory_pool, synthetic_registry, FixedPrincipal},
    HmiConfig, HmiState,
};
use snet_protocol::{
    CurrentBlock, CurrentSample, PointAddress, RdbBlock, SnetDataBlock, StatusBlock, StatusKind,
    StatusSample,
};
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

fn address(index: u16) -> PointAddress {
    PointAddress {
        station: 0,
        packed_index: index,
    }
}

fn batch(block: RdbBlock) -> Arc<SnetSnapshotBatch> {
    Arc::new(SnetSnapshotBatch {
        connector_id: "rx1".into(),
        sender: "127.0.0.1:1".into(),
        received_at: Utc::now(),
        stale_after_seconds: 30,
        history_interval_seconds: 60,
        block: SnetDataBlock::Rdb(block),
    })
}

fn float_block(samples: &[(u16, f32)]) -> Arc<SnetSnapshotBatch> {
    batch(RdbBlock::Current(CurrentBlock {
        station: 0,
        group: 0,
        chunk: 0,
        samples: samples
            .iter()
            .map(|&(index, value)| CurrentSample {
                address: address(index),
                raw: value.to_bits(),
            })
            .collect(),
    }))
}

fn status_block(kind: StatusKind, samples: &[(u16, u16)]) -> Arc<SnetSnapshotBatch> {
    batch(RdbBlock::Status(StatusBlock {
        station: 0,
        group: 0,
        chunk: 0,
        kind,
        samples: samples
            .iter()
            .map(|&(index, raw)| StatusSample {
                address: address(index),
                raw,
            })
            .collect(),
    }))
}

async fn state(capabilities: &[Capability]) -> (HmiState, SnapshotTap) {
    let tap = snapshot_tap(64);
    let config = HmiConfig {
        authenticator_override: Some(Arc::new(FixedPrincipal::session("tester", capabilities))),
        ..Default::default()
    };
    let state = HmiState::start_with_registry(
        config,
        memory_pool().await,
        synthetic_registry(),
        Some(&tap),
    )
    .await
    .unwrap();
    (state, tap)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Poll `/live` until `tag` has a value.
async fn wait_for_value(app: &Router, tag: &str) -> Value {
    for _ in 0..60 {
        let (_, body) = get(app, &format!("/live?tags={tag}")).await;
        if let Some(item) = body["values"].as_array().and_then(|v| v.first()) {
            return item.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no live value for {tag}");
}

#[tokio::test]
async fn live_reports_values_unknown_and_missing_tags() {
    let (state, tap) = state(&[Capability::View]).await;
    let app = snet_hmi::router(state);

    // Nothing received yet.
    let (status, body) = get(&app, "/live").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["values"], json!([]));

    tap.send(float_block(&[(10, 42.5), (12, 21.0)])).unwrap();
    tap.send(status_block(StatusKind::Quality, &[(10, 0x00c0)]))
        .unwrap();
    tap.send(status_block(StatusKind::Alarm, &[(10, 0x0008)]))
        .unwrap();
    // The int point is decoded as i32.
    tap.send(batch(RdbBlock::Current(CurrentBlock {
        station: 0,
        group: 0,
        chunk: 0,
        samples: vec![CurrentSample {
            address: address(11),
            raw: 3u32,
        }],
    })))
    .unwrap();

    let item = wait_for_value(&app, "P1001_Y").await;
    assert_eq!(item["value"], 3.0);
    // Wait until the status words of FV1001 are in as well.
    let mut item = wait_for_value(&app, "FV1001").await;
    for _ in 0..60 {
        if item["alarm_word"] == 8 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        item = wait_for_value(&app, "FV1001").await;
    }
    assert_eq!(item["tag"], "FV1001");
    assert_eq!(item["value"], 42.5);
    assert_eq!(item["quality"], 0xc0);
    assert_eq!(item["alarm_word"], 8);
    assert_eq!(item["stale"], false);
    assert_eq!(item["source"], "rx1");
    assert_eq!(item["station"], 0);
    assert_eq!(item["index"], 10);

    // Explicit list: case-insensitive, unknown and not-yet-received reported separately.
    let (_, body) = get(&app, "/live?tags=fv1001,NOPE,,TI1001,FV1001").await;
    let tags: Vec<&str> = body["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["tag"].as_str().unwrap())
        .collect();
    assert_eq!(tags, ["FV1001", "TI1001"]);
    assert_eq!(body["unknown"], json!(["NOPE"]));
    assert_eq!(body["missing"], json!([]));

    // No tags = every known value.
    let (_, body) = get(&app, "/live").await;
    assert_eq!(body["values"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn live_needs_view() {
    let (state, _tap) = state(&[Capability::AlarmAck]).await;
    let app = snet_hmi::router(state);
    let (status, body) = get(&app, "/live").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");
}

// ---------------------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------------------

type Client = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

async fn serve(state: HmiState) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = snet_hmi::router(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

async fn connect(
    addr: std::net::SocketAddr,
    token: &str,
) -> Result<Client, tokio_tungstenite::tungstenite::Error> {
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let url = format!("ws://{addr}/ws?token={token}");
    tokio_tungstenite::client_async(url, tcp)
        .await
        .map(|(client, _)| client)
}

async fn say(client: &mut Client, value: Value) {
    client
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn next_json(client: &mut Client) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .expect("message in time")
            .expect("stream open")
            .expect("no ws error");
        if let Message::Text(text) = message {
            return serde_json::from_str(text.as_str()).unwrap();
        }
    }
}

#[tokio::test]
async fn ws_pushes_subscribed_values_and_events() {
    let (state, tap) = state(&[Capability::View]).await;
    let bus = state.bus().clone();
    let addr = serve(state).await;

    // A value that exists before subscribing arrives as the snapshot.
    tap.send(float_block(&[(10, 1.5)])).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut client = connect(addr, "any").await.unwrap();
    say(
        &mut client,
        json!({"subscribe": ["fv1001", "P1001_Y", "NOPE"]}),
    )
    .await;
    let ack = next_json(&mut client).await;
    assert_eq!(ack["type"], "subscribed");
    assert_eq!(ack["tags"], json!(["FV1001", "P1001_Y"]));
    assert_eq!(ack["unknown"], json!(["NOPE"]));
    let snapshot = next_json(&mut client).await;
    assert_eq!(snapshot["type"], "values");
    assert_eq!(snapshot["snapshot"], true);
    assert_eq!(snapshot["values"][0]["tag"], "FV1001");
    assert_eq!(snapshot["values"][0]["value"], 1.5);

    // A change of a subscribed point is pushed; an unsubscribed point (TI1001) is not.
    tap.send(float_block(&[(12, 9.0), (10, 2.5)])).unwrap();
    let push = next_json(&mut client).await;
    assert_eq!(push["type"], "values");
    assert!(push.get("snapshot").is_none());
    let values = push["values"].as_array().unwrap();
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["tag"], "FV1001");
    assert_eq!(values[0]["value"], 2.5);

    // After unsubscribing nothing is pushed for it any more; events still are, and audit
    // records are withheld without audit.read.
    say(&mut client, json!({"unsubscribe": ["FV1001"]})).await;
    assert_eq!(next_json(&mut client).await["type"], "unsubscribed");
    tap.send(float_block(&[(10, 3.5)])).unwrap();
    bus.send(HmiEvent::Audit {
        payload: json!({"action": "secret"}),
    })
    .unwrap();
    bus.send(HmiEvent::Alarm {
        payload: json!({"n": 1}),
    })
    .unwrap();
    bus.send(HmiEvent::System {
        payload: json!({"n": 2}),
    })
    .unwrap();
    bus.send(HmiEvent::Operation {
        payload: json!({"n": 3}),
    })
    .unwrap();
    let alarm = next_json(&mut client).await;
    assert_eq!(alarm["type"], "alarm");
    assert_eq!(alarm["payload"]["n"], 1);
    assert_eq!(next_json(&mut client).await["type"], "system");
    assert_eq!(next_json(&mut client).await["type"], "operation");
}

#[tokio::test]
async fn ws_audit_events_reach_audit_readers_only() {
    let (state, _tap) = state(&[Capability::View, Capability::AuditRead]).await;
    let bus = state.bus().clone();
    let addr = serve(state).await;
    let mut client = connect(addr, "any").await.unwrap();
    // The connection is registered on the bus before the handshake returns; give the
    // server task a moment to start reading anyway.
    tokio::time::sleep(Duration::from_millis(50)).await;
    bus.send(HmiEvent::Audit {
        payload: json!({"action": "x"}),
    })
    .unwrap();
    let audit = next_json(&mut client).await;
    assert_eq!(audit["type"], "audit");
    assert_eq!(audit["payload"]["action"], "x");
}

#[tokio::test]
async fn ws_rejects_unauthenticated_and_unauthorised_clients() {
    let (state, _tap) = state(&[Capability::View]).await;
    let addr = serve(state).await;
    // FixedPrincipal refuses the bearer `deny`.
    assert!(connect(addr, "deny").await.is_err());

    let (state, _tap) = self::state(&[Capability::AlarmAck]).await;
    let addr = serve(state).await;
    assert!(connect(addr, "any").await.is_err());
}

#[tokio::test]
async fn ws_survives_bad_messages() {
    let (state, _tap) = state(&[Capability::View]).await;
    let addr = serve(state).await;
    let mut client = connect(addr, "any").await.unwrap();
    client
        .send(Message::Text("definitely not json".into()))
        .await
        .unwrap();
    assert_eq!(next_json(&mut client).await["type"], "error");
    say(&mut client, json!({"subscribe": ["TI1001"]})).await;
    assert_eq!(next_json(&mut client).await["type"], "subscribed");
}
