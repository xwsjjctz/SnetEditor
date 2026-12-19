//! `/history`, `/trends/groups` and `/events` over HTTP, on synthetic data only.
//!
//! The vendor files are written by a small builder below (same layout as the unit tests of
//! `snet_protocol::history` / `events`). A last, `#[ignore]`d test runs the same endpoints on
//! a real local project named by `SNET_HMI_TEST_PROJECT`.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use snet_hmi::{
    core::{Capability, Principal, PrincipalSource},
    testing::{memory_pool, synthetic_registry, FixedPrincipal},
    HmiConfig, HmiState,
};
use sqlx::SqlitePool;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use tower::ServiceExt;

/// Start of the synthetic history.
const B: i64 = 1_800_000_000;

// ---------------------------------------------------------------------------------------
// Synthetic vendor files
// ---------------------------------------------------------------------------------------

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("snet-hmi-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SLOTS_PER_STATION: usize = 65536;
const DATA_LEN_AT: usize = 0xFC0010;
const FIRST_TABLE: usize = 0xFC0014;
const DATA: usize = 0x1F80014;

/// A chunk of 10 slots of 10 s: `values` at `slots`; `kind` 3 = f32 change points, 2 = bytes.
fn chunk(t0: i32, kind: u8, values: &[f32], slots: &[u8], qs: u16) -> Vec<u8> {
    let mut c = Vec::new();
    c.extend_from_slice(&t0.to_le_bytes());
    c.extend_from_slice(&10i32.to_le_bytes());
    c.extend_from_slice(&[10, values.len() as u8, kind | 0x40, 1]);
    for v in values {
        if kind == 2 {
            c.push(*v as u8);
        } else {
            c.extend_from_slice(&v.to_le_bytes());
        }
    }
    c.extend_from_slice(slots);
    c.extend_from_slice(&qs.to_le_bytes());
    c.push(0);
    c
}

fn hdb_file(base: u32, last: u32, points: &[(u8, u16, Vec<u8>)]) -> Vec<u8> {
    let mut data = Vec::new();
    let mut first = Vec::new();
    for (station, index, chunk) in points {
        first.push((
            usize::from(*station) * SLOTS_PER_STATION + usize::from(*index),
            data.len() as u32,
        ));
        data.extend_from_slice(chunk);
        data.extend_from_slice(&(-1i32).to_le_bytes());
    }
    let mut file = vec![0xFF; DATA];
    file[..4].copy_from_slice(b"UW00");
    for at in [4, 8] {
        file[at..at + 4].copy_from_slice(&base.to_le_bytes());
    }
    file[12..16].copy_from_slice(&last.to_le_bytes());
    file[DATA_LEN_AT..DATA_LEN_AT + 4].copy_from_slice(&(data.len() as u32).to_le_bytes());
    for (slot, offset) in first {
        file[FIRST_TABLE + 4 * slot..][..4].copy_from_slice(&offset.to_le_bytes());
    }
    file.extend_from_slice(&data);
    file
}

/// Two day files under `Data63/hdata/0`: FV1001 (0:10) and P1001_Y (0:11) recorded.
///
/// FV1001: B 10, B+40 20, B+90 30 | B+100 40, B+190 40 (QS 4); P1001_Y: 0 / 1 / 1.
fn write_history(project: &Path) {
    let dir = project.join("Data63").join("hdata").join("0");
    std::fs::create_dir_all(&dir).unwrap();
    let base = B as u32;
    let day1 = hdb_file(
        base,
        base + 90,
        &[
            (0, 10, chunk(0, 3, &[10.0, 20.0, 30.0], &[0, 4, 9], 4)),
            (0, 11, chunk(0, 2, &[0.0, 1.0, 1.0], &[0, 3, 9], 0x204)),
        ],
    );
    let day2 = hdb_file(
        base + 100,
        base + 190,
        &[(0, 10, chunk(0, 3, &[40.0, 40.0], &[0, 9], 4))],
    );
    std::fs::write(dir.join("0.hdb"), day1).unwrap();
    std::fs::write(dir.join("1.hdb"), day2).unwrap();
}

/// An event file with one block of `capacity` records.
fn event_file(record_size: usize, records: &[Vec<u8>]) -> Vec<u8> {
    let capacity = records.len().max(4);
    let mut bytes = vec![0u8; 0x62 + 512 * 36];
    bytes[0..4].copy_from_slice(&6u32.to_le_bytes());
    bytes[0x14..0x16].copy_from_slice(&512u16.to_le_bytes());
    bytes[0x16..0x18].copy_from_slice(&1u16.to_le_bytes());
    bytes[0x62..0x64].copy_from_slice(&(capacity as u16).to_le_bytes());
    bytes[0x64..0x66].copy_from_slice(&(records.len() as u16).to_le_bytes());
    let mut block = vec![0u8; capacity * record_size];
    for (i, record) in records.iter().enumerate() {
        block[i * record_size..(i + 1) * record_size].copy_from_slice(record);
    }
    bytes.extend(block);
    bytes
}

fn op_record(time: u32, millis: u16, op: u8, text: &str) -> Vec<u8> {
    let mut r = vec![0u8; 0xFC];
    r[..4].copy_from_slice(&[0, 4, op, 1]);
    r[4..8].copy_from_slice(&time.to_le_bytes());
    r[8..10].copy_from_slice(&millis.to_le_bytes());
    r[10..12].copy_from_slice(&0x03EFu16.to_le_bytes());
    r[16..20].copy_from_slice(&1i32.to_le_bytes());
    r[0x14..0x14 + text.len()].copy_from_slice(text.as_bytes());
    r
}

fn sys_record(time: u32, id: u32) -> Vec<u8> {
    let mut r = vec![0u8; 0x1C];
    r[2..4].copy_from_slice(&4u16.to_le_bytes());
    r[4..8].copy_from_slice(&time.to_le_bytes());
    r[8..12].copy_from_slice(&500_000_000u32.to_le_bytes());
    r[12..16].copy_from_slice(&id.to_le_bytes());
    r
}

/// OP: three operations; SY: two events and an exact repeat of the first.
fn write_events(project: &Path) {
    let op = project.join("Event").join("0");
    let sys = project.join("Event").join("7");
    std::fs::create_dir_all(&op).unwrap();
    std::fs::create_dir_all(&sys).unwrap();
    let t = B as u32;
    let ops = [
        op_record(t + 30, 5, 6, "user Admin login"),
        op_record(t + 10, 250, 7, "user Admin logout"),
        op_record(t + 20, 0, 6, "user Bob login"),
    ];
    std::fs::write(op.join("OP_0.dat"), event_file(0xFC, &ops)).unwrap();
    let first = sys_record(t + 15, 0x81C1_0605);
    let sysrecords = [first.clone(), sys_record(t + 25, 0x8141_0501), first];
    std::fs::write(sys.join("SY_0.dat"), event_file(0x1C, &sysrecords)).unwrap();
}

// ---------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------

fn principal(user: &str, source: PrincipalSource, capabilities: &[Capability]) -> FixedPrincipal {
    FixedPrincipal(Principal {
        user: user.into(),
        user_id: Some(1),
        roles: vec!["test".into()],
        capabilities: capabilities.iter().copied().collect::<BTreeSet<_>>(),
        source,
    })
}

async fn app_with(
    pool: &SqlitePool,
    config: HmiConfig,
    who: FixedPrincipal,
    registry: snet_hmi::core::TagRegistry,
) -> Router {
    let state = HmiState::start_with_registry(
        HmiConfig {
            authenticator_override: Some(Arc::new(who)),
            ..config
        },
        pool.clone(),
        registry,
        None,
    )
    .await
    .unwrap();
    snet_hmi::router(state)
}

async fn session_app(pool: &SqlitePool, user: &str, config: HmiConfig) -> Router {
    app_with(
        pool,
        config,
        FixedPrincipal::session(user, &[Capability::View]),
        synthetic_registry(),
    )
    .await
}

fn project_config(project: &Path) -> HmiConfig {
    HmiConfig {
        project: Some(project.to_path_buf()),
        ..HmiConfig::default()
    }
}

async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(json) => {
            request = request.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    call(app, Method::GET, uri, None).await
}

fn points(series: &Value) -> Vec<(i64, f64)> {
    series["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p[0].as_i64().unwrap(), p[1].as_f64().unwrap()))
        .collect()
}

fn warnings(body: &Value) -> String {
    body["warnings"].to_string()
}

// ---------------------------------------------------------------------------------------
// /history, vendor source
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn vendor_history_returns_change_points_across_day_files() {
    let project = Tmp::new("vendor");
    write_history(&project.0);
    let pool = memory_pool().await;
    let app = session_app(&pool, "alice", project_config(&project.0)).await;

    // No `source`: the project has history, so vendor.
    let uri = format!("/history?tags=FV1001&from={B}&to={}", B + 200);
    let (status, body) = get(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "vendor");
    assert_eq!(body["step"], Value::Null);
    assert_eq!(body["mode"], "data");
    assert_eq!(body["truncated"], false);
    assert_eq!(body["from"], B);
    assert_eq!(body["from_time"], "2027-01-15T08:00:00Z");
    let series = &body["series"][0];
    assert_eq!(series["tag"], "FV1001");
    assert_eq!(series["unit"], "%");
    assert_eq!(series["range"], json!([0.0, 100.0]));
    assert_eq!(
        points(series),
        vec![
            (B, 10.0),
            (B + 40, 20.0),
            (B + 90, 30.0),
            (B + 100, 40.0),
            (B + 190, 40.0)
        ]
    );
    assert_eq!(series["points"][0][2], 4, "QS rides along");

    // A window inside the second day file only.
    let (_, late) = get(
        &app,
        &format!("/history?tags=fv1001&from={}&to={}", B + 95, B + 200),
    )
    .await;
    assert_eq!(
        points(&late["series"][0]),
        vec![(B + 100, 40.0), (B + 190, 40.0)]
    );

    // Two tags, RFC 3339 times, the digital one carries its QS word.
    let (_, two) = get(
        &app,
        "/history?tags=FV1001,P1001_Y&from=2027-01-15T08:00:00Z&to=2027-01-15T08:03:20Z",
    )
    .await;
    assert_eq!(two["series"].as_array().unwrap().len(), 2);
    assert_eq!(
        points(&two["series"][1]),
        vec![(B, 0.0), (B + 30, 1.0), (B + 90, 1.0)]
    );
    assert_eq!(two["series"][1]["points"][1][2], 0x204);

    // Capped rows report truncation.
    let (_, capped) = get(
        &app,
        &format!("/history?tags=FV1001&from={B}&to={}&limit=2", B + 200),
    )
    .await;
    assert_eq!(points(&capped["series"][0]).len(), 2);
    assert_eq!(capped["series"][0]["truncated"], true);
    assert_eq!(capped["truncated"], true);

    // A tag that is not in the history files says so instead of failing.
    let (status, quiet) = get(
        &app,
        &format!("/history?tags=TI1001&from={B}&to={}", B + 200),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(points(&quiet["series"][0]).is_empty());
    assert!(warnings(&quiet).contains("TI1001"));

    // Outside every file.
    let (_, none) = get(
        &app,
        &format!("/history?tags=FV1001&from={}&to={}", B + 5000, B + 6000),
    )
    .await;
    assert!(points(&none["series"][0]).is_empty());
}

#[tokio::test]
async fn vendor_grid_and_statistics() {
    let project = Tmp::new("grid");
    write_history(&project.0);
    let pool = memory_pool().await;
    let app = session_app(&pool, "alice", project_config(&project.0)).await;
    let base = format!("/history?tags=FV1001&source=vendor&from={B}&to={}", B + 200);

    let (status, grid) = get(&app, &format!("{base}&step=50")).await;
    assert_eq!(status, StatusCode::OK, "{grid}");
    assert_eq!(grid["step"], 50);
    assert_eq!(
        points(&grid["series"][0]),
        vec![(B, 10.0), (B + 50, 20.0), (B + 100, 40.0), (B + 150, 40.0)]
    );

    let (_, hold) = get(&app, &format!("{base}&step=60&fill=hold")).await;
    assert_eq!(hold["fill"], "hold");
    assert_eq!(points(&hold["series"][0]).first(), Some(&(B, 10.0)));

    let (_, max) = get(&app, &format!("{base}&step=100&mode=max")).await;
    assert_eq!(max["mode"], "max");
    // Max rows carry the time of the extreme sample.
    assert_eq!(points(&max["series"][0])[0], (B + 90, 30.0));
    let (_, avg) = get(&app, &format!("{base}&step=100&mode=avg")).await;
    assert_eq!(points(&avg["series"][0]).len(), 2);
    let (_, span) = get(&app, &format!("{base}&step=100&mode=nextspan")).await;
    assert_eq!(points(&span["series"][0]).len(), 2);

    // The grid never runs past the row cap.
    let (_, capped) = get(&app, &format!("{base}&step=1&limit=7")).await;
    assert_eq!(points(&capped["series"][0]).len(), 7);
    assert_eq!(capped["series"][0]["truncated"], true);
    let (_, capped_hold) = get(&app, &format!("{base}&step=1&fill=hold&limit=7")).await;
    assert_eq!(points(&capped_hold["series"][0]).len(), 7);
    assert_eq!(capped_hold["truncated"], true);
}

#[tokio::test]
async fn history_rejects_bad_requests() {
    let project = Tmp::new("bad");
    write_history(&project.0);
    let pool = memory_pool().await;
    let app = session_app(&pool, "alice", project_config(&project.0)).await;
    for uri in [
        "/history",
        "/history?tags=NOPE",
        "/history?tags=FV1001,NOPE",
        "/history?tags=FV1001&from=yesterday",
        "/history?tags=FV1001&from=200&to=100",
        "/history?tags=FV1001&mode=avg",
        "/history?tags=FV1001&step=0",
        "/history?tags=FV1001&step=10&mode=median",
        "/history?tags=FV1001&step=10&mode=max&fill=hold",
        "/history?tags=FV1001&fill=sideways",
        "/history?tags=FV1001&source=cloud",
        "/history?tags=FV1001&limit=0",
    ] {
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert_eq!(body["error"]["code"], "bad_request");
    }

    // Explicit vendor without a project: a clear 404, not an empty answer.
    let bare = session_app(&pool, "alice", HmiConfig::default()).await;
    let (status, _) = get(&bare, "/history?tags=FV1001&source=vendor").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn history_needs_the_view_capability() {
    let pool = memory_pool().await;
    let nothing = app_with(
        &pool,
        HmiConfig::default(),
        FixedPrincipal::session("nobody", &[]),
        synthetic_registry(),
    )
    .await;
    for uri in ["/history?tags=FV1001", "/events", "/trends/groups"] {
        let (status, _) = get(&nothing, uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
}

// ---------------------------------------------------------------------------------------
// /history, own SQLite source
// ---------------------------------------------------------------------------------------

async fn insert_snet(pool: &SqlitePool, index: u16, epoch: i64, raw: u32, qs: Option<u16>) {
    sqlx::query(
        "insert into snet_point_history (connector_id, station, packed_index, sample_bucket, observed_at, observed_epoch, raw_value, quality_raw, sender) \
         values ('cs1', 0, ?1, ?2, '', ?2, ?3, ?4, 's')",
    )
    .bind(index)
    .bind(epoch)
    .bind(raw)
    .bind(qs)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn snet_history_decodes_raw_words_and_aggregates() {
    let pool = memory_pool().await;
    snet_store::migrate(&pool).await.unwrap();
    // FV1001 (0:10) is a float point, P1001_Y (0:11) an integer one; 10 s samples.
    for (i, value) in [1.5_f32, 2.5, 3.5, 4.5].into_iter().enumerate() {
        insert_snet(&pool, 10, B + 10 * i as i64, value.to_bits(), Some(4)).await;
    }
    for (i, value) in [0_i32, 1, 1, -2].into_iter().enumerate() {
        insert_snet(&pool, 11, B + 10 * i as i64, value as u32, None).await;
    }
    // No project: `snet` is the only possible source and the default.
    let app = session_app(&pool, "alice", HmiConfig::default()).await;
    let base = format!("/history?tags=FV1001,P1001_Y&from={B}&to={}", B + 100);
    let (status, body) = get(&app, &base).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "snet");
    assert_eq!(
        points(&body["series"][0]),
        vec![(B, 1.5), (B + 10, 2.5), (B + 20, 3.5), (B + 30, 4.5)]
    );
    assert_eq!(body["series"][0]["points"][0][2], 4);
    assert_eq!(body["series"][0]["unit"], "%");
    assert_eq!(
        points(&body["series"][1]),
        vec![(B, 0.0), (B + 10, 1.0), (B + 20, 1.0), (B + 30, -2.0)]
    );
    assert_eq!(body["series"][1]["points"][0][2], Value::Null);

    let (_, capped) = get(&app, &format!("{base}&limit=3&source=snet")).await;
    assert_eq!(capped["series"][0]["count"], 3);
    assert_eq!(capped["truncated"], true);

    // Statistics over 20 s intervals.
    let (_, avg) = get(&app, &format!("{base}&step=20&mode=avg")).await;
    assert_eq!(points(&avg["series"][0]), vec![(B, 2.0), (B + 20, 4.0)]);
    let (_, max) = get(&app, &format!("{base}&step=20&mode=max")).await;
    assert_eq!(
        points(&max["series"][0]),
        vec![(B + 10, 2.5), (B + 30, 4.5)]
    );
    // Grid: 5 s steps hold the last 10 s sample, never past the last stored sample.
    let (_, grid) = get(&app, &format!("{base}&step=5")).await;
    assert_eq!(points(&grid["series"][0]).len(), 7);
    assert_eq!(points(&grid["series"][0])[1], (B + 5, 1.5));
    let (_, empty) = get(
        &app,
        &format!("/history?tags=TI1001&from={B}&to={}", B + 100),
    )
    .await;
    assert!(points(&empty["series"][0]).is_empty());
    assert!(warnings(&empty).contains("no snet history"));
}

#[tokio::test]
async fn snet_source_survives_a_database_without_history_tables() {
    let pool = memory_pool().await;
    let app = session_app(&pool, "alice", HmiConfig::default()).await;
    let (status, body) = get(
        &app,
        &format!("/history?tags=FV1001&from={B}&to={}", B + 10),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(warnings(&body).contains("do not exist"));
}

// ---------------------------------------------------------------------------------------
// /trends/groups
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn trend_groups_belong_to_their_owner() {
    let pool = memory_pool().await;
    let alice = session_app(&pool, "alice", HmiConfig::default()).await;
    let bob = session_app(&pool, "bob", HmiConfig::default()).await;

    let (status, created) = call(
        &alice,
        Method::POST,
        "/trends/groups",
        Some(json!({
            "name": "Feed",
            "pens": [
                {"tag": "fv1001", "color": "#1f77b4", "min": 0, "max": 100},
                {"tag": "TI1001.AV"}
            ],
            "span_seconds": 3600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_i64().unwrap();
    assert_eq!(created["owner"], "alice");
    assert_eq!(created["mine"], true);
    assert_eq!(created["shared"], false);
    assert_eq!(created["span_seconds"], 3600);
    assert_eq!(created["pens"][0]["tag"], "FV1001", "registry spelling");
    assert_eq!(created["pens"][0]["color"], "#1f77b4");
    assert_eq!(created["pens"][1]["tag"], "TI1001");

    // Private: invisible to bob, and bob cannot touch it (404, not 403: it is not his to know).
    let (_, bobs) = get(&bob, "/trends/groups").await;
    assert!(bobs["groups"].as_array().unwrap().is_empty());
    let (status, _) = call(
        &bob,
        Method::PUT,
        &format!("/trends/groups/{id}"),
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&bob, Method::DELETE, &format!("/trends/groups/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Duplicate name (case-insensitive) for the same owner; another owner may reuse it.
    let (status, _) = call(
        &alice,
        Method::POST,
        "/trends/groups",
        Some(json!({"name": "feed", "pens": [{"tag": "TI1001"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(
        &bob,
        Method::POST,
        "/trends/groups",
        Some(json!({"name": "Feed", "pens": [{"tag": "TI1001"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Share it: everyone sees it, only alice edits it.
    let (status, shared) = call(
        &alice,
        Method::PUT,
        &format!("/trends/groups/{id}"),
        Some(json!({"shared": true, "name": "Feed v2"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{shared}");
    assert_eq!(shared["shared"], true);
    assert_eq!(shared["name"], "Feed v2");
    assert_eq!(shared["pens"].as_array().unwrap().len(), 2, "pens kept");
    let (_, bobs) = get(&bob, "/trends/groups").await;
    let names: Vec<_> = bobs["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["name"].as_str().unwrap().to_owned(),
                g["mine"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        names,
        vec![("Feed".to_owned(), true), ("Feed v2".to_owned(), false)]
    );
    let (status, _) = call(
        &bob,
        Method::PUT,
        &format!("/trends/groups/{id}"),
        Some(json!({"name": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&bob, Method::DELETE, &format!("/trends/groups/{id}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Edit pens and clear the span.
    let (_, edited) = call(
        &alice,
        Method::PUT,
        &format!("/trends/groups/{id}"),
        Some(json!({"pens": [{"tag": "P1001_Y"}], "span_seconds": 0})),
    )
    .await;
    assert_eq!(edited["pens"].as_array().unwrap().len(), 1);
    assert_eq!(edited["span_seconds"], Value::Null);

    // Delete.
    let (status, gone) = call(
        &alice,
        Method::DELETE,
        &format!("/trends/groups/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(gone["deleted"], id);
    let (status, _) = call(
        &alice,
        Method::DELETE,
        &format!("/trends/groups/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn trend_group_validation_and_non_session_callers() {
    let pool = memory_pool().await;
    let alice = session_app(&pool, "alice", HmiConfig::default()).await;
    for body in [
        json!({"pens": [{"tag": "FV1001"}]}),
        json!({"name": "  ", "pens": [{"tag": "FV1001"}]}),
        json!({"name": "a"}),
        json!({"name": "a", "pens": []}),
        json!({"name": "a", "pens": [{"tag": "MISSING"}]}),
        json!({"name": "a", "pens": [{"tag": "FV1001"}, {"tag": "fv1001"}]}),
        json!({"name": "a", "pens": [{"tag": "FV1001", "color": "blue"}]}),
        json!({"name": "a", "pens": [{"tag": "FV1001", "min": 5, "max": 1}]}),
        json!({"name": "a", "pens": [{"tag": "FV1001"}], "span_seconds": -5}),
    ] {
        let (status, response) =
            call(&alice, Method::POST, "/trends/groups", Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {response}");
    }
    let (_, nothing) = get(&alice, "/trends/groups").await;
    assert!(nothing["groups"].as_array().unwrap().is_empty());

    // A read-token viewer sees shared groups but cannot create or own any.
    let (_, shared) = call(
        &alice,
        Method::POST,
        "/trends/groups",
        Some(json!({"name": "Shared", "shared": true, "pens": [{"tag": "FV1001"}]})),
    )
    .await;
    call(
        &alice,
        Method::POST,
        "/trends/groups",
        Some(json!({"name": "Mine", "pens": [{"tag": "FV1001"}]})),
    )
    .await;
    let viewer = app_with(
        &pool,
        HmiConfig::default(),
        principal("alice", PrincipalSource::ReadToken, &[Capability::View]),
        synthetic_registry(),
    )
    .await;
    let (_, seen) = get(&viewer, "/trends/groups").await;
    let seen = seen["groups"].as_array().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["name"], "Shared");
    assert_eq!(
        seen[0]["mine"], false,
        "a token never owns, even under the same name"
    );
    let (status, _) = call(
        &viewer,
        Method::POST,
        "/trends/groups",
        Some(json!({"name": "X", "pens": [{"tag": "FV1001"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let id = shared["id"].as_i64().unwrap();
    let (status, _) = call(
        &viewer,
        Method::DELETE,
        &format!("/trends/groups/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------------------
// /events
// ---------------------------------------------------------------------------------------

fn event_times(body: &Value) -> Vec<i64> {
    body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["unix"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn vendor_events_filter_sort_and_dedupe() {
    let project = Tmp::new("events");
    write_events(&project.0);
    let pool = memory_pool().await;
    let app = session_app(&pool, "alice", project_config(&project.0)).await;

    let (status, all) = get(&app, "/events").await;
    assert_eq!(status, StatusCode::OK, "{all}");
    // 3 operations + 2 distinct system events, oldest first; the repeated SY record is dropped.
    assert_eq!(
        event_times(&all),
        vec![B + 10, B + 15, B + 20, B + 25, B + 30]
    );
    assert_eq!(all["total"], 5);
    assert_eq!(all["truncated"], false);
    assert!(warnings(&all).contains("repeated"));
    assert!(warnings(&all).contains("system_dir"));
    let first = &all["events"][0];
    assert_eq!(first["kind"], "op");
    assert_eq!(first["time"], "2027-01-15T08:00:10.250Z");
    assert_eq!(first["node"], "3.239");
    assert_eq!(first["code"], "0.4.7");
    assert_eq!(first["event"], "0/4/7", "no names without system_dir");
    assert_eq!(first["text"], "user Admin logout");
    assert_eq!(first["target"], 1);
    assert_eq!(first["clock_unsynced"], false);
    let sys = &all["events"][1];
    assert_eq!(sys["kind"], "sys");
    assert_eq!(sys["node"], "0.4");
    assert_eq!(sys["code"], "0x81C10605");
    assert_eq!(sys["event"], "1-6-5 alarm");
    assert_eq!(sys["millis"], 500);

    let (_, ops) = get(&app, "/events?kind=op").await;
    assert_eq!(event_times(&ops), vec![B + 10, B + 20, B + 30]);
    let (_, sys) = get(&app, "/events?kind=sys").await;
    assert_eq!(event_times(&sys), vec![B + 15, B + 25]);
    let (_, window) = get(&app, &format!("/events?from={}&to={}", B + 15, B + 25)).await;
    assert_eq!(event_times(&window), vec![B + 15, B + 20, B + 25]);
    let (_, grep) = get(&app, "/events?kind=op&grep=BOB").await;
    assert_eq!(event_times(&grep), vec![B + 20]);
    // Capped: the newest rows survive.
    let (_, capped) = get(&app, "/events?limit=2").await;
    assert_eq!(event_times(&capped), vec![B + 25, B + 30]);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["total"], 5);

    for uri in [
        "/events?kind=audit",
        "/events?from=x",
        "/events?from=9&to=1",
        "/events?limit=0",
    ] {
        let (status, _) = get(&app, uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
    }

    // The listing is cached, a changed file is re-read.
    let sys_dir = project.0.join("Event").join("7");
    let extra = [sys_record(B as u32 + 99, 0x8141_0501)];
    std::fs::write(sys_dir.join("SY_1.dat"), event_file(0x1C, &extra)).unwrap();
    let (_, again) = get(&app, "/events?kind=sys&limit=1").await;
    assert_eq!(event_times(&again).len(), 1);
}

#[tokio::test]
async fn vendor_event_names_come_from_the_system_folder() {
    let project = Tmp::new("names");
    write_events(&project.0);
    let install = Tmp::new("install");
    let system = install.0.join("System");
    std::fs::create_dir_all(&system).unwrap();
    std::fs::create_dir_all(install.0.join("Language").join("0")).unwrap();
    std::fs::write(
        system.join("InfoEvent_0.ini"),
        "[Type_0]\nName=Manager\n[SubType_0_4]\nSubName=User\n",
    )
    .unwrap();
    std::fs::write(
        system.join("InfoEventEx_0.ini"),
        "[SubSubType_0_4_6]\nSubSubName=Login\n",
    )
    .unwrap();
    std::fs::write(
        install.0.join("Language").join("0").join("7.ini"),
        "[SysEvent_Type1]\nSysEvent_Type1_1=Module\n[SysEvent_State]\nSysEvent_State1=Alarm\n",
    )
    .unwrap();
    let pool = memory_pool().await;
    let app = session_app(
        &pool,
        "alice",
        HmiConfig {
            system_dir: Some(system),
            ..project_config(&project.0)
        },
    )
    .await;
    let (status, ops) = get(&app, "/events?kind=op&grep=login").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ops["events"][0]["event"], "Manager/User/Login");
    assert!(!warnings(&ops).contains("system_dir"));
    let (_, sys) = get(&app, "/events?kind=sys").await;
    assert_eq!(sys["events"][0]["event"], "Module-Alarm");
    assert_eq!(
        sys["events"][1]["event"], "Module",
        "no alarm/recover state"
    );
}

#[tokio::test]
async fn events_without_project_or_event_folder() {
    let pool = memory_pool().await;
    let bare = session_app(&pool, "alice", HmiConfig::default()).await;
    let (status, _) = get(&bare, "/events").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let project = Tmp::new("noevents");
    let app = session_app(&pool, "alice", project_config(&project.0)).await;
    let (status, body) = get(&app, "/events").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);
    assert!(warnings(&body).contains("no Event folder"));

    // A damaged file is skipped with a warning.
    let dir = project.0.join("Event").join("0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("OP_0.dat"), b"garbage").unwrap();
    let (_, body) = get(&app, "/events?kind=op").await;
    assert_eq!(body["total"], 0);
    assert!(warnings(&body).contains("OP_0.dat skipped"));
}

// ---------------------------------------------------------------------------------------
// Real local project (never committed data): SNET_HMI_TEST_PROJECT=<project folder>
// ---------------------------------------------------------------------------------------

#[tokio::test]
#[ignore = "needs SNET_HMI_TEST_PROJECT=<local project folder>"]
async fn real_project_history_and_events() {
    use snet_hmi::core::{Tag, TagId, TagRegistry, ValueKind};
    use snet_protocol::history::{load_hdb_series, locate_hdb, read_hdb_config};
    use std::time::Instant;

    let Some(project) = std::env::var_os("SNET_HMI_TEST_PROJECT").map(PathBuf::from) else {
        eprintln!("SNET_HMI_TEST_PROJECT not set, skipping");
        return;
    };
    // Registry straight from the point table (the tags module is not needed here).
    let catalog = snet_protocol::parse_project_directory(&project, None).expect("point table");
    let registry = TagRegistry::new(
        catalog
            .points
            .iter()
            .map(|p| Tag {
                id: TagId {
                    station: p.station,
                    index: p.packed_index,
                },
                name: p.tag.clone(),
                comment: p.comment.clone(),
                unit: p.unit.clone(),
                kind: ValueKind::Float,
                range: p
                    .engineering_low
                    .zip(p.engineering_high)
                    .map(|(l, h)| (f64::from(l), f64::from(h))),
                io: None,
                group: None,
                info_id: p.info_id,
                alarm: None,
            })
            .collect(),
    );
    let location = locate_hdb(&project, None).expect("history folder");
    let config = read_hdb_config(location.config.as_ref().expect("hdb.cfg")).expect("hdb.cfg");
    let newest = location.files.last().expect("a day file");
    let (first, last) = snet_protocol::history::read_hdb_times(newest).unwrap();
    println!(
        "history: {} day files, newest {first}..{last}, {} configured points",
        location.files.len(),
        config.points.len()
    );
    // The first few configured points that have a tag name.
    let tags: Vec<String> = config
        .points
        .iter()
        .filter_map(|p| {
            registry.get(TagId {
                station: p.station,
                index: p.packed_index,
            })
        })
        .map(|t| t.name.clone())
        .take(5)
        .collect();
    assert!(!tags.is_empty(), "no configured point has a tag");

    let pool = memory_pool().await;
    let app = app_with(
        &pool,
        project_config(&project),
        FixedPrincipal::session("local", &[Capability::View]),
        registry.clone(),
    )
    .await;
    let list = tags.join(",");
    let (from, to) = (last - 3600, last);
    let started = Instant::now();
    let (status, raw) = get(&app, &format!("/history?tags={list}&from={from}&to={to}")).await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    println!(
        "raw 1 h, {} tags: {} ms",
        tags.len(),
        started.elapsed().as_millis()
    );
    assert_eq!(raw["source"], "vendor");
    let mut total = 0;
    for (series, tag) in raw["series"].as_array().unwrap().iter().zip(&tags) {
        let n = series["count"].as_u64().unwrap();
        total += n;
        println!(
            "  {tag}: {n} change points, period {:?}",
            series["period_seconds"]
        );
        // Cross-check against the protocol reader.
        let t = registry.by_name(tag).unwrap();
        let key = (t.id.station, t.id.index);
        let load = load_hdb_series(&location.files, Some(&[key]), Some(from), Some(to));
        let direct = load.series.get(&key).map_or(0, |s| {
            s.samples
                .iter()
                .filter(|x| x.time >= from && x.time <= to)
                .count()
        });
        assert_eq!(n as usize, direct.min(50_000), "{tag}");
    }
    assert!(total > 0, "no samples in the last hour of the newest file");

    let started = Instant::now();
    let (_, grid) = get(
        &app,
        &format!("/history?tags={list}&from={from}&to={to}&step=60"),
    )
    .await;
    println!(
        "grid 60 s: {} ms, rows {:?}",
        started.elapsed().as_millis(),
        grid["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["count"].as_u64().unwrap())
            .collect::<Vec<_>>()
    );
    let started = Instant::now();
    let (_, avg) = get(
        &app,
        &format!("/history?tags={list}&from={from}&to={to}&step=300&mode=avg"),
    )
    .await;
    println!(
        "avg 300 s: {} ms, rows {:?}",
        started.elapsed().as_millis(),
        avg["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["count"].as_u64().unwrap())
            .collect::<Vec<_>>()
    );
    let day_from = first;
    let started = Instant::now();
    let (_, day) = get(
        &app,
        &format!("/history?tags={list}&from={day_from}&to={last}"),
    )
    .await;
    println!(
        "whole newest day: {} ms, truncated {}",
        started.elapsed().as_millis(),
        day["truncated"]
    );

    let started = Instant::now();
    let (status, events) = get(&app, "/events?limit=5").await;
    assert_eq!(status, StatusCode::OK, "{events}");
    println!(
        "events: total {} in {} ms (first run, parses every file), warnings {}",
        events["total"],
        started.elapsed().as_millis(),
        events["warnings"]
    );
    let started = Instant::now();
    let (_, again) = get(&app, "/events?limit=5").await;
    println!(
        "events again (cached): {} ms",
        started.elapsed().as_millis()
    );
    assert_eq!(again["total"], events["total"]);
}
