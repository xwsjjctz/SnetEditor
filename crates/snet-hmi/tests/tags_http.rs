//! `/tags` routes and the project-backed registry, with synthetic data only.

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use serde_json::Value;
use snet_hmi::{
    core::{Capability, TagId, ValueKind},
    testing::{memory_pool, synthetic_registry, FixedPrincipal},
    HmiConfig, HmiState,
};
use snet_protocol::alarm_config::{build_alarm_db, AlarmDbHeader, AlarmRecord, MASK_HIGH};
use std::{fs, path::PathBuf, sync::Arc};
use tower::ServiceExt;

async fn app(capabilities: &[Capability]) -> Router {
    let config = HmiConfig {
        authenticator_override: Some(Arc::new(FixedPrincipal::session("tester", capabilities))),
        ..Default::default()
    };
    let state =
        HmiState::start_with_registry(config, memory_pool().await, synthetic_registry(), None)
            .await
            .unwrap();
    snet_hmi::router(state)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    get_with(app, Request::builder().uri(uri)).await
}

async fn get_with(app: &Router, builder: axum::http::request::Builder) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn names(body: &Value) -> Vec<&str> {
    body["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tag| tag["name"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn lists_and_filters_tags() {
    let app = app(&[Capability::View]).await;

    let (status, body) = get(&app, "/tags").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 3);
    assert_eq!(names(&body), ["FV1001", "P1001_Y", "TI1001"]);
    assert_eq!(body["tags"][0]["id"]["index"], 10);
    assert_eq!(body["tags"][0]["range"][1], 100.0);

    // Name substring, any case.
    let (_, body) = get(&app, "/tags?q=fv10").await;
    assert_eq!(names(&body), ["FV1001"]);
    // Comment substring.
    let (_, body) = get(&app, "/tags?q=%E7%BD%90").await; // 罐
    assert_eq!(names(&body), ["TI1001"]);
    // Group.
    let (_, body) = get(&app, "/tags?group=g1").await;
    assert_eq!(names(&body), ["FV1001", "P1001_Y"]);
    // Paging keeps the total of all matches.
    let (_, body) = get(&app, "/tags?limit=1&offset=1").await;
    assert_eq!(body["total"], 3);
    assert_eq!(names(&body), ["P1001_Y"]);
    // Nothing matches.
    let (_, body) = get(&app, "/tags?q=zzz").await;
    assert_eq!(body["total"], 0);
}

#[tokio::test]
async fn gets_one_tag_by_name() {
    let app = app(&[Capability::View]).await;
    let (status, body) = get(&app, "/tags/ti1001").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "TI1001");
    assert_eq!(body["unit"], "℃");
    let (status, _) = get(&app, "/tags/FV1001.AV").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = get(&app, "/tags/NOPE").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
}

#[tokio::test]
async fn needs_view_and_authentication() {
    let app = app(&[Capability::AlarmAck]).await;
    let (status, body) = get(&app, "/tags").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "forbidden");
    let (status, _) = get(&app, "/tags/FV1001").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let app = self::app(&[Capability::View]).await;
    let (status, _) = get_with(
        &app,
        Request::builder()
            .uri("/tags")
            .header("authorization", "Bearer deny"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------------------
// Registry from a synthetic project directory
// ---------------------------------------------------------------------------------------

struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn header(len: usize, count: u32, count_at: usize) -> Vec<u8> {
    let mut h = vec![0u8; len];
    h[count_at..count_at + 4].copy_from_slice(&count.to_le_bytes());
    h
}

/// A (float, idx 0, range 0..100, module 2 channel 5, group G1, analog HIGH alarm),
/// B (int, idx 1, group G1, switch-on alarm), C (int, idx 3, no group, no alarm).
fn synthetic_project() -> Project {
    let root = std::env::temp_dir().join(format!("snet-hmi-tags-{}", uuid::Uuid::new_v4()));
    let rdb = root.join("Data01/rdb");
    fs::create_dir_all(&rdb).unwrap();
    let mut cfg = vec![0u8; 512];
    cfg[28..32].copy_from_slice(b"Test");
    cfg[412..416].copy_from_slice(b"CS1\0");
    fs::write(root.join("ProjectCfg.cfg"), cfg).unwrap();

    let mut base = header(76, 3, 8);
    for (idx, flags, tag) in [(0u16, 0x0120u16, "A"), (1, 0x0160, "B"), (3, 0x0160, "C")] {
        let mut rec = vec![0u8; 52];
        rec[0..2].copy_from_slice(&idx.to_le_bytes());
        rec[2..4].copy_from_slice(&flags.to_le_bytes());
        rec[8..8 + tag.len()].copy_from_slice(tag.as_bytes());
        rec[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        base.extend(rec);
    }
    fs::write(rdb.join("base.db"), base).unwrap();

    let mut info = header(72, 1, 4);
    let mut row = vec![0u8; 68];
    row[0..4].copy_from_slice(&0u32.to_le_bytes());
    row[4..4 + 6].copy_from_slice(b"demo A");
    info.extend(row);
    fs::write(rdb.join("info.db"), info).unwrap();

    let mut dev = header(72, 1, 4);
    let mut row = vec![0u8; 64];
    row[0..2].copy_from_slice(&0u16.to_le_bytes());
    row[2..4].copy_from_slice(&1u16.to_le_bytes());
    row[14] = 5; // channel
    row[15] = 2; // module
    row[44..48].copy_from_slice(&1u32.to_le_bytes());
    row[48..52].copy_from_slice(&100f32.to_le_bytes());
    row[52..56].copy_from_slice(&0f32.to_le_bytes());
    dev.extend(row);
    fs::write(rdb.join("dev.db"), dev).unwrap();

    let alarm_header = AlarmDbHeader {
        station: 0,
        point_records: 2,
        system_records: 0,
        project_id: 0,
        flag_14: 1,
    };
    let record = |index, mask, level_word| AlarmRecord {
        index,
        system: false,
        reserved_02: 0,
        mask,
        level_word,
        reserved_08: 0,
        reserved_0a: 0,
        high_high: 90.0,
        high: 80.0,
        low: 20.0,
        low_low: 10.0,
        deviation: 1.0,
        deadband: 0.0,
        reserved_24: 0,
    };
    fs::write(
        rdb.join("alarm.db"),
        build_alarm_db(
            &alarm_header,
            &[record(0, MASK_HIGH, 2), record(1, 0x20, 0)],
        ),
    )
    .unwrap();

    let mut dgrp = header(72, 1, 4);
    let mut group = vec![0u8; 160];
    group[0..4].copy_from_slice(&0x100u32.to_le_bytes());
    group[4..6].copy_from_slice(b"G1");
    group[20..24].copy_from_slice(&2u32.to_le_bytes());
    group.extend(0u32.to_le_bytes());
    group.extend(1u32.to_le_bytes());
    dgrp.extend(group);
    fs::write(rdb.join("dgrp.db"), dgrp).unwrap();
    Project(root)
}

#[test]
fn registry_is_built_from_a_project_directory() {
    let project = synthetic_project();
    let registry = snet_hmi::tags::registry_from_project(&HmiConfig {
        project: Some(project.0.clone()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(registry.len(), 3);

    let a = registry.by_name("a").unwrap();
    assert_eq!(
        a.id,
        TagId {
            station: 0,
            index: 0
        }
    );
    assert_eq!(a.kind, ValueKind::Float);
    assert_eq!(a.comment.as_deref(), Some("demo A"));
    assert_eq!(a.range, Some((0.0, 100.0)));
    let io = a.io.unwrap();
    assert_eq!((io.slot, io.channel), (2, 5));
    assert_eq!(a.group.as_deref(), Some("G1"));
    let alarm = a.alarm.as_ref().unwrap();
    assert_eq!(alarm["kind"], "analog");
    assert_eq!(alarm["level"], "severe");
    assert_eq!(alarm["high"], 80.0);
    assert_eq!(alarm["low"], Value::Null);

    let b = registry.by_name("B").unwrap();
    assert_eq!(b.kind, ValueKind::Int);
    assert_eq!(b.group.as_deref(), Some("G1"));
    assert_eq!(b.alarm.as_ref().unwrap()["switch_type"], "on");
    assert!(b.io.is_none());

    let c = registry.by_name("C").unwrap();
    assert_eq!(c.id.index, 3);
    assert!(c.group.is_none() && c.alarm.is_none() && c.range.is_none());
}

/// Reads a real local project when `SNET_HMI_TEST_PROJECT` points at one (never committed).
#[test]
#[ignore = "needs a local project: set SNET_HMI_TEST_PROJECT"]
fn registry_from_a_local_project() {
    let Some(project) = std::env::var_os("SNET_HMI_TEST_PROJECT") else {
        return;
    };
    let registry = snet_hmi::tags::registry_from_project(&HmiConfig {
        project: Some(project.into()),
        ..Default::default()
    })
    .unwrap();
    assert!(!registry.is_empty());
    let grouped = registry.all().iter().filter(|t| t.group.is_some()).count();
    let alarmed = registry.all().iter().filter(|t| t.alarm.is_some()).count();
    eprintln!(
        "{} tags, {grouped} with a group, {alarmed} with an alarm",
        registry.len()
    );
}

#[tokio::test]
async fn engineering_points_include_group_and_range_without_server_root() {
    let project = synthetic_project();
    let config = HmiConfig {
        project: Some(project.0.clone()),
        authenticator_override: Some(Arc::new(FixedPrincipal::session(
            "tester",
            &[Capability::Engineering],
        ))),
        ..Default::default()
    };
    let state =
        HmiState::start_with_registry(config, memory_pool().await, synthetic_registry(), None)
            .await
            .unwrap();
    let (status, table) = get(&snet_hmi::router(state), "/engineering/points").await;
    assert_eq!(status, StatusCode::OK, "{table}");
    assert!(table.get("root").is_none());
    let rows = table["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let a = rows.iter().find(|row| row["tag"] == "A").unwrap();
    assert_eq!(a["group"], "G1");
    assert_eq!(a["range"], serde_json::json!([0.0, 100.0]));
}

#[tokio::test]
async fn engineering_index_scopes_access_and_refreshes_design() {
    let project = synthetic_project();
    let config = HmiConfig {
        project: Some(project.0.clone()),
        authenticator_override: Some(Arc::new(FixedPrincipal::session(
            "tester",
            &[Capability::Engineering],
        ))),
        ..Default::default()
    };
    let state =
        HmiState::start_with_registry(config, memory_pool().await, synthetic_registry(), None)
            .await
            .unwrap();
    let router = snet_hmi::router(state);
    let (status, summary) = get(&router, "/engineering/index").await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["points"], 3);
    for value in [1.25f32, 9.5] {
        let mut bytes = vec![0u8; 76];
        bytes.extend(value.to_le_bytes());
        fs::write(project.0.join("Data01/rdb/curinfo.db"), bytes).unwrap();
        let response = router
            .clone()
            .oneshot(
                Request::post("/engineering/project-snapshot")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"points":["A"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let snap: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(snap["stations"][0]["points"][0]["value"], f64::from(value));
        assert_eq!(snap["live_verified"], false);
    }
    let (status, trace) = get(&router, "/engineering/trace?tag=a&station=0").await;
    assert_eq!(status, StatusCode::OK, "{trace}");
    assert_eq!(trace["points"][0]["point"]["channel"], 5);
    assert_eq!(trace["points"][0]["conversion"]["high"], 100.0);
    assert!(!trace.to_string().contains("snet-hmi-tags-"));
    assert_eq!(
        get(&router, "/engineering/picture-find?tag=A").await.0,
        StatusCode::OK
    );
    assert_eq!(
        get(&router, "/engineering/audit?kind=pid").await.0,
        StatusCode::OK
    );
    assert_eq!(
        get(&router, "/engineering/trace?tag=A&station=1").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&router, "/engineering/index?root=other").await.0,
        StatusCode::BAD_REQUEST
    );
    let view = app(&[Capability::View]).await;
    assert_eq!(
        get(&view, "/engineering/index").await.0,
        StatusCode::FORBIDDEN
    );
    let info = project.0.join("Data01/rdb/info.db");
    fs::remove_file(info).unwrap();
    let (_, trace) = get(&router, "/engineering/trace?tag=A").await;
    assert!(trace["points"][0]["point"]["comment"].is_null());
    let response = router
        .oneshot(
            Request::post("/engineering/history-analysis")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"mode":"quality","points":["A"],"data":"../outside"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
