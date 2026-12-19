//! Shared types and interfaces of the HMI backend.
//!
//! Modules never use each other's types directly; they talk through the traits and plain
//! types in this file (see `docs/hmi-backend-design.md` §2–3). Keep this file stable: other
//! modules are developed against it in parallel.

use axum::{
    extract::FromRequestParts,
    http::{request::Parts, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap},
    future::Future,
    pin::Pin,
};
use tokio::sync::broadcast;

/// Boxed future used by the object-safe async traits below.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------------------

/// A record point: control-station index + packed point index (same key as the multicast
/// RDB blocks and `base.db`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TagId {
    pub station: u8,
    pub index: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    Float,
    Int,
    Other,
}

/// Physical I/O channel a point is linked to (slot = module number in the point table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IoLink {
    pub slot: u8,
    pub channel: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tag {
    pub id: TagId,
    pub name: String,
    pub comment: Option<String>,
    pub unit: Option<String>,
    pub kind: ValueKind,
    /// Engineering range `(low, high)` when the point has a conversion block.
    pub range: Option<(f64, f64)>,
    pub io: Option<IoLink>,
    /// Point group (`dgrp.db`) name.
    pub group: Option<String>,
    /// Full InfoID from `base.db`.
    pub info_id: u32,
    /// Alarm configuration summary (shape owned by the alarms module), if the point alarms.
    pub alarm: Option<Value>,
}

/// All record points of the project, looked up by tag (case-insensitive) or [`TagId`].
#[derive(Clone, Debug, Default)]
pub struct TagRegistry {
    tags: Vec<Tag>,
    by_name: HashMap<String, usize>,
    by_id: HashMap<TagId, usize>,
}

impl TagRegistry {
    pub fn new(tags: Vec<Tag>) -> Self {
        let by_name = tags
            .iter()
            .enumerate()
            .map(|(at, tag)| (tag.name.to_uppercase(), at))
            .collect();
        let by_id = tags
            .iter()
            .enumerate()
            .map(|(at, tag)| (tag.id, at))
            .collect();
        Self {
            tags,
            by_name,
            by_id,
        }
    }

    pub fn all(&self) -> &[Tag] {
        &self.tags
    }

    pub fn len(&self) -> usize {
        self.tags.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
    }

    pub fn get(&self, id: TagId) -> Option<&Tag> {
        self.by_id.get(&id).map(|&at| &self.tags[at])
    }

    /// Case-insensitive tag lookup; a trailing `.AV` is accepted.
    pub fn by_name(&self, name: &str) -> Option<&Tag> {
        let name = name.trim();
        let name = name
            .strip_suffix(".AV")
            .or_else(|| name.strip_suffix(".av"))
            .unwrap_or(name);
        self.by_name
            .get(&name.to_uppercase())
            .map(|&at| &self.tags[at])
    }
}

// ---------------------------------------------------------------------------------------
// Live values and events
// ---------------------------------------------------------------------------------------

/// Latest value of a point as received over SNet. `quality` and `alarm_word` are the raw
/// words; their bit meanings are only partly known, so they are passed through unchanged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveValue {
    pub value: f64,
    pub quality: Option<u16>,
    pub alarm_word: Option<u16>,
    pub updated_at: DateTime<Utc>,
    pub stale: bool,
    /// Receiver (connector) id the value came from.
    pub source: String,
}

/// Read access to the live table (implemented by the live module).
pub trait LiveSource: Send + Sync {
    fn get(&self, id: TagId) -> Option<LiveValue>;
    /// Values of several points; missing ones are left out.
    fn many(&self, ids: &[TagId]) -> Vec<(TagId, LiveValue)> {
        ids.iter()
            .filter_map(|&id| self.get(id).map(|value| (id, value)))
            .collect()
    }
}

/// Everything pushed to clients and between modules.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HmiEvent {
    /// Changed live values (the live module coalesces before pushing to clients).
    Values { values: Vec<(TagId, LiveValue)> },
    /// Alarm raised / returned / acknowledged / shelved … (payload shape owned by alarms).
    Alarm { payload: Value },
    /// Operation prepared / committed / step result (payload shape owned by ops).
    Operation { payload: Value },
    /// Audit record written (payload = the [`AuditEntry`]); pushed only to `audit.read`.
    Audit { payload: Value },
    /// Service status changes (receiver up/down, write capability …).
    System { payload: Value },
}

pub type EventBus = broadcast::Sender<HmiEvent>;

pub fn event_bus() -> EventBus {
    broadcast::channel(4096).0
}

// ---------------------------------------------------------------------------------------
// Authentication and audit
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Capability {
    #[serde(rename = "view")]
    View,
    #[serde(rename = "engineering")]
    Engineering,
    #[serde(rename = "picture.operate")]
    PictureOperate,
    #[serde(rename = "setpoint")]
    Setpoint,
    #[serde(rename = "drive")]
    Drive,
    #[serde(rename = "point.write")]
    PointWrite,
    #[serde(rename = "point.force")]
    PointForce,
    #[serde(rename = "alarm.ack")]
    AlarmAck,
    #[serde(rename = "alarm.shelve")]
    AlarmShelve,
    #[serde(rename = "alarm.suppress")]
    AlarmSuppress,
    #[serde(rename = "user.admin")]
    UserAdmin,
    #[serde(rename = "audit.read")]
    AuditRead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalSource {
    /// A logged-in user session.
    Session,
    /// The v1 read token (viewer only).
    ReadToken,
    /// No credential, allowed only when the server listens on loopback without a read token.
    LoopbackAnonymous,
}

/// The caller of a request. Use it as an axum extractor in handlers.
#[derive(Clone, Debug, Serialize)]
pub struct Principal {
    pub user: String,
    pub user_id: Option<i64>,
    pub roles: Vec<String>,
    pub capabilities: BTreeSet<Capability>,
    pub source: PrincipalSource,
}

impl Principal {
    pub fn has(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }

    pub fn require(&self, capability: Capability) -> Result<(), ApiError> {
        if self.has(capability) {
            Ok(())
        } else {
            Err(ApiError::forbidden(format!(
                "{} lacks capability {}",
                self.user,
                serde_json::to_value(capability)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            )))
        }
    }

    /// Writes need a real user session, never the read token or anonymous loopback.
    pub fn require_session(&self) -> Result<(), ApiError> {
        if self.source == PrincipalSource::Session {
            Ok(())
        } else {
            Err(ApiError::unauthorized("this action needs a logged-in user"))
        }
    }
}

/// Resolves a bearer token (or none) to a [`Principal`] (implemented by the auth module).
pub trait Authenticator: Send + Sync {
    fn authenticate<'a>(
        &'a self,
        bearer: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Principal, ApiError>>;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub at: DateTime<Utc>,
    pub user: String,
    /// Dotted action name, e.g. `auth.login`, `ops.commit`, `alarm.ack`.
    pub action: String,
    pub target: Option<String>,
    /// Old/new values, confirmation level, request ids …
    pub detail: Value,
    /// `ok`, or a short failure reason.
    pub result: String,
}

/// Durable audit log (implemented by the auth module). Recording must not be skipped for writes.
pub trait AuditSink: Send + Sync {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'_, Result<(), ApiError>>;
}

// ---------------------------------------------------------------------------------------
// Writes, symbols, operation drafts
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WriteOutcome {
    pub ok: bool,
    /// SF reply status code, when the controller answered.
    pub status: Option<u8>,
    pub detail: String,
}

/// The only path to the controller (wraps `snet_web_write::WriteService` at integration time).
pub trait PointWriter: Send + Sync {
    /// False when the server was started without write capability.
    fn enabled(&self) -> bool;
    fn write(&self, id: TagId, value: f32) -> BoxFuture<'_, Result<WriteOutcome, String>>;
    fn force(
        &self,
        id: TagId,
        value: f32,
        seconds: u32,
    ) -> BoxFuture<'_, Result<WriteOutcome, String>>;
    fn release(&self, id: TagId) -> BoxFuture<'_, Result<WriteOutcome, String>>;
}

/// Resolves algorithm pin symbols (`S0_<program hex>_<block>.<PIN>`) used by popup pictures to
/// the record point behind that pin (implemented by the ops module).
pub trait SymbolResolver: Send + Sync {
    /// Where a **write** to the pin is delivered: the pin's own record point for an input, or
    /// the point in front of a `MOVE` feeding it. Never an output pin's point (writing a block
    /// output's point, e.g. a DO command, would bypass the block).
    fn resolve_pin(&self, symbol: &str) -> Option<TagId>;

    /// Which record point to **read** for the pin's value (picture display): any pin — input
    /// or output — bound to a record point, else the write resolution. Never use it for writes.
    fn resolve_pin_for_read(&self, symbol: &str) -> Option<TagId> {
        self.resolve_pin(symbol)
    }

    /// The constant written on the pin in the program (e.g. `DOT = 3`), when the pin holds a
    /// constant instead of a point or a wire. Read-only, for display.
    fn pin_constant(&self, symbol: &str) -> Option<f64> {
        let _ = symbol;
        None
    }
}

/// An operation draft, as produced by picture actions and accepted by `POST /ops/prepare`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpRequest {
    /// Faceplate key (`S0_x_n`) or tag name.
    pub target: String,
    /// Operation kind in snake_case (`set_setpoint`, `start`, …) or `write` / `pulse`.
    pub operation: String,
    pub value: Option<f64>,
    /// For `pulse`: milliseconds between the 1 and the 0.
    pub pulse_ms: Option<u64>,
    /// Where the draft came from (picture/object/event), for the audit trail.
    pub origin: Option<String>,
}

// ---------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", message)
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", message)
    }
    pub fn writes_disabled(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "writes_disabled", message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", message)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}): {}", self.code, self.status, self.message)
    }
}

impl std::error::Error for ApiError {}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::internal(format!("{error:#}"))
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        Self::internal(error.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"error": {"code": self.code, "message": self.message}})),
        )
            .into_response()
    }
}

// ---------------------------------------------------------------------------------------
// Principal extractor
// ---------------------------------------------------------------------------------------

/// `Authorization: Bearer <token>`, or `?token=` (WebSocket clients cannot set headers).
pub fn bearer_from_parts(parts: &Parts) -> Option<String> {
    if let Some(value) = parts
        .headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    {
        return Some(value.trim().to_owned());
    }
    parts.uri.query().and_then(|query| {
        query.split('&').find_map(|pair| {
            pair.strip_prefix("token=")
                .map(|token| token.trim().to_owned())
        })
    })
}

impl FromRequestParts<crate::HmiState> for Principal {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &crate::HmiState,
    ) -> Result<Self, Self::Rejection> {
        let bearer = bearer_from_parts(parts);
        state.authenticator().authenticate(bearer.as_deref()).await
    }
}
