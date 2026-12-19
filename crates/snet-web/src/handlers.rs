//! Read-only snapshot handlers.
//!
//! Every handler is a thin projection of one [`snet_store`] query; there is no
//! business logic here and no write path.

use crate::{
    error::{map_store_error, ApiError},
    state::ServerState,
};
use axum::{
    extract::{Query, State},
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use snet_store::{
    SnetIoHistoryQuery, SnetIoQuery, SnetPointQuery, SnetSnapshotQuery,
    SNET_IO_HISTORY_RETENTION_SECONDS,
};

fn default_limit() -> u32 {
    100
}
fn default_io_history_window() -> u32 {
    SNET_IO_HISTORY_RETENTION_SECONDS
}
fn default_io_history_limit() -> u32 {
    20_000
}
fn default_io_activity_window() -> u32 {
    60
}

#[derive(Debug, Deserialize)]
pub(super) struct SnetPointQueryParams {
    station: Option<u8>,
    packed_index: Option<u16>,
    info_id: Option<u32>,
    tag: Option<String>,
    #[serde(default = "default_limit")]
    limit: u32,
}

#[derive(Debug, Deserialize)]
pub(super) struct SnetSnapshotQueryParams {
    connector_id: Option<String>,
    station: Option<u8>,
    packed_index: Option<u16>,
    tag: Option<String>,
    #[serde(default)]
    fresh_only: bool,
    #[serde(default = "default_limit")]
    limit: u32,
}

#[derive(Debug, Deserialize)]
pub(super) struct SnetIoQueryParams {
    connector_id: Option<String>,
    station: Option<u8>,
    module_index: Option<u8>,
    channel: Option<u8>,
    #[serde(default)]
    fresh_only: bool,
    #[serde(default = "default_limit")]
    limit: u32,
}

#[derive(Debug, Deserialize)]
pub(super) struct SnetIoHistoryParams {
    connector_id: String,
    station: u8,
    module_index: u8,
    channel: u8,
    #[serde(default = "default_io_history_window")]
    window_seconds: u32,
    #[serde(default = "default_io_history_limit")]
    limit: u32,
}

#[derive(Debug, Deserialize)]
pub(super) struct SnetStationParams {
    connector_id: Option<String>,
    station: Option<u8>,
}

#[derive(Debug, Deserialize)]
pub(super) struct SnetIoActivityParams {
    connector_id: Option<String>,
    #[serde(default = "default_io_activity_window")]
    window_seconds: u32,
}

fn io_query(params: SnetIoQueryParams) -> SnetIoQuery {
    SnetIoQuery {
        connector_id: params.connector_id,
        station: params.station,
        module_index: params.module_index,
        channel: params.channel,
        fresh_only: params.fresh_only,
        limit: params.limit,
    }
}

pub(super) async fn handle_snet_io_snapshots(
    State(state): State<ServerState>,
    Query(params): Query<SnetIoQueryParams>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_io_snapshots(&state.pool, &io_query(params))
        .await
        .map(Json)
        .map_err(map_store_error)
}

pub(super) async fn handle_snet_io_modules(
    State(state): State<ServerState>,
    Query(params): Query<SnetIoQueryParams>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_io_modules(&state.pool, &io_query(params))
        .await
        .map(Json)
        .map_err(map_store_error)
}

pub(super) async fn handle_snet_io_history(
    State(state): State<ServerState>,
    Query(params): Query<SnetIoHistoryParams>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_io_channel_history(
        &state.pool,
        &SnetIoHistoryQuery {
            connector_id: params.connector_id,
            station: params.station,
            module_index: params.module_index,
            channel: params.channel,
            window_seconds: params.window_seconds,
            limit: params.limit,
        },
    )
    .await
    .map(Json)
    .map_err(map_store_error)
}

pub(super) async fn handle_snet_io_activity(
    State(state): State<ServerState>,
    Query(params): Query<SnetIoActivityParams>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_io_activity(
        &state.pool,
        params.connector_id.as_deref(),
        params.window_seconds,
    )
    .await
    .map(Json)
    .map_err(map_store_error)
}

pub(super) async fn handle_snet_io_comm(
    State(state): State<ServerState>,
    Query(params): Query<SnetStationParams>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_io_comm(&state.pool, params.connector_id.as_deref(), params.station)
        .await
        .map(Json)
        .map_err(map_store_error)
}

pub(super) async fn handle_snet_io_labels(State(state): State<ServerState>) -> impl IntoResponse {
    Json(state.io_labels.as_ref().clone())
}

pub(super) async fn handle_snet_controllers(
    State(state): State<ServerState>,
    Query(params): Query<SnetStationParams>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_controllers(&state.pool, params.connector_id.as_deref(), params.station)
        .await
        .map(Json)
        .map_err(map_store_error)
}

pub(super) async fn handle_snet_projects(
    State(state): State<ServerState>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_projects(&state.pool)
        .await
        .map(Json)
        .map_err(map_store_error)
}

pub(super) async fn handle_snet_points(
    State(state): State<ServerState>,
    Query(params): Query<SnetPointQueryParams>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_points(
        &state.pool,
        &SnetPointQuery {
            station: params.station,
            packed_index: params.packed_index,
            info_id: params.info_id,
            tag: params.tag,
            limit: params.limit,
        },
    )
    .await
    .map(Json)
    .map_err(map_store_error)
}

pub(super) async fn handle_snet_snapshots(
    State(state): State<ServerState>,
    Query(params): Query<SnetSnapshotQueryParams>,
) -> Result<impl IntoResponse, ApiError> {
    snet_store::list_snet_snapshots(
        &state.pool,
        &SnetSnapshotQuery {
            connector_id: params.connector_id,
            station: params.station,
            packed_index: params.packed_index,
            tag: params.tag,
            fresh_only: params.fresh_only,
            limit: params.limit,
        },
    )
    .await
    .map(Json)
    .map_err(map_store_error)
}

/// 每个通道的三层核对结果：通道电流 → 点值 → 量程换算。
#[derive(Debug, serde::Serialize)]
pub(super) struct ChannelVerify {
    pub station: u8,
    pub module: u8,
    pub channel: u8,
    pub packed_index: u16,
    pub tag: String,
    pub low: f64,
    pub high: f64,
    pub invert: bool,
    pub milli_amps: Option<f64>,
    pub diagnostic: Option<String>,
    pub point_value: Option<f64>,
    pub expected: Option<f64>,
    /// `ok` / `mismatch` / `abnormal` / `missing`
    pub verdict: &'static str,
    /// 阀门开度百分比（已按正/反作用换算）
    pub opening_percent: Option<f64>,
}

pub(super) async fn handle_snet_channel_verify(
    State(state): State<ServerState>,
) -> Result<impl IntoResponse, ApiError> {
    let scales = state.channel_scales.as_ref().clone();
    if scales.is_empty() {
        return Ok(Json(Vec::<ChannelVerify>::new()));
    }
    let io = snet_store::list_snet_io_snapshots(
        &state.pool,
        &SnetIoQuery {
            connector_id: None,
            station: None,
            module_index: None,
            channel: None,
            fresh_only: false,
            limit: 4000,
        },
    )
    .await
    .map_err(map_store_error)?;
    let points = snet_store::list_snet_snapshots(
        &state.pool,
        &SnetSnapshotQuery {
            connector_id: None,
            station: None,
            packed_index: None,
            tag: None,
            fresh_only: false,
            limit: 4000,
        },
    )
    .await
    .map_err(map_store_error)?;

    let mut out = Vec::new();
    for scale in scales {
        if scale.module == 255 {
            continue; // 纯配置覆盖项，没有物理通道
        }
        let sample = io
            .iter()
            .find(|row| row.module_index == scale.module && row.sample.channel == scale.channel);
        let milli_amps = sample.and_then(|row| row.sample.decoded_value);
        let diagnostic = sample.map(|row| format!("{:?}", row.sample.diagnostic).to_lowercase());
        let point = points
            .iter()
            .find(|row| row.packed_index == scale.packed_index);
        let point_value = point.and_then(|row| {
            row.value
                .or_else(|| row.raw_value.map(|bits| f64::from(f32::from_bits(bits))))
        });

        let mut expected = None;
        let mut opening_percent = None;
        if let Some(milli_amps) = milli_amps {
            let fraction = ((milli_amps - 4.0) / 16.0).clamp(0.0, 1.0);
            let engineering = if scale.invert {
                1.0 - fraction
            } else {
                fraction
            };
            let span = scale.high - scale.low;
            expected = Some(scale.low + engineering * span);
            opening_percent = Some(engineering * 100.0);
        }

        let abnormal = diagnostic.as_deref().map(|d| d != "normal").unwrap_or(true);
        let verdict = if milli_amps.is_none() || abnormal {
            "abnormal"
        } else if point_value.is_none() {
            "missing"
        } else {
            let (Some(value), Some(want)) = (point_value, expected) else {
                return Ok(Json(out));
            };
            let tolerance = 0.005 * (scale.high - scale.low).abs().max(1e-6);
            if (value - want).abs() <= tolerance {
                "ok"
            } else {
                "mismatch"
            }
        };

        out.push(ChannelVerify {
            station: scale.station,
            module: scale.module,
            channel: scale.channel,
            packed_index: scale.packed_index,
            tag: scale.tag,
            low: scale.low,
            high: scale.high,
            invert: scale.invert,
            milli_amps,
            diagnostic,
            point_value,
            expected,
            verdict,
            opening_percent,
        });
    }
    Ok(Json(out))
}
