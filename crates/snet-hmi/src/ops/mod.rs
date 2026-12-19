//! Faceplates and operations (two-step prepare / commit, pulses, single-point writes, force);
//! `/faceplates`, `/ops/*`. Design: `docs/hmi-backend-design.md` §7.
//!
//! This is the only module that writes to the controller, and only through
//! `HmiConfig::writer` (`PointWriter`). Nothing is sent without a prepared operation, the
//! creator's commit, an audit record, and an enabled writer.
//!
//! * `GET  /faceplates?kind=&q=`, `GET /faceplates/{key}` (view)
//! * `POST /ops/prepare` `{target, operation, value?, pulse_ms?, origin?}`
//! * `POST /ops/point-write` `{tag, value}`, `POST /ops/force` `{tag, value, seconds}`,
//!   `POST /ops/release` `{tag}` (shortcuts that prepare the matching operation)
//! * `POST /ops/{op_id}/commit` `{reenter?}`
//! * `GET  /ops/recent?limit=` (view)

mod engine;
mod inventory;
mod model;
mod store;

pub use engine::{
    BusyGuard, CommitReport, EngineParts, OpsEngine, Prepared, StepReport, DEFAULT_TTL,
};
pub use inventory::{load_project_inventory, tag_map};
pub use model::{Confirm, Plan, PlannedStep, StepAction};

use crate::core::{
    ApiError, AuditSink, Capability, EventBus, LiveSource, OpRequest, Principal, SymbolResolver,
    TagId, TagRegistry,
};
use crate::{HmiConfig, HmiState};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use snet_apu::faceplate::FaceplateInventory;
use sqlx::SqlitePool;
use std::sync::Arc;

pub struct OpsService {
    engine: Arc<OpsEngine>,
}

impl OpsService {
    pub async fn start(
        pool: &SqlitePool,
        config: &HmiConfig,
        registry: Arc<TagRegistry>,
        live: Arc<dyn LiveSource>,
        bus: EventBus,
        audit: Arc<dyn AuditSink>,
    ) -> anyhow::Result<Arc<Self>> {
        store::close_stale(pool).await?;
        let inventory = if config.project.is_some() {
            let config = config.clone();
            let registry = registry.clone();
            let loaded =
                tokio::task::spawn_blocking(move || load_project_inventory(&config, &registry))
                    .await?;
            match loaded {
                Ok(inventory) => inventory,
                Err(error) => {
                    tracing::warn!(%error, "faceplate inventory unavailable; /faceplates will be empty");
                    FaceplateInventory::default()
                }
            }
        } else {
            FaceplateInventory::default()
        };
        tracing::info!(
            targets = inventory.targets.len(),
            writes = config
                .writer
                .as_ref()
                .is_some_and(|writer| writer.enabled()),
            "ops ready"
        );
        Ok(Arc::new(Self {
            engine: OpsEngine::new(EngineParts {
                pool: pool.clone(),
                registry,
                live,
                bus,
                audit,
                writer: config.writer.clone(),
                inventory,
                ttl: DEFAULT_TTL,
            }),
        }))
    }

    /// Build the service around an engine made by the caller (tests inject their own inventory,
    /// audit sink and writer through [`EngineParts`]).
    pub fn with_engine(engine: Arc<OpsEngine>) -> Arc<Self> {
        Arc::new(Self { engine })
    }

    pub fn engine(&self) -> &Arc<OpsEngine> {
        &self.engine
    }
}

impl SymbolResolver for OpsService {
    fn resolve_pin(&self, symbol: &str) -> Option<TagId> {
        self.engine.resolve_pin(symbol)
    }

    fn resolve_pin_for_read(&self, symbol: &str) -> Option<TagId> {
        self.engine.resolve_pin_for_read(symbol)
    }

    fn pin_constant(&self, symbol: &str) -> Option<f64> {
        self.engine.pin_constant(symbol)
    }
}

pub async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    store::migrate(pool).await
}

pub fn routes() -> Router<HmiState> {
    Router::new()
        .route("/faceplates", get(list_faceplates))
        .route("/faceplates/{key}", get(get_faceplate))
        .route("/ops/prepare", post(prepare))
        .route("/ops/point-write", post(point_write))
        .route("/ops/force", post(force))
        .route("/ops/release", post(release))
        .route("/ops/recent", get(recent))
        .route("/ops/{op_id}/commit", post(commit))
}

// ---------------------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct ListQuery {
    kind: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
}

async fn list_faceplates(
    State(state): State<HmiState>,
    principal: Principal,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let items = state.ops().engine().list(
        query.kind.as_deref(),
        query.q.as_deref(),
        query.limit.unwrap_or(1000).clamp(1, 10_000),
    );
    Ok(Json(json!({"count": items.len(), "faceplates": items})))
}

async fn get_faceplate(
    State(state): State<HmiState>,
    principal: Principal,
    Path(key): Path<String>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    state
        .ops()
        .engine()
        .detail(&key)
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("unknown faceplate {key}")))
}

async fn prepare(
    State(state): State<HmiState>,
    principal: Principal,
    Json(request): Json<OpRequest>,
) -> Result<Json<Prepared>, ApiError> {
    state
        .ops()
        .engine()
        .prepare(&principal, &request)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct PointWriteBody {
    tag: String,
    value: f64,
    origin: Option<String>,
}

async fn point_write(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<PointWriteBody>,
) -> Result<Json<Prepared>, ApiError> {
    let request = OpRequest {
        target: body.tag,
        operation: "write".into(),
        value: Some(body.value),
        pulse_ms: None,
        origin: body.origin,
    };
    state
        .ops()
        .engine()
        .prepare(&principal, &request)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct ForceBody {
    tag: String,
    value: f64,
    seconds: u32,
    origin: Option<String>,
}

async fn force(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<ForceBody>,
) -> Result<Json<Prepared>, ApiError> {
    state
        .ops()
        .engine()
        .prepare_force(&principal, &body.tag, body.value, body.seconds, body.origin)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct ReleaseBody {
    tag: String,
    origin: Option<String>,
}

async fn release(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<ReleaseBody>,
) -> Result<Json<Prepared>, ApiError> {
    state
        .ops()
        .engine()
        .prepare_release(&principal, &body.tag, body.origin)
        .await
        .map(Json)
}

#[derive(Deserialize, Default)]
struct CommitBody {
    reenter: Option<f64>,
}

async fn commit(
    State(state): State<HmiState>,
    principal: Principal,
    Path(op_id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    // The body is optional: `ack` operations are committed with no body at all.
    let body: CommitBody = if body.iter().all(u8::is_ascii_whitespace) {
        CommitBody::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|error| ApiError::bad_request(format!("bad commit body: {error}")))?
    };
    let report = state
        .ops()
        .engine()
        .commit(&principal, &op_id, body.reenter)
        .await?;
    if report.ok {
        Ok(Json(report).into_response())
    } else {
        // Something was sent (or tried) and did not complete: not a 2xx.
        let message = report
            .error
            .clone()
            .unwrap_or_else(|| "operation failed".into());
        Ok((
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": {"code": "write_failed", "message": message},
                "op": report,
            })),
        )
            .into_response())
    }
}

#[derive(Deserialize)]
struct RecentQuery {
    limit: Option<usize>,
}

async fn recent(
    State(state): State<HmiState>,
    principal: Principal,
    Query(query): Query<RecentQuery>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let items = state
        .ops()
        .engine()
        .recent(query.limit.unwrap_or(50))
        .await?;
    Ok(Json(json!({"count": items.len(), "operations": items})))
}
