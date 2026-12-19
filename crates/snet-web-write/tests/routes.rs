//! HTTP-level guarantees of the write service: every `/api/write/*` route needs the
//! bearer token, `confirm` must repeat the index, and a request that is off the
//! allowlist, out of range, or sent to a read-only service is refused before the
//! writer thread is ever asked to talk to a controller.
//!
//! None of these tests reaches UDP 46601: a refused request never leaves
//! `WriteService::dispatch`, and the one accepted path that would (an allowed,
//! in-range value on an enabled service) is deliberately not exercised here.

use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use snet_web_write::{build_write_router, AllowedPoint, WriteService, WriteState, WriterOptions};
use sqlx::sqlite::SqlitePoolOptions;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const TOKEN: &str = "test-write-token";

fn audit_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "snet-write-test-{}-{name}.jsonl",
        std::process::id()
    ))
}

/// A write router over an in-memory database. The writer targets loopback and is
/// never reached by the requests below.
async fn router(enabled: bool, name: &str) -> (Router, PathBuf) {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("open in-memory database");
    snet_store::migrate(&pool).await.expect("migrate");
    let audit = audit_path(name);
    let _ = std::fs::remove_file(&audit);
    let service = WriteService::start(
        WriterOptions {
            src_ip: Ipv4Addr::LOCALHOST,
            controller: Ipv4Addr::LOCALHOST,
            project_id: 0,
            allow: vec![AllowedPoint {
                index: 15,
                tag: "AO0015".into(),
                min: 0.0,
                max: 50.0,
                unit: String::new(),
            }],
            audit_path: audit.clone(),
            min_interval: Duration::ZERO,
            reply_timeout: Duration::from_millis(50),
        },
        enabled,
    )
    .expect("start writer");
    let state = WriteState {
        service,
        token: Arc::new(TOKEN.into()),
        audit_path: audit.clone(),
    };
    (build_write_router(state, pool), audit)
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    authorization: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(value) = authorization {
        request = request.header("authorization", value);
    }
    let body = match body {
        Some(json) => {
            request = request.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .expect("router response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn bearer() -> Option<&'static str> {
    Some("Bearer test-write-token")
}

#[tokio::test]
async fn every_write_route_requires_the_exact_bearer_token() {
    let (router, _) = router(true, "auth").await;
    let write = serde_json::json!({ "index": 15, "value": 10.0, "confirm": 15 });
    let hold = serde_json::json!({ "index": 15, "value": 10.0, "confirm": 15, "seconds": 5 });
    let release = serde_json::json!({ "index": 15, "confirm": 15 });
    let routes = [
        ("GET", "/api/write/points", None),
        ("GET", "/api/write/audit", None),
        ("POST", "/api/write/value", Some(write)),
        ("POST", "/api/write/hold", Some(hold)),
        ("POST", "/api/write/release", Some(release)),
    ];
    let rejected = [
        None,
        Some("Bearer wrong"),
        Some("Bearer "),
        Some("test-write-token"),
        Some("Basic test-write-token"),
        Some("bearer test-write-token"),
    ];
    for (method, uri, body) in &routes {
        for authorization in rejected {
            let (status, _) = send(&router, method, uri, authorization, body.clone()).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{method} {uri} with {authorization:?}"
            );
        }
    }
    let (status, _) = send(&router, "GET", "/api/write/points", bearer(), None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn read_only_service_refuses_writes_and_holds_with_403() {
    let (router, audit) = router(false, "read-only").await;
    let (status, body) = send(&router, "GET", "/api/write/points", bearer(), None).await;
    assert_eq!(status, StatusCode::OK);
    let points: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(points["enabled"], false);
    assert_eq!(points["points"][0]["index"], 15);

    let (status, body) = send(
        &router,
        "POST",
        "/api/write/value",
        bearer(),
        Some(serde_json::json!({ "index": 15, "value": 10.0, "confirm": 15 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("\"ok\":false"));

    let (status, body) = send(
        &router,
        "POST",
        "/api/write/hold",
        bearer(),
        Some(serde_json::json!({ "index": 15, "value": 10.0, "confirm": 15, "seconds": 5 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A refused write never reaches the writer thread, so nothing is audited.
    assert!(
        !audit.exists(),
        "refused writes must not be audited as sent"
    );
}

#[tokio::test]
async fn confirm_must_repeat_the_index() {
    let (router, _) = router(true, "confirm").await;
    let cases = [
        (
            "/api/write/value",
            serde_json::json!({ "index": 15, "value": 10.0, "confirm": 16 }),
        ),
        (
            "/api/write/hold",
            serde_json::json!({ "index": 15, "value": 10.0, "confirm": 0, "seconds": 5 }),
        ),
        (
            "/api/write/release",
            serde_json::json!({ "index": 15, "confirm": 14 }),
        ),
    ];
    for (uri, body) in cases {
        let (status, text) = send(&router, "POST", uri, bearer(), Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {text}");
    }
}

#[tokio::test]
async fn points_off_the_allowlist_or_out_of_range_are_refused_with_400() {
    let (router, audit) = router(true, "allowlist").await;
    let cases = [
        // Not on the allowlist at all.
        serde_json::json!({ "index": 16, "value": 10.0, "confirm": 16 }),
        // On the allowlist, outside 0..=50 on either side.
        serde_json::json!({ "index": 15, "value": 50.01, "confirm": 15 }),
        serde_json::json!({ "index": 15, "value": -0.01, "confirm": 15 }),
    ];
    for body in cases {
        let (status, text) = send(
            &router,
            "POST",
            "/api/write/value",
            bearer(),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {text}");
        let hold = serde_json::json!({
            "index": body["index"],
            "value": body["value"],
            "confirm": body["confirm"],
            "seconds": 5,
        });
        let (status, text) = send(&router, "POST", "/api/write/hold", bearer(), Some(hold)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "hold {body}: {text}");
    }
    assert!(
        !audit.exists(),
        "refused writes must not be audited as sent"
    );
}

#[tokio::test]
async fn hold_duration_is_bounded() {
    let (router, _) = router(true, "hold-bounds").await;
    for seconds in [0u32, 3601] {
        let (status, text) = send(
            &router,
            "POST",
            "/api/write/hold",
            bearer(),
            Some(serde_json::json!({ "index": 15, "value": 10.0, "confirm": 15, "seconds": seconds })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "seconds={seconds}: {text}");
    }
}

#[tokio::test]
async fn malformed_bodies_are_rejected_before_dispatch() {
    let (router, audit) = router(true, "malformed").await;
    for body in [
        serde_json::json!({ "index": 15, "value": 10.0 }),
        serde_json::json!({ "index": 15, "value": "10", "confirm": 15 }),
        serde_json::json!({ "index": -1, "value": 10.0, "confirm": -1 }),
        serde_json::json!({ "index": 70000, "value": 10.0, "confirm": 70000 }),
    ] {
        let (status, text) = send(
            &router,
            "POST",
            "/api/write/value",
            bearer(),
            Some(body.clone()),
        )
        .await;
        assert!(status.is_client_error(), "{body}: {status} {text}");
    }
    assert!(!audit.exists());
}
