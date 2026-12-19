//! `/alarms/*` HTTP routes. Reads need `view`; every change needs a user session plus the
//! matching capability and is audited by the engine.

use super::{AckResult, ActiveFilter, AlarmEngine, HistoryQuery};
use crate::core::{ApiError, Capability, Principal};
use crate::HmiState;
use axum::{
    extract::{Path, Query, State},
    routing::{get, post},
    Json, Router,
};
use chrono::DateTime;
use serde::Deserialize;
use serde_json::{json, Value};

pub fn routes() -> Router<HmiState> {
    Router::new()
        .route("/alarms/active", get(active))
        .route("/alarms/history", get(history))
        .route("/alarms/config", get(config))
        .route("/alarms/status", get(status))
        .route("/alarms/states", get(states))
        .route("/alarms/ack", post(ack_many))
        .route("/alarms/{id}/ack", post(ack_one))
        .route("/alarms/shelve", post(shelve))
        .route("/alarms/unshelve", post(unshelve))
        .route("/alarms/suppress", post(suppress))
        .route("/alarms/unsuppress", post(unsuppress))
        .route("/alarms/out-of-service", post(out_of_service))
        .route("/alarms/in-service", post(in_service))
}

fn engine(state: &HmiState) -> &AlarmEngine {
    state.alarms().as_ref()
}

fn view_only(principal: &Principal) -> Result<(), ApiError> {
    principal.require(Capability::View)
}

fn acting(principal: &Principal, capability: Capability) -> Result<(), ApiError> {
    principal.require_session()?;
    principal.require(capability)
}

// ---- reads ---------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct ActiveQuery {
    tag: Option<String>,
    status: Option<String>,
    /// `true` also lists alarms hidden by a shelve.
    #[serde(default)]
    include_shelved: bool,
}

async fn active(
    State(state): State<HmiState>,
    principal: Principal,
    Query(query): Query<ActiveQuery>,
) -> Result<Json<Value>, ApiError> {
    view_only(&principal)?;
    if let Some(status) = &query.status {
        if ![
            "active_unacknowledged",
            "active_acknowledged",
            "returned_unacknowledged",
            "shelved",
        ]
        .contains(&status.as_str())
        {
            return Err(ApiError::bad_request(format!("unknown status {status}")));
        }
    }
    let filter = ActiveFilter {
        include_shelved: query.include_shelved,
        tag: query.tag,
        status: query.status,
    };
    Ok(Json(engine(&state).active(&filter).await))
}

#[derive(Deserialize, Default)]
struct HistoryParams {
    /// RFC 3339, or unix seconds / milliseconds.
    from: Option<String>,
    to: Option<String>,
    tag: Option<String>,
    action: Option<String>,
    limit: Option<i64>,
}

/// RFC 3339, or a bare integer: below 1e11 unix seconds, otherwise milliseconds.
fn parse_time(text: &str) -> Result<i64, ApiError> {
    let text = text.trim();
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Ok(at.timestamp_millis());
    }
    match text.parse::<i64>() {
        Ok(number) if number.abs() < 100_000_000_000 => Ok(number * 1000),
        Ok(number) => Ok(number),
        Err(_) => Err(ApiError::bad_request(format!(
            "bad time {text:?}: use RFC 3339 or unix seconds"
        ))),
    }
}

async fn history(
    State(state): State<HmiState>,
    principal: Principal,
    Query(params): Query<HistoryParams>,
) -> Result<Json<Value>, ApiError> {
    view_only(&principal)?;
    let query = HistoryQuery {
        from_ms: params.from.as_deref().map(parse_time).transpose()?,
        to_ms: params.to.as_deref().map(parse_time).transpose()?,
        tag: params.tag.filter(|tag| !tag.trim().is_empty()),
        action: params.action.filter(|action| !action.trim().is_empty()),
        limit: params.limit.unwrap_or(500).clamp(1, 10_000),
    };
    Ok(Json(engine(&state).history(&query).await?))
}

#[derive(Deserialize, Default)]
struct ConfigParams {
    tag: Option<String>,
}

async fn config(
    State(state): State<HmiState>,
    principal: Principal,
    Query(params): Query<ConfigParams>,
) -> Result<Json<Value>, ApiError> {
    view_only(&principal)?;
    Ok(Json(engine(&state).config(params.tag.as_deref())?))
}

async fn status(
    State(state): State<HmiState>,
    principal: Principal,
) -> Result<Json<Value>, ApiError> {
    view_only(&principal)?;
    Ok(Json(engine(&state).status().await))
}

async fn states(
    State(state): State<HmiState>,
    principal: Principal,
) -> Result<Json<Value>, ApiError> {
    view_only(&principal)?;
    Ok(Json(engine(&state).tag_states().await))
}

// ---- acknowledge ---------------------------------------------------------------------------

async fn ack_one(
    State(state): State<HmiState>,
    principal: Principal,
    Path(id): Path<u64>,
) -> Result<Json<Value>, ApiError> {
    acting(&principal, Capability::AlarmAck)?;
    let (result, alarm) = engine(&state).ack(&principal.user, id).await?;
    Ok(Json(json!({
        "ok": true,
        "alarm_id": id,
        "result": match result {
            AckResult::Acknowledged => "acknowledged",
            AckResult::Cleared => "cleared",
        },
        "alarm": alarm,
    })))
}

#[derive(Deserialize)]
struct AckBody {
    ids: Vec<u64>,
}

async fn ack_many(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<AckBody>,
) -> Result<Json<Value>, ApiError> {
    acting(&principal, Capability::AlarmAck)?;
    if body.ids.is_empty() {
        return Err(ApiError::bad_request("ids must not be empty"));
    }
    if body.ids.len() > 1000 {
        return Err(ApiError::bad_request("at most 1000 ids per request"));
    }
    let mut result = engine(&state).ack_many(&principal.user, &body.ids).await?;
    result["ok"] = json!(true);
    Ok(Json(result))
}

// ---- shelve / suppress / out of service ----------------------------------------------------

#[derive(Deserialize)]
struct ShelveBody {
    tag: String,
    minutes: u32,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
struct TagBody {
    tag: String,
    #[serde(default)]
    reason: String,
}

async fn shelve(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<ShelveBody>,
) -> Result<Json<Value>, ApiError> {
    acting(&principal, Capability::AlarmShelve)?;
    let view = engine(&state)
        .shelve(&principal.user, &body.tag, body.minutes, &body.reason)
        .await?;
    Ok(Json(json!({"ok": true, "state": view})))
}

async fn unshelve(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<TagBody>,
) -> Result<Json<Value>, ApiError> {
    acting(&principal, Capability::AlarmShelve)?;
    let view = engine(&state)
        .unshelve(&principal.user, &body.tag, &body.reason)
        .await?;
    Ok(Json(json!({"ok": true, "state": view})))
}

async fn suppress(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<TagBody>,
) -> Result<Json<Value>, ApiError> {
    acting(&principal, Capability::AlarmSuppress)?;
    let view = engine(&state)
        .suppress(&principal.user, &body.tag, &body.reason)
        .await?;
    Ok(Json(json!({"ok": true, "state": view})))
}

async fn unsuppress(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<TagBody>,
) -> Result<Json<Value>, ApiError> {
    acting(&principal, Capability::AlarmSuppress)?;
    let view = engine(&state)
        .unsuppress(&principal.user, &body.tag, &body.reason)
        .await?;
    Ok(Json(json!({"ok": true, "state": view})))
}

async fn out_of_service(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<TagBody>,
) -> Result<Json<Value>, ApiError> {
    acting(&principal, Capability::AlarmSuppress)?;
    let view = engine(&state)
        .out_of_service(&principal.user, &body.tag, &body.reason)
        .await?;
    Ok(Json(json!({"ok": true, "state": view})))
}

async fn in_service(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<TagBody>,
) -> Result<Json<Value>, ApiError> {
    acting(&principal, Capability::AlarmSuppress)?;
    let view = engine(&state)
        .in_service(&principal.user, &body.tag, &body.reason)
        .await?;
    Ok(Json(json!({"ok": true, "state": view})))
}
