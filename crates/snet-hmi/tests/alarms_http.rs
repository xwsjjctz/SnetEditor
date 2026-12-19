//! `/alarms/*` over HTTP: authorization, validation and reads. The acknowledge path depends on
//! the audit sink of the auth module, so the mutation tests only assert what holds for any
//! sink (validation errors, capability errors, fail-closed behaviour).

mod alarms_support;

use alarms_support::*;
use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use snet_collect::{snapshot_tap, SnapshotTap};
use snet_hmi::core::{Capability, Principal, PrincipalSource};
use snet_hmi::testing::{memory_pool, synthetic_registry, FixedPrincipal};
use snet_hmi::{HmiConfig, HmiState};
use snet_protocol::alarm_config::build_alarm_db;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

struct Fixture {
    app: Router,
    tap: SnapshotTap,
    dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn fixture(authenticator: FixedPrincipal, name: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("snet_hmi_alarms_{name}_{}", std::process::id()));
    let rdb = dir.join("Data01").join("rdb");
    std::fs::create_dir_all(&rdb).unwrap();
    let db = alarm_db(vec![analog_record(FV, 2), switch_on_record(PUMP, 1)]);
    std::fs::write(
        rdb.join("alarm.db"),
        build_alarm_db(&db.header, &db.records),
    )
    .unwrap();
    let tap = snapshot_tap(64);
    let state = HmiState::start_with_registry(
        HmiConfig {
            project: Some(dir.clone()),
            authenticator_override: Some(Arc::new(authenticator)),
            ..Default::default()
        },
        memory_pool().await,
        synthetic_registry(),
        Some(&tap),
    )
    .await
    .unwrap();
    Fixture {
        app: snet_hmi::router(state),
        tap,
        dir,
    }
}

async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(body) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn operator() -> FixedPrincipal {
    FixedPrincipal::session(
        "op",
        &[
            Capability::View,
            Capability::AlarmAck,
            Capability::AlarmShelve,
        ],
    )
}

async fn feed_high_alarm(tap: &SnapshotTap, app: &Router) {
    tap.send(Arc::new(floats(&[(FV, 50.0)], at(0)))).unwrap();
    tap.send(Arc::new(floats(&[(FV, 85.0)], at(1)))).unwrap();
    for _ in 0..100 {
        let (_, body) = call(app, Method::GET, "/alarms/active", None).await;
        if body["count"] == 1 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("alarm never appeared");
}

#[tokio::test]
async fn reads_work_for_a_viewer() {
    let fx = fixture(FixedPrincipal::session("v", &[Capability::View]), "reads").await;
    feed_high_alarm(&fx.tap, &fx.app).await;

    let (status, active) = call(&fx.app, Method::GET, "/alarms/active", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(active["alarms"][0]["tag"], "FV1001");
    assert_eq!(active["alarms"][0]["status"], "active_unacknowledged");
    assert_eq!(active["counts"]["active_unacknowledged"], 1);

    let (_, active) = call(&fx.app, Method::GET, "/alarms/active?status=shelved", None).await;
    assert_eq!(active["count"], 0);
    let (status, _) = call(&fx.app, Method::GET, "/alarms/active?status=bogus", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, history) = call(
        &fx.app,
        Method::GET,
        "/alarms/history?tag=fv1001&limit=5",
        None,
    )
    .await;
    assert_eq!(history["events"][0]["action"], "raise");
    let (_, history) = call(
        &fx.app,
        Method::GET,
        "/alarms/history?from=2000-01-01T00:00:00Z&to=4000000000",
        None,
    )
    .await;
    assert_eq!(history["count"], 1);
    let (status, _) = call(&fx.app, Method::GET, "/alarms/history?from=yesterday", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, config) = call(&fx.app, Method::GET, "/alarms/config?tag=FV1001", None).await;
    assert_eq!(config["analog"]["high_high"], 90.0);
    assert_eq!(config["level"], 2);
    let (status, _) = call(&fx.app, Method::GET, "/alarms/config?tag=NOPE", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, config) = call(&fx.app, Method::GET, "/alarms/config", None).await;
    assert_eq!(config["count"], 2);

    let (_, status) = call(&fx.app, Method::GET, "/alarms/status", None).await;
    assert_eq!(status["config"]["loaded"], true);
    assert_eq!(status["config"]["path"], "Data01/rdb/alarm.db");
    assert_eq!(status["stations"][0]["mode"], "local");
    let (_, states) = call(&fx.app, Method::GET, "/alarms/states", None).await;
    assert_eq!(states["count"], 0);
}

#[tokio::test]
async fn changes_need_a_session_and_the_capability() {
    // A viewer session: no alarm.* capability.
    let fx = fixture(FixedPrincipal::session("v", &[Capability::View]), "viewer").await;
    feed_high_alarm(&fx.tap, &fx.app).await;
    let (status, body) = call(&fx.app, Method::POST, "/alarms/1/ack", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _) = call(
        &fx.app,
        Method::POST,
        "/alarms/ack",
        Some(json!({"ids": [1]})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &fx.app,
        Method::POST,
        "/alarms/shelve",
        Some(json!({"tag": "FV1001", "minutes": 5, "reason": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for path in ["/alarms/suppress", "/alarms/out-of-service"] {
        let (status, _) = call(
            &fx.app,
            Method::POST,
            path,
            Some(json!({"tag": "FV1001", "reason": "x"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }

    // An operator may ack / shelve but not suppress.
    let fx2 = fixture(operator(), "operator").await;
    let (status, _) = call(
        &fx2.app,
        Method::POST,
        "/alarms/suppress",
        Some(json!({"tag": "FV1001", "reason": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A read-token principal is never allowed to change anything.
    let token = FixedPrincipal(Principal {
        user: "token".into(),
        user_id: None,
        roles: vec![],
        capabilities: BTreeSet::from([Capability::View, Capability::AlarmAck]),
        source: PrincipalSource::ReadToken,
    });
    let fx3 = fixture(token, "token").await;
    let (status, _) = call(
        &fx3.app,
        Method::POST,
        "/alarms/ack",
        Some(json!({"ids": [1]})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Unauthenticated requests are refused by the authenticator.
    let response = fx2
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/alarms/active")
                .header(header::AUTHORIZATION, "Bearer deny")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn request_validation() {
    let fx = fixture(operator(), "validation").await;
    let (status, _) = call(
        &fx.app,
        Method::POST,
        "/alarms/ack",
        Some(json!({"ids": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &fx.app,
        Method::POST,
        "/alarms/shelve",
        Some(json!({"tag": "FV1001", "minutes": 0, "reason": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &fx.app,
        Method::POST,
        "/alarms/shelve",
        Some(json!({"tag": "FV1001", "minutes": 5, "reason": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &fx.app,
        Method::POST,
        "/alarms/shelve",
        Some(json!({"tag": "NOPE", "minutes": 5, "reason": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&fx.app, Method::POST, "/alarms/99/ack", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Whatever the audit sink does, the outcome must be consistent: the audit stub of the
/// skeleton fails (500) and then nothing may have changed; a working sink acknowledges.
#[tokio::test]
async fn ack_is_fail_closed_on_audit() {
    let fx = fixture(operator(), "ack").await;
    feed_high_alarm(&fx.tap, &fx.app).await;
    let (_, active) = call(&fx.app, Method::GET, "/alarms/active", None).await;
    let id = active["alarms"][0]["id"].as_u64().unwrap();
    let (status, body) = call(&fx.app, Method::POST, &format!("/alarms/{id}/ack"), None).await;
    let (_, active) = call(&fx.app, Method::GET, "/alarms/active", None).await;
    match status {
        StatusCode::OK => {
            assert_eq!(body["result"], "acknowledged");
            assert_eq!(active["alarms"][0]["status"], "active_acknowledged");
        }
        other => {
            assert_eq!(other, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
            assert_eq!(active["alarms"][0]["status"], "active_unacknowledged");
        }
    }
}

/// Local-project smoke test: `SNET_ALARM_PROJECT=<project dir>` (never committed anywhere).
#[tokio::test]
#[ignore = "needs a local UWin project in SNET_ALARM_PROJECT"]
async fn local_project_alarm_config_loads() {
    let Some(project) = std::env::var_os("SNET_ALARM_PROJECT") else {
        eprintln!("SNET_ALARM_PROJECT not set");
        return;
    };
    let load = snet_hmi::alarms::AlarmConfigLoad::from_config(&HmiConfig {
        project: Some(project.into()),
        ..Default::default()
    });
    let db = load.db.expect("alarm.db readable");
    println!("alarm.db records: {}", db.records.len());
    assert_eq!(
        db.records.len() as u32,
        db.header.point_records + u32::from(db.header.system_records)
    );
}
