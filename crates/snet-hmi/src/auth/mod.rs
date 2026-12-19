//! Users, roles, sessions and the audit log; `/auth/*`, `/users`, `/audit`.
//!
//! Design: `docs/hmi-backend-design.md` §4.
//!
//! * Passwords: PBKDF2-HMAC-SHA256 with a random salt, the iteration count is stored per hash.
//! * Sessions: a 32-byte random token is returned once at login; the database only holds its
//!   SHA-256. Idle and absolute timeouts come from [`HmiConfig`].
//! * Lockout: 5 consecutive bad passwords lock the user for 15 minutes. Unknown user, bad
//!   password, locked and disabled all give the same `401 invalid_credentials`; the audit log
//!   records the real reason.
//! * Every user change and every login/logout/password change is audited, inside the same
//!   transaction as the change where there is one. Passwords and tokens are never logged.

mod password;
mod roles;
mod routes;

pub use password::set_pbkdf2_iterations_for_tests;
pub use roles::{capabilities_of, role_capabilities, ROLE_NAMES};
pub use routes::routes;

use crate::core::{
    ApiError, AuditEntry, AuditSink, Authenticator, BoxFuture, Capability, EventBus, HmiEvent,
    Principal, PrincipalSource,
};
use crate::HmiConfig;
use axum::http::StatusCode;
use chrono::{DateTime, SecondsFormat, Utc};
use password::{
    check_policy, dummy_verify, hash_password, hex, random_bytes, secrets_equal, sha256,
    sha256_hex, verify_password, StoredHash,
};
use roles::{capability_names, encode_stored, normalize_roles, parse_stored};
use serde_json::{json, Value};
use sqlx::{Executor, Row, Sqlite, SqliteConnection, SqlitePool, Transaction};
use std::{sync::Arc, time::Duration};

/// Consecutive bad passwords before the user is locked.
const MAX_FAILED_ATTEMPTS: i64 = 5;
/// How long a lockout lasts.
const LOCKOUT_MS: i64 = 15 * 60 * 1000;
const MAX_NAME_CHARS: usize = 64;

pub struct AuthService {
    pool: SqlitePool,
    bus: EventBus,
    /// SHA-256 of the v1 read token (compared in constant time).
    read_token_digest: Option<Vec<u8>>,
    listen_loopback: bool,
    idle_ms: i64,
    max_ms: i64,
    /// Serialises user-admin mutations so the "last administrator" check cannot race.
    admin_lock: tokio::sync::Mutex<()>,
}

// ---------------------------------------------------------------------------------------
// Rows and small helpers
// ---------------------------------------------------------------------------------------

const USER_COLUMNS: &str = "id, name, pw_hash, pw_salt, pw_iterations, roles, disabled, \
     failed_attempts, locked_until, created_at, updated_at, password_changed_at";

#[derive(Clone, sqlx::FromRow)]
struct UserRow {
    id: i64,
    name: String,
    pw_hash: Vec<u8>,
    pw_salt: Vec<u8>,
    pw_iterations: i64,
    roles: String,
    disabled: i64,
    failed_attempts: i64,
    locked_until: Option<i64>,
    created_at: i64,
    updated_at: i64,
    password_changed_at: i64,
}

impl UserRow {
    fn roles(&self) -> Vec<String> {
        parse_stored(&self.roles)
    }
    fn is_disabled(&self) -> bool {
        self.disabled != 0
    }
    fn is_locked(&self, now: i64) -> bool {
        self.locked_until.is_some_and(|until| until > now)
    }
    fn stored_hash(&self) -> StoredHash {
        StoredHash {
            hash: self.pw_hash.clone(),
            salt: self.pw_salt.clone(),
            iterations: u32::try_from(self.pw_iterations).unwrap_or(0),
        }
    }
    fn holds_user_admin(&self) -> bool {
        !self.is_disabled() && capabilities_of(&self.roles()).contains(&Capability::UserAdmin)
    }
    fn to_json(&self, now: i64) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "roles": self.roles(),
            "disabled": self.is_disabled(),
            "locked": self.is_locked(now),
            "failed_attempts": self.failed_attempts,
            "created_at": ts(self.created_at),
            "updated_at": ts(self.updated_at),
            "password_changed_at": ts(self.password_changed_at),
        })
    }
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn ts(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// Case-insensitive uniqueness key of a user name.
fn name_key(name: &str) -> String {
    name.to_lowercase()
}

fn validate_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::bad_request(format!(
            "user name must be 1 to {MAX_NAME_CHARS} characters"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(ApiError::bad_request(
            "user name must not contain control characters",
        ));
    }
    Ok(name.to_owned())
}

/// A user name as typed by an unauthenticated caller, made safe for the audit log.
fn sanitize_for_audit(name: &str) -> String {
    name.chars()
        .take(MAX_NAME_CHARS)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn invalid_credentials() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid_credentials",
        "invalid user or password",
    )
}

fn entry(
    user: &str,
    action: &str,
    target: Option<&str>,
    detail: Value,
    result: &str,
) -> AuditEntry {
    AuditEntry {
        at: Utc::now(),
        user: user.to_owned(),
        action: action.to_owned(),
        target: target.map(str::to_owned),
        detail,
        result: result.to_owned(),
    }
}

async fn insert_audit<'e, E>(exec: E, entry: &AuditEntry) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "INSERT INTO hmi_audit (at, user, action, target, detail, result) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(entry.at.timestamp_millis())
    .bind(&entry.user)
    .bind(&entry.action)
    .bind(&entry.target)
    .bind(entry.detail.to_string())
    .bind(&entry.result)
    .execute(exec)
    .await?;
    Ok(())
}

async fn fetch_user_by_key<'e, E>(exec: E, key: &str) -> Result<Option<UserRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, UserRow>(&format!(
        "SELECT {USER_COLUMNS} FROM hmi_user WHERE name_key = ?"
    ))
    .bind(key)
    .fetch_optional(exec)
    .await
}

async fn fetch_user_by_id<'e, E>(exec: E, id: i64) -> Result<Option<UserRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, UserRow>(&format!("SELECT {USER_COLUMNS} FROM hmi_user WHERE id = ?"))
        .bind(id)
        .fetch_optional(exec)
        .await
}

/// Insert a user row. With `only_if_empty` the insert happens atomically only when the user
/// table is empty (bootstrap); `Ok(None)` then means users already exist.
async fn insert_user(
    conn: &mut SqliteConnection,
    name: &str,
    hash: &StoredHash,
    roles: &[String],
    only_if_empty: bool,
) -> Result<Option<i64>, ApiError> {
    let now = now_ms();
    let sql = if only_if_empty {
        "INSERT INTO hmi_user (name, name_key, pw_hash, pw_salt, pw_iterations, roles, disabled, \
         failed_attempts, locked_until, created_at, updated_at, password_changed_at) \
         SELECT ?, ?, ?, ?, ?, ?, 0, 0, NULL, ?, ?, ? \
         WHERE NOT EXISTS (SELECT 1 FROM hmi_user)"
    } else {
        "INSERT INTO hmi_user (name, name_key, pw_hash, pw_salt, pw_iterations, roles, disabled, \
         failed_attempts, locked_until, created_at, updated_at, password_changed_at) \
         VALUES (?, ?, ?, ?, ?, ?, 0, 0, NULL, ?, ?, ?)"
    };
    let result = sqlx::query(sql)
        .bind(name)
        .bind(name_key(name))
        .bind(&hash.hash)
        .bind(&hash.salt)
        .bind(i64::from(hash.iterations))
        .bind(encode_stored(roles))
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(&mut *conn)
        .await;
    match result {
        Ok(done) if done.rows_affected() == 0 => Ok(None),
        Ok(done) => Ok(Some(done.last_insert_rowid())),
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
            Err(ApiError::conflict(format!("user '{name}' already exists")))
        }
        Err(error) => Err(error.into()),
    }
}

/// Enabled users other than `except` who hold `user.admin`.
async fn other_user_admins(conn: &mut SqliteConnection, except: i64) -> Result<usize, ApiError> {
    let rows = sqlx::query("SELECT roles FROM hmi_user WHERE id != ? AND disabled = 0")
        .bind(except)
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows
        .iter()
        .filter(|row| {
            let roles = parse_stored(&row.get::<String, _>("roles"));
            capabilities_of(&roles).contains(&Capability::UserAdmin)
        })
        .count())
}

// ---------------------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------------------

/// What a password check against a user row concluded.
enum Attempt {
    Ok,
    Bad { attempts: i64, locked: bool },
    Locked,
    Disabled,
}

pub(crate) struct LoginOk {
    pub token: String,
    pub user: String,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub expires_at: i64,
    pub idle_seconds: i64,
}

pub(crate) struct UserPatch {
    pub roles: Option<Vec<String>>,
    pub disabled: Option<bool>,
    pub password: Option<String>,
}

pub(crate) struct AuditQuery {
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub user: Option<String>,
    pub action: Option<String>,
    pub limit: i64,
}

impl AuthService {
    pub async fn start(
        pool: &SqlitePool,
        config: &HmiConfig,
        bus: EventBus,
    ) -> anyhow::Result<Arc<Self>> {
        let service = Arc::new(Self {
            pool: pool.clone(),
            bus,
            read_token_digest: config
                .read_token
                .as_ref()
                .filter(|token| !token.is_empty())
                .map(|token| sha256(token.as_bytes())),
            listen_loopback: config.listen_loopback,
            idle_ms: duration_ms(config.session_idle),
            max_ms: duration_ms(config.session_max),
            admin_lock: tokio::sync::Mutex::new(()),
        });
        if let Some((name, password)) = &config.bootstrap_admin {
            if service.user_count().await? == 0 {
                service
                    .bootstrap(name, password, "environment")
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("bootstrap admin was not created: {}", e.message)
                    })?;
                tracing::info!("created the bootstrap administrator");
            }
        }
        Ok(service)
    }

    pub(crate) fn listen_loopback(&self) -> bool {
        self.listen_loopback
    }

    pub(crate) async fn user_count(&self) -> Result<i64, ApiError> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM hmi_user")
            .fetch_one(&self.pool)
            .await?)
    }

    fn publish(&self, entry: &AuditEntry) {
        if let Ok(payload) = serde_json::to_value(entry) {
            // No subscriber is not an error.
            let _ = self.bus.send(HmiEvent::Audit { payload });
        }
    }

    /// Audit a failure path where the caller already has an error to return.
    async fn record_best_effort(&self, entry: AuditEntry) {
        if let Err(error) = AuditSink::record(self, entry).await {
            tracing::error!("audit write failed: {}", error.message);
        }
    }

    async fn audit_and_commit(
        &self,
        mut tx: Transaction<'static, Sqlite>,
        entry: AuditEntry,
    ) -> Result<(), ApiError> {
        insert_audit(&mut *tx, &entry).await?;
        tx.commit().await?;
        self.publish(&entry);
        Ok(())
    }

    // ----- bootstrap ---------------------------------------------------------------------

    /// Create the first administrator (`sysadmin` + `useradmin`) if no user exists.
    pub(crate) async fn bootstrap(
        &self,
        name: &str,
        password: &str,
        via: &str,
    ) -> Result<Value, ApiError> {
        let name = validate_name(name)?;
        check_policy(password)?;
        let hash = hash_password(password).await?;
        let roles = vec!["sysadmin".to_owned(), "useradmin".to_owned()];
        let _guard = self.admin_lock.lock().await;
        let mut tx = self.pool.begin().await?;
        if insert_user(&mut tx, &name, &hash, &roles, true)
            .await?
            .is_none()
        {
            return Err(ApiError::conflict("users already exist"));
        }
        let row = fetch_user_by_key(&mut *tx, &name_key(&name))
            .await?
            .ok_or_else(|| ApiError::internal("bootstrap user vanished"))?;
        self.audit_and_commit(
            tx,
            entry(
                &name,
                "auth.bootstrap",
                Some(&name),
                json!({"via": via, "roles": roles}),
                "ok",
            ),
        )
        .await?;
        Ok(row.to_json(now_ms()))
    }

    // ----- password checks and login -----------------------------------------------------

    async fn attempt(&self, row: &UserRow, password: &str) -> Result<Attempt, ApiError> {
        let now = now_ms();
        if row.is_locked(now) {
            dummy_verify(password).await;
            return Ok(Attempt::Locked);
        }
        if row.is_disabled() {
            dummy_verify(password).await;
            return Ok(Attempt::Disabled);
        }
        if verify_password(password, row.stored_hash()).await {
            if row.failed_attempts != 0 || row.locked_until.is_some() {
                sqlx::query(
                    "UPDATE hmi_user SET failed_attempts = 0, locked_until = NULL WHERE id = ?",
                )
                .bind(row.id)
                .execute(&self.pool)
                .await?;
            }
            return Ok(Attempt::Ok);
        }
        let attempts: i64 = sqlx::query_scalar(
            "UPDATE hmi_user SET failed_attempts = failed_attempts + 1 WHERE id = ? \
             RETURNING failed_attempts",
        )
        .bind(row.id)
        .fetch_one(&self.pool)
        .await?;
        let locked = attempts >= MAX_FAILED_ATTEMPTS;
        if locked {
            sqlx::query("UPDATE hmi_user SET failed_attempts = 0, locked_until = ? WHERE id = ?")
                .bind(now + LOCKOUT_MS)
                .bind(row.id)
                .execute(&self.pool)
                .await?;
        }
        Ok(Attempt::Bad { attempts, locked })
    }

    pub(crate) async fn login(&self, name: &str, password: &str) -> Result<LoginOk, ApiError> {
        let row = fetch_user_by_key(&self.pool, &name_key(name.trim())).await?;
        let Some(row) = row else {
            dummy_verify(password).await;
            self.record_best_effort(entry(
                &sanitize_for_audit(name),
                "auth.login",
                None,
                json!({"reason": "unknown_user"}),
                "fail",
            ))
            .await;
            return Err(invalid_credentials());
        };
        match self.attempt(&row, password).await? {
            Attempt::Ok => {}
            Attempt::Locked => {
                self.record_best_effort(entry(
                    &row.name,
                    "auth.login",
                    None,
                    json!({"reason": "locked", "locked_until": row.locked_until.map(ts)}),
                    "fail",
                ))
                .await;
                return Err(invalid_credentials());
            }
            Attempt::Disabled => {
                self.record_best_effort(entry(
                    &row.name,
                    "auth.login",
                    None,
                    json!({"reason": "disabled"}),
                    "fail",
                ))
                .await;
                return Err(invalid_credentials());
            }
            Attempt::Bad { attempts, locked } => {
                self.record_best_effort(entry(
                    &row.name,
                    "auth.login",
                    None,
                    json!({"reason": "bad_password", "attempts": attempts, "locked_now": locked}),
                    "fail",
                ))
                .await;
                return Err(invalid_credentials());
            }
        }

        let now = now_ms();
        // Housekeeping: drop sessions that can never be valid again.
        sqlx::query("DELETE FROM hmi_session WHERE expires_at <= ? OR last_seen <= ?")
            .bind(now)
            .bind(now - self.idle_ms)
            .execute(&self.pool)
            .await?;
        let token = hex(&random_bytes::<32>()?);
        let expires_at = now + self.max_ms;
        let token_hash = sha256_hex(token.as_bytes());
        sqlx::query(
            "INSERT INTO hmi_session (token_hash, user_id, created_at, last_seen, expires_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&token_hash)
        .bind(row.id)
        .bind(now)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        let audit =
            AuditSink::record(self, entry(&row.name, "auth.login", None, json!({}), "ok")).await;
        if let Err(error) = audit {
            // No session without an audit record.
            let _ = sqlx::query("DELETE FROM hmi_session WHERE token_hash = ?")
                .bind(&token_hash)
                .execute(&self.pool)
                .await;
            return Err(error);
        }
        let roles = row.roles();
        let capabilities = capability_names(&capabilities_of(&roles));
        Ok(LoginOk {
            token,
            user: row.name,
            roles,
            capabilities,
            expires_at,
            idle_seconds: self.idle_ms / 1000,
        })
    }

    pub(crate) async fn logout(&self, principal: &Principal, token: &str) -> Result<(), ApiError> {
        sqlx::query("DELETE FROM hmi_session WHERE token_hash = ?")
            .bind(sha256_hex(token.as_bytes()))
            .execute(&self.pool)
            .await?;
        AuditSink::record(
            self,
            entry(&principal.user, "auth.logout", None, json!({}), "ok"),
        )
        .await
    }

    pub(crate) async fn change_password(
        &self,
        principal: &Principal,
        token: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ApiError> {
        let user_id = principal
            .user_id
            .ok_or_else(|| ApiError::unauthorized("this action needs a logged-in user"))?;
        check_policy(new)?;
        if old == new {
            return Err(ApiError::bad_request(
                "the new password must differ from the old one",
            ));
        }
        let row = fetch_user_by_id(&self.pool, user_id)
            .await?
            .ok_or_else(|| ApiError::unauthorized("user no longer exists"))?;
        let wrong = || {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "invalid_credentials",
                "current password is wrong",
            )
        };
        match self.attempt(&row, old).await? {
            Attempt::Ok => {}
            other => {
                let reason = match other {
                    Attempt::Locked => json!({"reason": "locked"}),
                    Attempt::Disabled => json!({"reason": "disabled"}),
                    Attempt::Bad { attempts, locked } => {
                        json!({"reason": "bad_password", "attempts": attempts, "locked_now": locked})
                    }
                    Attempt::Ok => unreachable!(),
                };
                self.record_best_effort(entry(
                    &row.name,
                    "auth.password",
                    Some(&row.name),
                    reason,
                    "fail",
                ))
                .await;
                return Err(wrong());
            }
        }
        let hash = hash_password(new).await?;
        let now = now_ms();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE hmi_user SET pw_hash = ?, pw_salt = ?, pw_iterations = ?, \
             password_changed_at = ?, updated_at = ?, failed_attempts = 0, locked_until = NULL \
             WHERE id = ?",
        )
        .bind(&hash.hash)
        .bind(&hash.salt)
        .bind(i64::from(hash.iterations))
        .bind(now)
        .bind(now)
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
        // Other devices have to log in again; the current session stays.
        sqlx::query("DELETE FROM hmi_session WHERE user_id = ? AND token_hash != ?")
            .bind(row.id)
            .bind(sha256_hex(token.as_bytes()))
            .execute(&mut *tx)
            .await?;
        self.audit_and_commit(
            tx,
            entry(
                &row.name,
                "auth.password",
                Some(&row.name),
                json!({"self": true}),
                "ok",
            ),
        )
        .await
    }

    // ----- sessions ------------------------------------------------------------------------

    async fn session_principal(&self, token: &str) -> Result<Option<Principal>, ApiError> {
        // Our tokens are exactly 64 hex characters; anything else cannot be a session.
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let token_hash = sha256_hex(token.as_bytes());
        let row = sqlx::query(
            "SELECT s.last_seen, s.expires_at, u.id, u.name, u.roles, u.disabled \
             FROM hmi_session s JOIN hmi_user u ON u.id = s.user_id WHERE s.token_hash = ?",
        )
        .bind(&token_hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let now = now_ms();
        let last_seen: i64 = row.get("last_seen");
        let expires_at: i64 = row.get("expires_at");
        let disabled: i64 = row.get("disabled");
        if disabled != 0 || now >= expires_at || now - last_seen >= self.idle_ms {
            sqlx::query("DELETE FROM hmi_session WHERE token_hash = ?")
                .bind(&token_hash)
                .execute(&self.pool)
                .await?;
            return Ok(None);
        }
        // Refresh `last_seen`, but not on every request.
        if now - last_seen >= (self.idle_ms / 4).clamp(1, 1000) {
            sqlx::query("UPDATE hmi_session SET last_seen = ? WHERE token_hash = ?")
                .bind(now)
                .bind(&token_hash)
                .execute(&self.pool)
                .await?;
        }
        let roles = parse_stored(&row.get::<String, _>("roles"));
        Ok(Some(Principal {
            user: row.get("name"),
            user_id: Some(row.get("id")),
            capabilities: capabilities_of(&roles),
            roles,
            source: PrincipalSource::Session,
        }))
    }

    async fn authenticate_inner(&self, bearer: Option<&str>) -> Result<Principal, ApiError> {
        let bearer = bearer.map(str::trim).filter(|token| !token.is_empty());
        match bearer {
            Some(token) => {
                if let Some(principal) = self.session_principal(token).await? {
                    return Ok(principal);
                }
                if let Some(digest) = &self.read_token_digest {
                    if secrets_equal(token.as_bytes(), digest) {
                        return Ok(viewer("read-token", PrincipalSource::ReadToken));
                    }
                }
                Err(ApiError::unauthorized("invalid or expired token"))
            }
            None if self.listen_loopback && self.read_token_digest.is_none() => {
                Ok(viewer("loopback", PrincipalSource::LoopbackAnonymous))
            }
            None => Err(ApiError::unauthorized("authentication required")),
        }
    }

    // ----- user administration -------------------------------------------------------------

    pub(crate) async fn list_users(&self) -> Result<Vec<Value>, ApiError> {
        let rows = sqlx::query_as::<_, UserRow>(&format!(
            "SELECT {USER_COLUMNS} FROM hmi_user ORDER BY name_key"
        ))
        .fetch_all(&self.pool)
        .await?;
        let now = now_ms();
        Ok(rows.iter().map(|row| row.to_json(now)).collect())
    }

    pub(crate) async fn create_user(
        &self,
        actor: &Principal,
        name: &str,
        password: &str,
        roles: &[String],
    ) -> Result<Value, ApiError> {
        let name = validate_name(name)?;
        let roles = normalize_roles(roles)?;
        check_policy(password)?;
        let hash = hash_password(password).await?;
        let _guard = self.admin_lock.lock().await;
        let mut tx = self.pool.begin().await?;
        if fetch_user_by_key(&mut *tx, &name_key(&name))
            .await?
            .is_some()
        {
            return Err(ApiError::conflict(format!("user '{name}' already exists")));
        }
        insert_user(&mut tx, &name, &hash, &roles, false).await?;
        let row = fetch_user_by_key(&mut *tx, &name_key(&name))
            .await?
            .ok_or_else(|| ApiError::internal("created user vanished"))?;
        self.audit_and_commit(
            tx,
            entry(
                &actor.user,
                "user.create",
                Some(&name),
                json!({"roles": roles}),
                "ok",
            ),
        )
        .await?;
        Ok(row.to_json(now_ms()))
    }

    pub(crate) async fn update_user(
        &self,
        actor: &Principal,
        name: &str,
        patch: UserPatch,
    ) -> Result<Value, ApiError> {
        if patch.roles.is_none() && patch.disabled.is_none() && patch.password.is_none() {
            return Err(ApiError::bad_request(
                "nothing to change: give roles, disabled or password",
            ));
        }
        let roles = patch.roles.as_deref().map(normalize_roles).transpose()?;
        let new_hash = match &patch.password {
            Some(password) => {
                check_policy(password)?;
                Some(hash_password(password).await?)
            }
            None => None,
        };
        let _guard = self.admin_lock.lock().await;
        let mut tx = self.pool.begin().await?;
        let row = fetch_user_by_key(&mut *tx, &name_key(name.trim()))
            .await?
            .ok_or_else(|| ApiError::not_found(format!("no such user '{name}'")))?;
        let old_roles = row.roles();
        let new_roles = roles.clone().unwrap_or_else(|| old_roles.clone());
        let new_disabled = patch.disabled.unwrap_or_else(|| row.is_disabled());
        if actor.user_id == Some(row.id) {
            if new_roles != old_roles {
                return Err(ApiError::forbidden("you cannot change your own roles"));
            }
            if new_disabled && !row.is_disabled() {
                return Err(ApiError::forbidden("you cannot disable yourself"));
            }
            if patch.password.is_some() {
                return Err(ApiError::forbidden(
                    "use /auth/password to change your own password",
                ));
            }
        }
        let admin_after =
            !new_disabled && capabilities_of(&new_roles).contains(&Capability::UserAdmin);
        if row.holds_user_admin() && !admin_after && other_user_admins(&mut tx, row.id).await? == 0
        {
            return Err(ApiError::conflict(
                "this would remove the last user administrator",
            ));
        }

        let now = now_ms();
        let mut changes = serde_json::Map::new();
        if new_roles != old_roles {
            sqlx::query("UPDATE hmi_user SET roles = ? WHERE id = ?")
                .bind(encode_stored(&new_roles))
                .bind(row.id)
                .execute(&mut *tx)
                .await?;
            changes.insert("roles".into(), json!({"from": old_roles, "to": new_roles}));
        }
        if new_disabled != row.is_disabled() {
            sqlx::query("UPDATE hmi_user SET disabled = ? WHERE id = ?")
                .bind(i64::from(new_disabled))
                .bind(row.id)
                .execute(&mut *tx)
                .await?;
            changes.insert(
                "disabled".into(),
                json!({"from": row.is_disabled(), "to": new_disabled}),
            );
        }
        let reset_password = new_hash.is_some();
        if let Some(hash) = &new_hash {
            sqlx::query(
                "UPDATE hmi_user SET pw_hash = ?, pw_salt = ?, pw_iterations = ?, \
                 password_changed_at = ? WHERE id = ?",
            )
            .bind(&hash.hash)
            .bind(&hash.salt)
            .bind(i64::from(hash.iterations))
            .bind(now)
            .bind(row.id)
            .execute(&mut *tx)
            .await?;
            changes.insert("password_reset".into(), json!(true));
        }
        // A password reset or re-enabling an account also clears a lockout.
        if reset_password || (row.is_disabled() && !new_disabled) {
            sqlx::query(
                "UPDATE hmi_user SET failed_attempts = 0, locked_until = NULL WHERE id = ?",
            )
            .bind(row.id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE hmi_user SET updated_at = ? WHERE id = ?")
            .bind(now)
            .bind(row.id)
            .execute(&mut *tx)
            .await?;
        if (new_disabled && !row.is_disabled()) || reset_password {
            sqlx::query("DELETE FROM hmi_session WHERE user_id = ?")
                .bind(row.id)
                .execute(&mut *tx)
                .await?;
            changes.insert("sessions_ended".into(), json!(true));
        }
        let updated = fetch_user_by_id(&mut *tx, row.id)
            .await?
            .ok_or_else(|| ApiError::internal("updated user vanished"))?;
        self.audit_and_commit(
            tx,
            entry(
                &actor.user,
                "user.update",
                Some(&row.name),
                Value::Object(changes),
                "ok",
            ),
        )
        .await?;
        Ok(updated.to_json(now_ms()))
    }

    pub(crate) async fn delete_user(&self, actor: &Principal, name: &str) -> Result<(), ApiError> {
        let _guard = self.admin_lock.lock().await;
        let mut tx = self.pool.begin().await?;
        let row = fetch_user_by_key(&mut *tx, &name_key(name.trim()))
            .await?
            .ok_or_else(|| ApiError::not_found(format!("no such user '{name}'")))?;
        if actor.user_id == Some(row.id) {
            return Err(ApiError::forbidden("you cannot delete yourself"));
        }
        if row.holds_user_admin() && other_user_admins(&mut tx, row.id).await? == 0 {
            return Err(ApiError::conflict(
                "this would remove the last user administrator",
            ));
        }
        sqlx::query("DELETE FROM hmi_session WHERE user_id = ?")
            .bind(row.id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM hmi_user WHERE id = ?")
            .bind(row.id)
            .execute(&mut *tx)
            .await?;
        self.audit_and_commit(
            tx,
            entry(
                &actor.user,
                "user.delete",
                Some(&row.name),
                json!({"roles": row.roles()}),
                "ok",
            ),
        )
        .await
    }

    // ----- audit read ----------------------------------------------------------------------

    pub(crate) async fn query_audit(&self, query: AuditQuery) -> Result<Vec<Value>, ApiError> {
        let mut builder = sqlx::QueryBuilder::<Sqlite>::new(
            "SELECT id, at, user, action, target, detail, result FROM hmi_audit WHERE 1 = 1",
        );
        if let Some(from) = query.from {
            builder
                .push(" AND at >= ")
                .push_bind(from.timestamp_millis());
        }
        if let Some(to) = query.to {
            builder.push(" AND at <= ").push_bind(to.timestamp_millis());
        }
        if let Some(user) = &query.user {
            builder.push(" AND user = ").push_bind(user.clone());
            builder.push(" COLLATE NOCASE");
        }
        if let Some(action) = &query.action {
            match action.strip_suffix('*') {
                Some(prefix) => {
                    builder
                        .push(" AND substr(action, 1, ")
                        .push_bind(prefix.chars().count() as i64)
                        .push(") = ")
                        .push_bind(prefix.to_owned());
                }
                None => {
                    builder.push(" AND action = ").push_bind(action.clone());
                }
            }
        }
        builder
            .push(" ORDER BY id DESC LIMIT ")
            .push_bind(query.limit);
        let rows = builder.build().fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|row| {
                let detail: String = row.get("detail");
                json!({
                    "id": row.get::<i64, _>("id"),
                    "at": ts(row.get("at")),
                    "user": row.get::<String, _>("user"),
                    "action": row.get::<String, _>("action"),
                    "target": row.get::<Option<String>, _>("target"),
                    "detail": serde_json::from_str::<Value>(&detail).unwrap_or(Value::Null),
                    "result": row.get::<String, _>("result"),
                })
            })
            .collect())
    }
}

fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX / 4)
}

fn viewer(user: &str, source: PrincipalSource) -> Principal {
    let roles = vec!["viewer".to_owned()];
    Principal {
        user: user.to_owned(),
        user_id: None,
        capabilities: capabilities_of(&roles),
        roles,
        source,
    }
}

impl Authenticator for AuthService {
    fn authenticate<'a>(
        &'a self,
        bearer: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Principal, ApiError>> {
        Box::pin(self.authenticate_inner(bearer))
    }
}

impl AuditSink for AuthService {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'_, Result<(), ApiError>> {
        Box::pin(async move {
            insert_audit(&self.pool, &entry).await?;
            self.publish(&entry);
            Ok(())
        })
    }
}

pub async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    const STATEMENTS: &[&str] = &[
        "CREATE TABLE IF NOT EXISTS hmi_user (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            name_key TEXT NOT NULL UNIQUE,
            pw_hash BLOB NOT NULL,
            pw_salt BLOB NOT NULL,
            pw_iterations INTEGER NOT NULL,
            roles TEXT NOT NULL,
            disabled INTEGER NOT NULL DEFAULT 0,
            failed_attempts INTEGER NOT NULL DEFAULT 0,
            locked_until INTEGER,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            password_changed_at INTEGER NOT NULL
        )",
        "CREATE TABLE IF NOT EXISTS hmi_session (
            token_hash TEXT PRIMARY KEY,
            user_id INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            last_seen INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        )",
        "CREATE INDEX IF NOT EXISTS hmi_session_user ON hmi_session (user_id)",
        "CREATE TABLE IF NOT EXISTS hmi_audit (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            at INTEGER NOT NULL,
            user TEXT NOT NULL,
            action TEXT NOT NULL,
            target TEXT,
            detail TEXT NOT NULL DEFAULT '{}',
            result TEXT NOT NULL
        )",
        "CREATE INDEX IF NOT EXISTS hmi_audit_at ON hmi_audit (at)",
        "CREATE INDEX IF NOT EXISTS hmi_audit_action ON hmi_audit (action)",
    ];
    for statement in STATEMENTS {
        sqlx::query(statement).execute(pool).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::memory_pool;

    /// The HTTP layer cannot reach the "last user administrator" guard (the acting admin is
    /// always a second holder), so exercise it on the service with an actor that is not in
    /// the user table.
    #[tokio::test]
    async fn last_user_administrator_cannot_be_removed() {
        set_pbkdf2_iterations_for_tests(10);
        let pool = memory_pool().await;
        migrate(&pool).await.unwrap();
        let config = HmiConfig {
            bootstrap_admin: Some(("boss".into(), "boss-pass-123".into())),
            ..HmiConfig::default()
        };
        let service = AuthService::start(&pool, &config, crate::core::event_bus())
            .await
            .unwrap();
        let outsider = Principal {
            user: "outsider".into(),
            user_id: Some(9999),
            roles: vec!["useradmin".into()],
            capabilities: capabilities_of(&["useradmin".to_owned()]),
            source: PrincipalSource::Session,
        };
        let err = service.delete_user(&outsider, "boss").await.unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
        for patch in [
            UserPatch {
                roles: Some(vec!["sysadmin".into()]),
                disabled: None,
                password: None,
            },
            UserPatch {
                roles: None,
                disabled: Some(true),
                password: None,
            },
        ] {
            let err = service
                .update_user(&outsider, "boss", patch)
                .await
                .unwrap_err();
            assert_eq!(err.status, StatusCode::CONFLICT);
        }
        // With a second holder the same removal is fine.
        service
            .create_user(
                &outsider,
                "deputy",
                "deputy-pass-1",
                &["useradmin".to_owned()],
            )
            .await
            .unwrap();
        service.delete_user(&outsider, "boss").await.unwrap();
        assert_eq!(service.user_count().await.unwrap(), 1);
    }
}
