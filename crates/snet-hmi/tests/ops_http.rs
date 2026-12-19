//! HTTP-level tests of the ops routes, with the real auth module as the audit sink (the
//! authenticator is overridden with a fixed principal). Audit failures failing closed are
//! covered by the engine tests (`ops_engine.rs`) with a failing fake sink.

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use snet_hmi::core::{
    BoxFuture, Capability, PointWriter, Tag, TagId, TagRegistry, ValueKind, WriteOutcome,
};
use snet_hmi::testing::{memory_pool, FixedPrincipal};
use snet_hmi::{HmiConfig, HmiState};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tower::ServiceExt;

struct CountingWriter(AtomicUsize);

impl PointWriter for CountingWriter {
    fn enabled(&self) -> bool {
        true
    }
    fn write(&self, _: TagId, _: f32) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(WriteOutcome {
                ok: true,
                status: Some(0),
                detail: String::new(),
            })
        })
    }
    fn force(&self, id: TagId, value: f32, _: u32) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        self.write(id, value)
    }
    fn release(&self, id: TagId) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        self.write(id, 0.0)
    }
}

fn registry() -> TagRegistry {
    TagRegistry::new(vec![Tag {
        id: TagId {
            station: 0,
            index: 7,
        },
        name: "AO1".into(),
        comment: None,
        unit: None,
        kind: ValueKind::Float,
        range: Some((0.0, 100.0)),
        io: None,
        group: None,
        info_id: 7,
        alarm: None,
    }])
}

async fn app(caps: &[Capability], writer: Option<Arc<CountingWriter>>) -> Router {
    let state = HmiState::start_with_registry(
        HmiConfig {
            authenticator_override: Some(Arc::new(FixedPrincipal::session("tester", caps))),
            writer: writer.map(|writer| writer as Arc<dyn PointWriter>),
            ..Default::default()
        },
        memory_pool().await,
        registry(),
        None,
    )
    .await
    .unwrap();
    snet_hmi::router(state)
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(match body {
            Some(body) => Body::from(body.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

const WRITER_CAPS: [Capability; 3] = [
    Capability::View,
    Capability::PointWrite,
    Capability::PointForce,
];

#[tokio::test]
async fn prepare_returns_a_summary_and_writes_nothing() {
    let writer = Arc::new(CountingWriter(AtomicUsize::new(0)));
    let app = app(&WRITER_CAPS, Some(writer.clone())).await;
    let (status, body) = call(
        &app,
        "POST",
        "/ops/prepare",
        Some(json!({"target": "ao1", "operation": "write", "value": 42.5, "origin": "test"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["confirm"], "reenter");
    assert_eq!(body["target"], "AO1");
    assert!(body["op_id"].as_str().is_some());
    assert!(body["summary"].as_str().unwrap().contains("42.5"));
    assert_eq!(body["steps"][0]["action"], "write");
    assert_eq!(body["steps"][0]["value"], 42.5);
    assert!(body["expires_at"].as_str().is_some());
    assert_eq!(writer.0.load(Ordering::SeqCst), 0);

    let (status, recent) = call(&app, "GET", "/ops/recent?limit=5", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(recent["operations"][0]["state"], "prepared");
    assert_eq!(recent["operations"][0]["operation"], "write");
}

#[tokio::test]
async fn commit_checks_reentry_then_writes_once_with_audit() {
    let writer = Arc::new(CountingWriter(AtomicUsize::new(0)));
    let app = app(&WRITER_CAPS, Some(writer.clone())).await;
    let (_, prepared) = call(
        &app,
        "POST",
        "/ops/point-write",
        Some(json!({"tag": "AO1", "value": 5.0})),
    )
    .await;
    let uri = format!("/ops/{}/commit", prepared["op_id"].as_str().unwrap());
    // A wrong re-entry is refused before anything is audited or written.
    let (status, _) = call(&app, "POST", &uri, Some(json!({"reenter": 6.0}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Garbage body.
    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .body(Body::from("{not json"))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(writer.0.load(Ordering::SeqCst), 0);
    // The right re-entry commits: audited by the real auth module, written exactly once.
    let (status, body) = call(&app, "POST", &uri, Some(json!({"reenter": 5.0}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(writer.0.load(Ordering::SeqCst), 1);
    // Committed once only.
    let (status, _) = call(&app, "POST", &uri, Some(json!({"reenter": 5.0}))).await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(writer.0.load(Ordering::SeqCst), 1);
    let (_, recent) = call(&app, "GET", "/ops/recent?limit=5", None).await;
    assert_ne!(recent["operations"][0]["state"], "prepared", "{recent}");
}

#[tokio::test]
async fn writes_are_503_without_a_writer() {
    let app = app(&WRITER_CAPS, None).await;
    for (uri, body) in [
        (
            "/ops/prepare",
            json!({"target": "AO1", "operation": "write", "value": 1.0}),
        ),
        ("/ops/point-write", json!({"tag": "AO1", "value": 1.0})),
        (
            "/ops/force",
            json!({"tag": "AO1", "value": 1.0, "seconds": 5}),
        ),
        ("/ops/release", json!({"tag": "AO1"})),
    ] {
        let (status, body) = call(&app, "POST", uri, Some(body)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {body}");
        assert_eq!(body["error"]["code"], "writes_disabled");
    }
}

#[tokio::test]
async fn capabilities_and_authentication_are_enforced() {
    let writer = Arc::new(CountingWriter(AtomicUsize::new(0)));
    let viewer = app(&[Capability::View], Some(writer.clone())).await;
    let (status, body) = call(
        &viewer,
        "POST",
        "/ops/prepare",
        Some(json!({"target": "AO1", "operation": "write", "value": 1.0})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _) = call(
        &viewer,
        "POST",
        "/ops/force",
        Some(json!({"tag": "AO1", "value": 1.0, "seconds": 5})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Without the view capability even the read routes are closed.
    let nobody = app(&[], Some(writer.clone())).await;
    for uri in ["/faceplates", "/faceplates/S0_1_1", "/ops/recent"] {
        let (status, _) = call(&nobody, "GET", uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }

    // The test authenticator rejects the bearer `deny`.
    let request = Request::builder()
        .method("POST")
        .uri("/ops/prepare")
        .header("authorization", "Bearer deny")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"target": "AO1", "operation": "write", "value": 1.0}).to_string(),
        ))
        .unwrap();
    let response = viewer.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(writer.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn force_release_and_validation_over_http() {
    let writer = Arc::new(CountingWriter(AtomicUsize::new(0)));
    let app = app(&WRITER_CAPS, Some(writer)).await;
    let (status, body) = call(
        &app,
        "POST",
        "/ops/force",
        Some(json!({"tag": "AO1", "value": 10.0, "seconds": 20})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["confirm"], "reenter");
    assert_eq!(body["capability"], "point.force");
    let (status, body) = call(&app, "POST", "/ops/release", Some(json!({"tag": "AO1"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["confirm"], "ack");
    let (status, body) = call(
        &app,
        "POST",
        "/ops/point-write",
        Some(json!({"tag": "AO1", "value": 150.0})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "out_of_range");
    let (status, _) = call(
        &app,
        "POST",
        "/ops/point-write",
        Some(json!({"tag": "NOPE", "value": 1.0})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "POST", "/ops/force", Some(json!({"tag": "AO1"}))).await;
    assert!(status.is_client_error());
}

#[tokio::test]
async fn faceplate_routes_with_an_empty_inventory() {
    let app = app(&[Capability::View], None).await;
    let (status, body) = call(&app, "GET", "/faceplates?kind=pid1&q=x", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    let (status, body) = call(&app, "GET", "/faceplates/S0_1_1", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}
