//! `/pictures/*` over HTTP: auth, ETag / If-None-Match, state query parameters, resolve.

#[path = "pictures_support.rs"]
mod support;

use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, Response, StatusCode},
    Router,
};
use serde_json::{json, Value};
use snet_hmi::{
    core::Capability,
    testing::{memory_pool, synthetic_registry, FixedPrincipal},
    HmiConfig, HmiState,
};
use std::sync::Arc;
use support::*;
use tower::ServiceExt;

async fn app(project: Option<&TempProject>, capabilities: &[Capability]) -> Router {
    let config = HmiConfig {
        project: project.map(|p| p.root.clone()),
        authenticator_override: Some(Arc::new(FixedPrincipal::session("tester", capabilities))),
        ..HmiConfig::default()
    };
    let state =
        HmiState::start_with_registry(config, memory_pool().await, synthetic_registry(), None)
            .await
            .expect("state");
    snet_hmi::router(state)
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, header::HeaderMap, Vec<u8>) {
    let response: Response<Body> = app.clone().oneshot(request).await.expect("response");
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.expect("body").to_vec();
    (parts.status, parts.headers, bytes)
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn json_of(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| panic!("not json: {}", String::from_utf8_lossy(bytes)))
}

#[tokio::test]
async fn list_and_model_with_etag() {
    let project = build_project();
    let app = app(Some(&project), &[Capability::View]).await;

    let (status, _, body) = call(&app, get("/pictures")).await;
    assert_eq!(status, StatusCode::OK);
    let list = json_of(&body);
    assert_eq!(list["startup"], "Main");
    assert_eq!(list["pictures"].as_array().unwrap().len(), 3);

    let (status, headers, body) = call(&app, get("/pictures/Main")).await;
    assert_eq!(status, StatusCode::OK);
    let etag = headers
        .get(header::ETAG)
        .expect("etag")
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");
    let model = json_of(&body);
    assert_eq!(model["name"], "Main");
    assert_eq!(model["etag"], etag.as_str());

    // Revalidation: same ETag -> 304 without a body; a stale one -> 200; weak form accepted.
    for (value, expected) in [
        (etag.clone(), StatusCode::NOT_MODIFIED),
        (format!("W/{etag}"), StatusCode::NOT_MODIFIED),
        (format!("\"nope\", {etag}"), StatusCode::NOT_MODIFIED),
        ("*".to_owned(), StatusCode::NOT_MODIFIED),
        ("\"nope\"".to_owned(), StatusCode::OK),
    ] {
        let request = Request::builder()
            .uri("/pictures/Main")
            .header(header::IF_NONE_MATCH, &value)
            .body(Body::empty())
            .unwrap();
        let (status, headers, body) = call(&app, request).await;
        assert_eq!(status, expected, "If-None-Match: {value}");
        assert_eq!(headers[header::ETAG], etag.as_str());
        assert_eq!(body.is_empty(), expected == StatusCode::NOT_MODIFIED);
    }

    let (status, _, body) = call(&app, get("/pictures/Missing")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json_of(&body)["error"]["code"], "not_found");
}

#[tokio::test]
async fn state_query_parameters() {
    let project = build_project();
    let app = app(Some(&project), &[Capability::View]).await;

    let (status, _, body) = call(&app, get("/pictures/Main/state?lang=en")).await;
    assert_eq!(status, StatusCode::OK);
    let state = json_of(&body);
    assert_eq!(state["picture"], "Main");
    assert_eq!(state["values"]["11/7:100"], "Level");
    // No live values in this state (the live module is not wired in tests): unavailable.
    assert!(state["values"]["10/7:24"]["unavailable"].is_string());
    assert_eq!(state["stale_tags"], json!([]));

    // `point` overrides any item, repeatable, percent-encoded.
    let (_, _, body) = call(
        &app,
        get("/pictures/Main/state?lang=cn&point=FV1001.AV%3D40&point=P1001_Y%3D0"),
    )
    .await;
    let state = json_of(&body);
    assert_eq!(state["values"]["11/7:100"], "液位");
    assert_eq!(state["values"]["10/7:24"], 40);
    assert_eq!(state["values"]["52/7:28"], 1);

    let (status, _, _) = call(&app, get("/pictures/Main/state?lang=fr")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = call(&app, get("/pictures/Main/state?point=X.AV%3Dabc")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

fn post(uri: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

#[tokio::test]
async fn resolve_over_http() {
    let project = build_project();
    let app = app(Some(&project), &[Capability::View]).await;

    let (status, _, body) = call(
        &app,
        post(
            "/pictures/Main/objects/40/resolve",
            r#"{"event": "left_down"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = json_of(&body);
    assert_eq!(result["drafts"][0]["op"]["operation"], "pulse");
    assert_eq!(result["drafts"][0]["op"]["pulse_ms"], 2000);

    let (status, _, _) = call(&app, post("/pictures/Main/objects/40/resolve", "not json")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = call(&app, post("/pictures/Main/objects/40/resolve", "{}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = call(
        &app,
        post("/pictures/Main/objects/9999/resolve", r#"{"event": 1}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn needs_the_view_capability() {
    let project = build_project();
    let app = app(Some(&project), &[Capability::AlarmAck]).await;
    for request in [
        get("/pictures"),
        get("/pictures/Main"),
        get("/pictures/Main/state"),
        post("/pictures/Main/objects/40/resolve", r#"{"event": 1}"#),
    ] {
        let (status, _, body) = call(&app, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(json_of(&body)["error"]["code"], "forbidden");
    }
}

#[tokio::test]
async fn without_a_project_the_list_is_empty() {
    let app = app(None, &[Capability::View]).await;
    let (status, _, body) = call(&app, get("/pictures")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_of(&body)["pictures"], json!([]));
    let (status, _, _) = call(&app, get("/pictures/Main")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn engineering_picture_catalog_contains_the_startup_picture() {
    let project = build_project();
    let app = app(Some(&project), &[Capability::Engineering]).await;
    let (status, _, body) = call(&app, get("/engineering/pictures")).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let list = json_of(&body);
    assert_eq!(list["snapshot"]["startup"], "Main");
    assert_eq!(list["pic_count"], 3);
}
