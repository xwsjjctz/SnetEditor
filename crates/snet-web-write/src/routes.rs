//! 写值 API。
//!
//! 令牌：写服务**不允许**无令牌运行，`SNET_WRITE_TOKEN` 必须设置。
//! 每个 `/api/write/*` 请求都要带 Bearer 令牌。

use crate::writer::{WriteError, WriteService};
use axum::{
    extract::{Request, State},
    http::{header::AUTHORIZATION, HeaderMap, StatusCode},
    middleware::{from_fn, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
pub struct WriteState {
    pub service: WriteService,
    pub token: Arc<String>,
    pub audit_path: PathBuf,
}

#[derive(Clone)]
struct ApiState {
    write: WriteState,
    pool: sqlx::SqlitePool,
}

/// 可写点 + 当前值（取自只读库里的最新快照）。
#[derive(Debug, Serialize)]
pub struct PointView {
    pub index: u16,
    pub tag: String,
    pub min: f32,
    pub max: f32,
    pub unit: String,
    pub value: Option<f32>,
    pub expected_milli_amps: Option<f32>,
    pub observed_at: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HoldBody {
    pub index: u16,
    pub value: f32,
    pub confirm: u16,
    /// 保持多少秒（1..3600）。
    pub seconds: u32,
}

#[derive(Debug, Deserialize)]
pub struct ReleaseBody {
    pub index: u16,
    pub confirm: u16,
}

#[derive(Debug, Deserialize)]
pub struct WriteBody {
    pub index: u16,
    pub value: f32,
    /// 必须等于 `index`：防误触的第二个信号。
    pub confirm: u16,
}

#[derive(Debug, Serialize)]
pub struct WriteResult {
    pub ok: bool,
    pub index: u16,
    pub value: f32,
    pub expected_milli_amps: f32,
    pub status: Option<u8>,
    pub conn_id: Option<u16>,
    pub seq: Option<u32>,
    pub error: Option<String>,
}

pub fn build_write_router(state: WriteState, pool: sqlx::SqlitePool) -> Router {
    let token = state.token.clone();
    Router::new()
        .route("/api/write/points", get(handle_points))
        .route("/api/write/value", post(handle_write))
        .route("/api/write/hold", post(handle_hold))
        .route("/api/write/release", post(handle_release))
        .route("/api/write/audit", get(handle_audit))
        .with_state(ApiState { write: state, pool })
        .layer(from_fn(move |request: Request, next: Next| {
            let token = token.clone();
            async move {
                if bearer(request.headers()) != Some(token.as_str()) {
                    tracing::warn!(path = %request.uri().path(), "rejected unauthenticated write request");
                    return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
                }
                next.run(request).await
            }
        }))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

async fn handle_points(State(state): State<ApiState>) -> impl IntoResponse {
    let mut points = Vec::new();
    for point in state.write.service.allowlist() {
        let snapshot = snet_store::list_snet_snapshots(
            &state.pool,
            &snet_store::SnetSnapshotQuery {
                connector_id: None,
                station: None,
                packed_index: Some(point.index),
                tag: None,
                fresh_only: false,
                limit: 1,
            },
        )
        .await
        .ok()
        .and_then(|rows| rows.into_iter().next());
        // 没有工程信息时 store 只保存 raw_value；AO 点按 float32 解释。
        let value = snapshot.as_ref().and_then(|row| {
            row.value
                .map(|value| value as f32)
                .or_else(|| row.raw_value.map(f32::from_bits))
        });
        points.push(PointView {
            index: point.index,
            tag: point.tag.clone(),
            min: point.min,
            max: point.max,
            unit: point.unit.clone(),
            value,
            expected_milli_amps: value.map(|value| point.milli_amps(value)),
            observed_at: snapshot.and_then(|row| row.value_updated_at),
        });
    }
    Json(serde_json::json!({
        "enabled": state.write.service.enabled(),
        "points": points,
    }))
}

async fn handle_write(State(state): State<ApiState>, Json(body): Json<WriteBody>) -> Response {
    if body.confirm != body.index {
        return (
            StatusCode::BAD_REQUEST,
            Json(WriteResult {
                ok: false,
                index: body.index,
                value: body.value,
                expected_milli_amps: 0.0,
                status: None,
                conn_id: None,
                seq: None,
                error: Some("confirm 与 index 不一致".into()),
            }),
        )
            .into_response();
    }
    let expected = state
        .write
        .service
        .find(body.index)
        .map(|point| point.milli_amps(body.value))
        .unwrap_or_default();
    match state
        .write
        .service
        .write_value(body.index, body.value)
        .await
    {
        Ok(reply) => Json(WriteResult {
            ok: true,
            index: body.index,
            value: body.value,
            expected_milli_amps: expected,
            status: Some(reply.status),
            conn_id: Some(reply.conn_id),
            seq: Some(reply.seq),
            error: None,
        })
        .into_response(),
        Err(error) => (
            status_for(&error),
            Json(WriteResult {
                ok: false,
                index: body.index,
                value: body.value,
                expected_milli_amps: expected,
                status: None,
                conn_id: None,
                seq: None,
                error: Some(error.to_string()),
            }),
        )
            .into_response(),
    }
}

/// 写失败对应的 HTTP 状态：请求不合规是 400，写能力没开是 403，链路问题才是 502。
fn status_for(error: &WriteError) -> StatusCode {
    match error {
        WriteError::NotAllowed(_) | WriteError::OutOfRange { .. } => StatusCode::BAD_REQUEST,
        WriteError::Disabled(_) => StatusCode::FORBIDDEN,
        WriteError::Link(_) => StatusCode::BAD_GATEWAY,
    }
}

async fn handle_hold(State(state): State<ApiState>, Json(body): Json<HoldBody>) -> Response {
    if body.confirm != body.index {
        return (StatusCode::BAD_REQUEST, "confirm 与 index 不一致").into_response();
    }
    if body.seconds == 0 || body.seconds > 3600 {
        return (StatusCode::BAD_REQUEST, "seconds 必须在 1..3600 之间").into_response();
    }
    let expected = state
        .write
        .service
        .find(body.index)
        .map(|point| point.milli_amps(body.value))
        .unwrap_or_default();
    match state
        .write
        .service
        .hold(body.index, body.value, body.seconds)
        .await
    {
        Ok(reply) => Json(WriteResult {
            ok: true,
            index: body.index,
            value: body.value,
            expected_milli_amps: expected,
            status: Some(reply.status),
            conn_id: Some(reply.conn_id),
            seq: Some(reply.seq),
            error: None,
        })
        .into_response(),
        Err(error) => (
            status_for(&error),
            Json(WriteResult {
                ok: false,
                index: body.index,
                value: body.value,
                expected_milli_amps: expected,
                status: None,
                conn_id: None,
                seq: None,
                error: Some(error.to_string()),
            }),
        )
            .into_response(),
    }
}

async fn handle_release(State(state): State<ApiState>, Json(body): Json<ReleaseBody>) -> Response {
    if body.confirm != body.index {
        return (StatusCode::BAD_REQUEST, "confirm 与 index 不一致").into_response();
    }
    match state.write.service.release(body.index).await {
        Ok(()) => Json(serde_json::json!({ "ok": true, "index": body.index })).into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": error.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_audit(State(state): State<ApiState>) -> impl IntoResponse {
    let text = tokio::fs::read_to_string(&state.write.audit_path)
        .await
        .unwrap_or_default();
    let lines: Vec<&str> = text.lines().rev().take(50).collect();
    Json(serde_json::json!({ "lines": lines }))
}
