//! HTTP-level guarantees of the read-only console: authentication, filtering and
//! the absence of any write route.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use snet_store::{
    migrate, persist_snet_controller_status, persist_snet_io_block, persist_snet_io_comm,
    SnetIoCommRecorder,
};
use snet_web::{build_router, ServerState};
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use tower::ServiceExt;

const TOKEN: &str = "test-read-token";

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("open in-memory database");
    migrate(&pool).await.expect("migrate");
    pool
}

fn state(pool: SqlitePool, token: Option<&str>) -> ServerState {
    ServerState::new(pool).with_read_token(token.map(str::to_owned))
}

async fn send(
    router: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .expect("router response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Persist one synthetic scan frame: two AO boards in slots 0 and 1.
async fn seed_io(pool: &SqlitePool) {
    let ao = &snet_protocol::synthetic::demo_modules()[2];
    let bytes = snet_protocol::synthetic::io_scan_datagram(0, 3, ao, ao);
    let frame = snet_protocol::SnetFrame::parse(&bytes).expect("frame");
    let block = snet_protocol::parse_io_frame(&frame, Some(&snet_protocol::PureRustBlackBox))
        .expect("decode")
        .expect("io block");
    persist_snet_io_block(
        pool,
        "io-test",
        "recorded",
        chrono::Utc::now(),
        15,
        60,
        &block,
    )
    .await
    .expect("persist io block");
}

#[tokio::test]
async fn every_data_route_requires_the_read_token() {
    let pool = pool().await;
    let router = build_router(state(pool.clone(), Some(TOKEN)));

    for uri in [
        "/api/snet/projects",
        "/api/snet/points",
        "/api/snet/snapshots",
        "/api/snet/io/snapshots",
        "/api/snet/io/modules",
        "/api/snet/io/activity",
        "/api/snet/io/comm",
        "/api/snet/controllers",
        "/api/snet/io/labels",
    ] {
        let (status, _) = send(&router, "GET", uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} without token");
        let (status, _) = send(&router, "GET", uri, Some("wrong")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} wrong token");
        let (status, _) = send(&router, "GET", uri, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::OK, "{uri} with token");
    }

    pool.close().await;
}

#[tokio::test]
async fn no_frontend_assets_or_redirects() {
    let pool = pool().await;
    let router = build_router(state(pool.clone(), Some(TOKEN)));
    for uri in [
        "/",
        "/ui",
        "/ui/",
        "/ui/app.js",
        "/ui/app.css",
        "/ui/vendor/uPlot.iife.min.js",
        "/ui/vendor/uPlot.min.css",
        "/write/",
    ] {
        for token in [None, Some(TOKEN)] {
            let (status, _) = send(&router, "GET", uri, token).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
    }
    pool.close().await;
}

#[tokio::test]
async fn no_route_accepts_a_write_verb() {
    let pool = pool().await;
    let router = build_router(state(pool.clone(), None));
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        for uri in [
            "/api/snet/io/snapshots",
            "/api/snet/controllers",
            "/api/snet/projects",
        ] {
            let (status, _) = send(&router, method, uri, None).await;
            assert!(
                status == StatusCode::METHOD_NOT_ALLOWED || status == StatusCode::NOT_FOUND,
                "{method} {uri} unexpectedly returned {status}"
            );
        }
    }
    pool.close().await;
}

#[tokio::test]
async fn io_snapshots_are_filterable_without_an_engineering_project() {
    let pool = pool().await;
    seed_io(&pool).await;
    let router = build_router(state(pool.clone(), None));

    let (status, body) = send(
        &router,
        "GET",
        "/api/snet/io/snapshots?connector_id=io-test&station=0&module_index=0&fresh_only=true",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
    assert!(!rows.is_empty());
    assert!(rows
        .iter()
        .all(|row| row["connector_id"] == "io-test" && row["sample"]["kind"] == "ao"));

    let (status, body) = send(
        &router,
        "GET",
        "/api/snet/io/snapshots?connector_id=io-test&channel=99",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "[]");

    let (status, body) = send(&router, "GET", "/api/snet/io/modules?module_index=0", None).await;
    assert_eq!(status, StatusCode::OK);
    let modules: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
    assert!(modules.iter().all(|row| row["module"]["module_index"] == 0));

    let (status, body) = send(
        &router,
        "GET",
        "/api/snet/io/activity?connector_id=io-test",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let activity: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
    assert!(activity.iter().all(|row| row["connector_id"] == "io-test"));
    pool.close().await;
}

#[tokio::test]
async fn controller_and_comm_snapshots_are_served_read_only() {
    let pool = pool().await;
    let header = snet_protocol::SnetHeader {
        project_id_low: 1,
        reserved_04: 0,
        payload_len: 192,
        raw_type: 1,
        subtype1: 1,
        subtype2: 0,
        reserved_0f: 0,
        station: 9,
        field_11: 0,
        reserved_15: 0,
        version: 3,
    };
    let body = vec![0u8; 192];
    let status = snet_protocol::parse_controller_payload(&header, &body).expect("controller");
    persist_snet_controller_status(&pool, "io", "recorded", chrono::Utc::now(), 15, &status)
        .await
        .expect("persist controller");

    let mut counters = vec![[0u32; 4]; 64];
    counters[0] = [10, 10, 0, 1];
    let comm = snet_protocol::IoCommBlock {
        station: 9,
        counters,
    };
    let mut recorder = SnetIoCommRecorder::default();
    let baseline = recorder.baseline("io", chrono::Utc::now(), &comm);
    persist_snet_io_comm(
        &pool,
        "io",
        "recorded",
        chrono::Utc::now(),
        15,
        &comm,
        baseline.as_ref(),
    )
    .await
    .expect("persist comm");

    let router = build_router(state(pool.clone(), None));
    for uri in [
        "/api/snet/controllers?station=9",
        "/api/snet/io/comm?connector_id=io",
    ] {
        let (status, body) = send(&router, "GET", uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert!(body.starts_with('['), "{uri} returned {body}");
        assert_ne!(body, "[]", "{uri} should see the seeded row");
    }
    pool.close().await;
}

#[tokio::test]
async fn labels_are_served_from_configuration() {
    use snet_web::{IoChannelLabel, IoModuleLabels};
    let pool = pool().await;
    let labels = vec![IoModuleLabels {
        station: 0,
        module: 3,
        model: Some("UW5214".into()),
        signal: Some("AI Pt100热电阻".into()),
        channels: vec![
            IoChannelLabel {
                tag: Some("TAG0501".into()),
                name: Some("示例出口温度".into()),
            },
            IoChannelLabel::default(),
        ],
    }];
    let router = build_router(state(pool.clone(), None).with_io_labels(labels));
    let (status, body) = send(&router, "GET", "/api/snet/io/labels", None).await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value[0]["model"], "UW5214");
    assert_eq!(value[0]["channels"][0]["tag"], "TAG0501");
    assert!(value[0]["channels"][1].get("tag").is_none());
    pool.close().await;
}

#[tokio::test]
async fn serving_a_lan_address_without_a_token_is_refused() {
    let pool = pool().await;
    let (_shutdown_sender, shutdown) = tokio::sync::watch::channel(false);
    let error = snet_web::serve(state(pool.clone(), None), "0.0.0.0:0", shutdown)
        .await
        .expect_err("must refuse");
    assert!(error.to_string().contains("SNET_READ_TOKEN"));
    pool.close().await;
}
