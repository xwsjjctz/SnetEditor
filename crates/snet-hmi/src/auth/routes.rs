//! HTTP routes of the auth module (mounted under `/api/v2`).

use super::roles::capability_names;
use super::{ts, AuditQuery, UserPatch};
use crate::core::{bearer_from_parts, ApiError, Capability, Principal};
use crate::HmiState;
use axum::{
    extract::{Path, Query, State},
    http::{request::Parts, StatusCode},
    routing::{get, patch, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn routes() -> Router<HmiState> {
    Router::new()
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/auth/me", get(me))
        .route("/auth/password", post(change_password))
        .route("/auth/bootstrap", post(bootstrap))
        .route("/users", get(list_users).post(create_user))
        .route("/users/{name}", patch(update_user).delete(delete_user))
        .route("/audit", get(read_audit))
}

#[derive(Deserialize)]
struct LoginBody {
    user: String,
    password: String,
}

async fn login(
    State(state): State<HmiState>,
    Json(body): Json<LoginBody>,
) -> Result<Json<Value>, ApiError> {
    let ok = state.auth().login(&body.user, &body.password).await?;
    Ok(Json(json!({
        "token": ok.token,
        "user": ok.user,
        "roles": ok.roles,
        "capabilities": ok.capabilities,
        "expires_at": ts(ok.expires_at),
        "idle_timeout_seconds": ok.idle_seconds,
    })))
}

/// The bearer token must come from the `Authorization` header or `?token=` of the request.
fn session_token(parts: &Parts, principal: &Principal) -> Result<String, ApiError> {
    principal.require_session()?;
    bearer_from_parts(parts).ok_or_else(|| ApiError::unauthorized("missing token"))
}

async fn logout(
    State(state): State<HmiState>,
    principal: Principal,
    parts: Parts,
) -> Result<Json<Value>, ApiError> {
    let token = session_token(&parts, &principal)?;
    state.auth().logout(&principal, &token).await?;
    Ok(Json(json!({"ok": true})))
}

async fn me(principal: Principal) -> Json<Value> {
    Json(json!({
        "user": principal.user,
        "user_id": principal.user_id,
        "roles": principal.roles,
        "capabilities": capability_names(&principal.capabilities),
        "source": principal.source,
    }))
}

#[derive(Deserialize)]
struct PasswordBody {
    old: String,
    new: String,
}

async fn change_password(
    State(state): State<HmiState>,
    principal: Principal,
    parts: Parts,
    Json(body): Json<PasswordBody>,
) -> Result<Json<Value>, ApiError> {
    let token = session_token(&parts, &principal)?;
    state
        .auth()
        .change_password(&principal, &token, &body.old, &body.new)
        .await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct BootstrapBody {
    user: String,
    password: String,
}

/// Create the first administrator. No credentials needed, therefore only while no user exists
/// and only when the server listens on loopback.
async fn bootstrap(
    State(state): State<HmiState>,
    Json(body): Json<BootstrapBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let auth = state.auth();
    if !auth.listen_loopback() {
        return Err(ApiError::forbidden(
            "bootstrap is only available when the server listens on a loopback address",
        ));
    }
    if auth.user_count().await? > 0 {
        return Err(ApiError::conflict("users already exist"));
    }
    let user = auth
        .bootstrap(&body.user, &body.password, "http_loopback")
        .await?;
    Ok((StatusCode::CREATED, Json(user)))
}

/// User administration needs `user.admin` **and** a real session.
fn admin(principal: &Principal) -> Result<(), ApiError> {
    principal.require_session()?;
    principal.require(Capability::UserAdmin)
}

async fn list_users(
    State(state): State<HmiState>,
    principal: Principal,
) -> Result<Json<Value>, ApiError> {
    admin(&principal)?;
    Ok(Json(json!({"users": state.auth().list_users().await?})))
}

#[derive(Deserialize)]
struct CreateUserBody {
    name: String,
    password: String,
    roles: Vec<String>,
}

async fn create_user(
    State(state): State<HmiState>,
    principal: Principal,
    Json(body): Json<CreateUserBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    admin(&principal)?;
    let user = state
        .auth()
        .create_user(&principal, &body.name, &body.password, &body.roles)
        .await?;
    Ok((StatusCode::CREATED, Json(user)))
}

#[derive(Deserialize)]
struct PatchUserBody {
    roles: Option<Vec<String>>,
    disabled: Option<bool>,
    password: Option<String>,
}

async fn update_user(
    State(state): State<HmiState>,
    principal: Principal,
    Path(name): Path<String>,
    Json(body): Json<PatchUserBody>,
) -> Result<Json<Value>, ApiError> {
    admin(&principal)?;
    let user = state
        .auth()
        .update_user(
            &principal,
            &name,
            UserPatch {
                roles: body.roles,
                disabled: body.disabled,
                password: body.password,
            },
        )
        .await?;
    Ok(Json(user))
}

async fn delete_user(
    State(state): State<HmiState>,
    principal: Principal,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    admin(&principal)?;
    state.auth().delete_user(&principal, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AuditParams {
    from: Option<String>,
    to: Option<String>,
    user: Option<String>,
    action: Option<String>,
    limit: Option<i64>,
}

fn parse_time(name: &str, value: Option<&str>) -> Result<Option<DateTime<Utc>>, ApiError> {
    value
        .map(|text| {
            DateTime::parse_from_rfc3339(text)
                .map(|at| at.with_timezone(&Utc))
                .map_err(|_| ApiError::bad_request(format!("`{name}` must be an RFC 3339 time")))
        })
        .transpose()
}

async fn read_audit(
    State(state): State<HmiState>,
    principal: Principal,
    Query(params): Query<AuditParams>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::AuditRead)?;
    let query = AuditQuery {
        from: parse_time("from", params.from.as_deref())?,
        to: parse_time("to", params.to.as_deref())?,
        user: params.user.filter(|user| !user.is_empty()),
        action: params.action.filter(|action| !action.is_empty()),
        limit: params.limit.unwrap_or(100).clamp(1, 1000),
    };
    let entries = state.auth().query_audit(query).await?;
    Ok(Json(json!({"count": entries.len(), "entries": entries})))
}
