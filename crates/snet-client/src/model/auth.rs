//! Login, the current principal, user administration and the audit log.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `POST /auth/login` answer. `token` is the session token; the client keeps it for later calls.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LoginResponse {
    pub token: String,
    pub user: String,
    pub roles: Vec<String>,
    /// Capability names such as `alarm.ack` or `point.write`.
    pub capabilities: Vec<String>,
    pub expires_at: DateTime<Utc>,
    pub idle_timeout_seconds: i64,
}

/// How the server authenticated the caller (`GET /auth/me`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalSource {
    /// A logged-in user session: the only kind that may change anything.
    Session,
    /// The v1 read token (viewer only).
    ReadToken,
    /// No credential, allowed only on a loopback server without a read token (viewer only).
    LoopbackAnonymous,
}

/// `GET /auth/me`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Me {
    pub user: String,
    pub user_id: Option<i64>,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub source: PrincipalSource,
}

impl Me {
    /// Whether the caller holds a capability (by its name, e.g. `"point.write"`).
    pub fn has(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|name| name == capability)
    }
}

/// One user row (`GET /users`, `POST /users`, `PATCH /users/{name}`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UserInfo {
    pub id: i64,
    pub name: String,
    pub roles: Vec<String>,
    pub disabled: bool,
    /// Locked after repeated wrong passwords.
    pub locked: bool,
    pub failed_attempts: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub password_changed_at: DateTime<Utc>,
}

/// `PATCH /users/{name}` body: only the fields that are set change.
#[derive(Debug, Clone, Default, Serialize)]
pub struct UserPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// One audit record (`GET /audit`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AuditRecord {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub user: String,
    /// Dotted action name, e.g. `auth.login`, `ops.commit`, `alarm.ack`.
    pub action: String,
    pub target: Option<String>,
    /// Old and new values, confirmation level, request ids; shape depends on the action.
    pub detail: Value,
    /// `ok`, or a short failure reason.
    pub result: String,
}

/// `GET /audit` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AuditPage {
    pub count: usize,
    pub entries: Vec<AuditRecord>,
}

/// Query for `GET /audit`. Unset fields are not sent.
#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub user: Option<String>,
    pub action: Option<String>,
    /// The server clamps this to 1..=1000 (default 100).
    pub limit: Option<i64>,
}
