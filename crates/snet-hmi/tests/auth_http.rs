//! HTTP-level tests of the auth module with the real authenticator (no override).
//! Synthetic users and passwords only.

use axum::{
    body::{to_bytes, Body},
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use snet_hmi::{
    auth::set_pbkdf2_iterations_for_tests,
    core::{AuditEntry, HmiEvent},
    testing::{memory_pool, synthetic_registry},
    HmiConfig, HmiState,
};
use tower::ServiceExt;

const ADMIN: &str = "root-admin";
const ADMIN_PW: &str = "admin-pass-1";

struct App {
    router: Router,
    state: HmiState,
}

async fn app_with(config: HmiConfig) -> App {
    set_pbkdf2_iterations_for_tests(10);
    let state =
        HmiState::start_with_registry(config, memory_pool().await, synthetic_registry(), None)
            .await
            .expect("start");
    App {
        router: snet_hmi::router(state.clone()),
        state,
    }
}

/// Loopback server with a bootstrap administrator.
async fn app() -> App {
    app_with(HmiConfig {
        bootstrap_admin: Some((ADMIN.into(), ADMIN_PW.into())),
        ..HmiConfig::default()
    })
    .await
}

impl App {
    async fn call(
        &self,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = bearer {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let body = match body {
            Some(value) => {
                request = request.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn get(&self, uri: &str, bearer: Option<&str>) -> (StatusCode, Value) {
        self.call(Method::GET, uri, bearer, None).await
    }

    async fn post(&self, uri: &str, bearer: Option<&str>, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, uri, bearer, Some(body)).await
    }

    async fn login(&self, user: &str, password: &str) -> (StatusCode, Value) {
        self.post(
            "/auth/login",
            None,
            json!({"user": user, "password": password}),
        )
        .await
    }

    async fn token(&self, user: &str, password: &str) -> String {
        let (status, body) = self.login(user, password).await;
        assert_eq!(status, StatusCode::OK, "login {user}: {body}");
        body["token"].as_str().unwrap().to_owned()
    }

    async fn admin_token(&self) -> String {
        self.token(ADMIN, ADMIN_PW).await
    }

    async fn create(&self, admin: &str, name: &str, password: &str, roles: &[&str]) {
        let (status, body) = self
            .post(
                "/users",
                Some(admin),
                json!({"name": name, "password": password, "roles": roles}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "create {name}: {body}");
    }

    async fn audit(&self, admin: &str, query: &str) -> Vec<Value> {
        let (status, body) = self.get(&format!("/audit?{query}"), Some(admin)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["entries"].as_array().unwrap().clone()
    }
}

fn caps(body: &Value) -> Vec<String> {
    body["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn bootstrap_admin_from_config_and_login() {
    let app = app().await;
    let (status, body) = app.login(ADMIN, ADMIN_PW).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["user"], ADMIN);
    assert_eq!(body["roles"], json!(["sysadmin", "useradmin"]));
    let capabilities = caps(&body);
    for wanted in ["view", "point.force", "user.admin", "audit.read"] {
        assert!(capabilities.iter().any(|c| c == wanted), "missing {wanted}");
    }
    assert_eq!(body["token"].as_str().unwrap().len(), 64);
    assert!(body["expires_at"].is_string());

    let token = body["token"].as_str().unwrap();
    let (_, me) = app.get("/auth/me", Some(token)).await;
    assert_eq!(me["user"], ADMIN);
    assert_eq!(me["source"], "session");

    let entries = app.audit(token, "action=auth.bootstrap").await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["target"], ADMIN);
}

#[tokio::test]
async fn bootstrap_config_is_ignored_once_users_exist_and_rejects_weak_password() {
    // A second start on the same database must not touch existing users.
    let app = app().await;
    let again = snet_hmi::auth::AuthService::start(
        app.state.pool(),
        &HmiConfig {
            bootstrap_admin: Some(("other-admin".into(), "another-pass-1".into())),
            ..HmiConfig::default()
        },
        snet_hmi::core::event_bus(),
    )
    .await
    .unwrap();
    drop(again);
    let (status, _) = app.login("other-admin", "another-pass-1").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    set_pbkdf2_iterations_for_tests(10);
    let weak = HmiState::start_with_registry(
        HmiConfig {
            bootstrap_admin: Some(("weak".into(), "short".into())),
            ..HmiConfig::default()
        },
        memory_pool().await,
        synthetic_registry(),
        None,
    )
    .await;
    assert!(
        weak.is_err(),
        "a too-short bootstrap password must fail start"
    );
}

#[tokio::test]
async fn bootstrap_over_http_only_on_loopback_with_no_users() {
    let app = app_with(HmiConfig::default()).await;
    let (status, body) = app
        .post(
            "/auth/bootstrap",
            None,
            json!({"user": "first", "password": "first-pass-1"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["roles"], json!(["sysadmin", "useradmin"]));
    // Second call: users exist now.
    let (status, _) = app
        .post(
            "/auth/bootstrap",
            None,
            json!({"user": "second", "password": "second-pass-1"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(app.login("first", "first-pass-1").await.0, StatusCode::OK);
    assert_eq!(
        app.login("second", "second-pass-1").await.0,
        StatusCode::UNAUTHORIZED
    );

    // Not loopback: refused even though no user exists.
    let remote = app_with(HmiConfig {
        listen_loopback: false,
        ..HmiConfig::default()
    })
    .await;
    let (status, _) = remote
        .post(
            "/auth/bootstrap",
            None,
            json!({"user": "first", "password": "first-pass-1"}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hmi_user")
        .fetch_one(remote.state.pool())
        .await
        .unwrap();
    assert_eq!(users, 0);

    // Weak password is a plain 400.
    let weak = app_with(HmiConfig::default()).await;
    let (status, _) = weak
        .post(
            "/auth/bootstrap",
            None,
            json!({"user": "first", "password": "short"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn login_failures_are_indistinguishable_but_audited_with_the_real_reason() {
    let app = app().await;
    let admin = app.admin_token().await;
    app.create(&admin, "dave", "dave-pass-1", &["operator"])
        .await;
    app.post(
        "/users",
        Some(&admin),
        json!({"name":"off","password":"off-pass-123","roles":["viewer"]}),
    )
    .await;
    let (status, _) = app
        .call(
            Method::PATCH,
            "/users/off",
            Some(&admin),
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let bad = app.login("dave", "wrong-pass-1").await;
    let unknown = app.login("nobody", "wrong-pass-1").await;
    let disabled = app.login("off", "off-pass-123").await;
    for (status, body) in [&bad, &unknown, &disabled] {
        assert_eq!(*status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"]["code"], "invalid_credentials");
    }
    assert_eq!(bad.1, unknown.1);
    assert_eq!(bad.1, disabled.1);

    let entries = app.audit(&admin, "action=auth.login&limit=50").await;
    let reason = |user: &str| -> (String, String) {
        let entry = entries
            .iter()
            .find(|e| e["user"] == user && e["result"] == "fail")
            .unwrap();
        (
            entry["result"].as_str().unwrap().into(),
            entry["detail"]["reason"].as_str().unwrap().into(),
        )
    };
    assert_eq!(reason("dave").1, "bad_password");
    assert_eq!(reason("nobody").1, "unknown_user");
    assert_eq!(reason("off").1, "disabled");
    // Successful logins are audited too.
    assert!(entries
        .iter()
        .any(|e| e["user"] == ADMIN && e["result"] == "ok"));
}

#[tokio::test]
async fn five_failures_lock_the_user_for_fifteen_minutes() {
    let app = app().await;
    let admin = app.admin_token().await;
    app.create(&admin, "erin", "erin-pass-1", &["operator"])
        .await;
    for _ in 0..4 {
        assert_eq!(
            app.login("erin", "bad-pass-1").await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    // The fifth failure locks; even the right password is refused afterwards.
    assert_eq!(
        app.login("erin", "bad-pass-1").await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, body) = app.login("erin", "erin-pass-1").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "invalid_credentials");

    let entries = app
        .audit(&admin, "action=auth.login&user=erin&limit=50")
        .await;
    assert!(entries.iter().any(|e| e["detail"]["reason"] == "locked"));
    assert!(entries.iter().any(|e| e["detail"]["locked_now"] == true));

    let (_, users) = app.get("/users", Some(&admin)).await;
    let erin = users["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["name"] == "erin")
        .unwrap();
    assert_eq!(erin["locked"], true);

    // Lock runs out.
    sqlx::query("UPDATE hmi_user SET locked_until = ? WHERE name = 'erin'")
        .bind(chrono::Utc::now().timestamp_millis() - 1)
        .execute(app.state.pool())
        .await
        .unwrap();
    assert_eq!(app.login("erin", "erin-pass-1").await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_success_resets_the_failure_counter() {
    let app = app().await;
    let admin = app.admin_token().await;
    app.create(&admin, "fay", "fay-pass-123", &["operator"])
        .await;
    for _ in 0..4 {
        app.login("fay", "bad-pass-1").await;
    }
    assert_eq!(app.login("fay", "fay-pass-123").await.0, StatusCode::OK);
    for _ in 0..4 {
        app.login("fay", "bad-pass-1").await;
    }
    assert_eq!(app.login("fay", "fay-pass-123").await.0, StatusCode::OK);
}

#[tokio::test]
async fn sessions_expire_idle_and_absolute_and_logout_ends_them() {
    let app = app().await;
    let admin = app.admin_token().await;
    let pool = app.state.pool();
    let now = chrono::Utc::now().timestamp_millis();

    // The database holds only the hash of the token.
    let stored: Vec<String> = sqlx::query_scalar("SELECT token_hash FROM hmi_session")
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_ne!(stored[0], admin);
    assert_eq!(stored[0].len(), 64);

    // last_seen is refreshed by use.
    sqlx::query("UPDATE hmi_session SET last_seen = ?")
        .bind(now - 5_000)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(app.get("/auth/me", Some(&admin)).await.0, StatusCode::OK);
    let seen: i64 = sqlx::query_scalar("SELECT last_seen FROM hmi_session")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(seen > now - 3_000);

    // Idle timeout (default 30 minutes).
    sqlx::query("UPDATE hmi_session SET last_seen = ?")
        .bind(now - 31 * 60 * 1000)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        app.get("/auth/me", Some(&admin)).await.0,
        StatusCode::UNAUTHORIZED
    );

    // Absolute timeout (default 12 hours), although the session was active.
    let admin = app.admin_token().await;
    sqlx::query("UPDATE hmi_session SET expires_at = ?")
        .bind(now - 1)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        app.get("/auth/me", Some(&admin)).await.0,
        StatusCode::UNAUTHORIZED
    );

    // Logout.
    let admin = app.admin_token().await;
    let (status, _) = app.post("/auth/logout", Some(&admin), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        app.get("/auth/me", Some(&admin)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let entries = app
        .audit(&app.admin_token().await, "action=auth.logout")
        .await;
    assert_eq!(entries.len(), 1);
}

#[tokio::test]
async fn configured_timeouts_are_used() {
    let app = app_with(HmiConfig {
        bootstrap_admin: Some((ADMIN.into(), ADMIN_PW.into())),
        session_idle: std::time::Duration::from_millis(150),
        session_max: std::time::Duration::from_secs(3600),
        ..HmiConfig::default()
    })
    .await;
    let token = app.admin_token().await;
    assert_eq!(app.get("/auth/me", Some(&token)).await.0, StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(
        app.get("/auth/me", Some(&token)).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn read_token_is_a_viewer_and_never_enough_for_writes_or_admin() {
    let app = app_with(HmiConfig {
        read_token: Some("read-secret".into()),
        listen_loopback: false,
        bootstrap_admin: Some((ADMIN.into(), ADMIN_PW.into())),
        ..HmiConfig::default()
    })
    .await;
    assert_eq!(app.get("/auth/me", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        app.get("/auth/me", Some("wrong")).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, me) = app.get("/auth/me", Some("read-secret")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["source"], "read_token");
    assert_eq!(me["roles"], json!(["viewer"]));
    assert_eq!(me["capabilities"], json!(["view"]));
    // No session, no admin; no capability, no audit.
    assert_eq!(
        app.get("/users", Some("read-secret")).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.get("/audit", Some("read-secret")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.post("/auth/logout", Some("read-secret"), json!({}))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    // A real session still works next to it.
    assert_eq!(
        app.get("/users", Some(&app.admin_token().await)).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn loopback_anonymous_is_a_viewer_only_without_a_read_token() {
    let app = app().await;
    let (status, me) = app.get("/auth/me", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["source"], "loopback_anonymous");
    assert_eq!(me["capabilities"], json!(["view"]));
    assert_eq!(app.get("/users", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(app.get("/audit", None).await.0, StatusCode::FORBIDDEN);
    // A wrong credential is not silently downgraded to anonymous.
    assert_eq!(
        app.get("/auth/me", Some("bogus")).await.0,
        StatusCode::UNAUTHORIZED
    );

    // With a read token configured, anonymous access stops even on loopback.
    let guarded = app_with(HmiConfig {
        read_token: Some("read-secret".into()),
        ..HmiConfig::default()
    })
    .await;
    assert_eq!(
        guarded.get("/auth/me", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        guarded.get("/auth/me", Some("read-secret")).await.0,
        StatusCode::OK
    );

    // Not loopback: no anonymous access.
    let remote = app_with(HmiConfig {
        listen_loopback: false,
        ..HmiConfig::default()
    })
    .await;
    assert_eq!(
        remote.get("/auth/me", None).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn roles_map_to_the_documented_capabilities() {
    let app = app().await;
    let admin = app.admin_token().await;
    let table: &[(&str, &[&str])] = &[
        ("viewer", &["view"]),
        (
            "operator",
            &[
                "alarm.ack",
                "alarm.shelve",
                "drive",
                "picture.operate",
                "setpoint",
                "view",
            ],
        ),
        (
            "engineer",
            &[
                "alarm.ack",
                "alarm.shelve",
                "alarm.suppress",
                "audit.read",
                "drive",
                "engineering",
                "picture.operate",
                "point.write",
                "setpoint",
                "view",
            ],
        ),
        (
            "sysadmin",
            &[
                "alarm.ack",
                "alarm.shelve",
                "alarm.suppress",
                "audit.read",
                "drive",
                "engineering",
                "picture.operate",
                "point.force",
                "point.write",
                "setpoint",
                "view",
            ],
        ),
        ("useradmin", &["audit.read", "user.admin", "view"]),
        ("auditor", &["audit.read", "view"]),
    ];
    for (role, expected) in table {
        let name = format!("u-{role}");
        app.create(&admin, &name, "role-pass-123", &[role]).await;
        let (_, body) = app.login(&name, "role-pass-123").await;
        let mut got = caps(&body);
        got.sort();
        let mut want: Vec<String> = expected.iter().map(|s| (*s).to_owned()).collect();
        want.sort();
        assert_eq!(got, want, "role {role}");
    }
}

#[tokio::test]
async fn capability_checks_on_admin_and_audit_routes() {
    let app = app().await;
    let admin = app.admin_token().await;
    for (name, role) in [("op", "operator"), ("eng", "engineer"), ("aud", "auditor")] {
        app.create(&admin, name, "role-pass-123", &[role]).await;
    }
    let op = app.token("op", "role-pass-123").await;
    let eng = app.token("eng", "role-pass-123").await;
    let aud = app.token("aud", "role-pass-123").await;

    // Operator: nothing administrative.
    assert_eq!(app.get("/users", Some(&op)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(app.get("/audit", Some(&op)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        app.post(
            "/users",
            Some(&op),
            json!({"name":"x","password":"xxxxxxxx1","roles":["viewer"]})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    // Engineer and auditor read the audit log, but do not manage users.
    for token in [&eng, &aud] {
        assert_eq!(app.get("/audit", Some(token)).await.0, StatusCode::OK);
        assert_eq!(
            app.get("/users", Some(token)).await.0,
            StatusCode::FORBIDDEN
        );
    }
    // Sysadmin without useradmin cannot manage users either (the bootstrap admin has both).
    app.create(&admin, "sys", "role-pass-123", &["sysadmin"])
        .await;
    let sys = app.token("sys", "role-pass-123").await;
    assert_eq!(app.get("/users", Some(&sys)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(app.get("/users", Some(&admin)).await.0, StatusCode::OK);
}

#[tokio::test]
async fn user_lifecycle_is_audited_and_never_leaks_secrets() {
    let app = app().await;
    let admin = app.admin_token().await;

    // Validation.
    let bad = |name: &str, password: &str, roles: Value| json!({"name": name, "password": password, "roles": roles});
    assert_eq!(
        app.post(
            "/users",
            Some(&admin),
            bad("gus", "short", json!(["viewer"]))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.post(
            "/users",
            Some(&admin),
            bad("gus", "long-enough-1", json!(["root"]))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.post(
            "/users",
            Some(&admin),
            bad("gus", "long-enough-1", json!([]))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.post(
            "/users",
            Some(&admin),
            bad("  ", "long-enough-1", json!(["viewer"]))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    app.create(&admin, "Gus", "gus-secret-1", &["operator"])
        .await;
    // Names are unique case-insensitively.
    assert_eq!(
        app.post(
            "/users",
            Some(&admin),
            bad("GUS", "long-enough-1", json!(["viewer"]))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    // ... and log in case-insensitively.
    let gus = app.token("gUS", "gus-secret-1").await;

    // Role change takes effect on the live session.
    let (status, body) = app
        .call(
            Method::PATCH,
            "/users/gus",
            Some(&admin),
            Some(json!({"roles": ["engineer"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["roles"], json!(["engineer"]));
    assert_eq!(app.get("/audit", Some(&gus)).await.0, StatusCode::OK);

    // Password reset ends the user's sessions and the new password works.
    let (status, _) = app
        .call(
            Method::PATCH,
            "/users/Gus",
            Some(&admin),
            Some(json!({"password": "gus-secret-2"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        app.get("/auth/me", Some(&gus)).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.login("gus", "gus-secret-1").await.0,
        StatusCode::UNAUTHORIZED
    );
    let gus = app.token("gus", "gus-secret-2").await;

    // Disabling ends sessions and blocks login; re-enabling restores it.
    let (status, _) = app
        .call(
            Method::PATCH,
            "/users/gus",
            Some(&admin),
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        app.get("/auth/me", Some(&gus)).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.login("gus", "gus-secret-2").await.0,
        StatusCode::UNAUTHORIZED
    );
    app.call(
        Method::PATCH,
        "/users/gus",
        Some(&admin),
        Some(json!({"disabled": false})),
    )
    .await;
    let gus = app.token("gus", "gus-secret-2").await;

    // Empty patch / unknown user.
    assert_eq!(
        app.call(Method::PATCH, "/users/gus", Some(&admin), Some(json!({})))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.call(
            Method::PATCH,
            "/users/nobody",
            Some(&admin),
            Some(json!({"disabled": true}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.call(Method::DELETE, "/users/nobody", Some(&admin), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // Delete ends sessions.
    let (status, _) = app
        .call(Method::DELETE, "/users/gus", Some(&admin), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        app.get("/auth/me", Some(&gus)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (_, users) = app.get("/users", Some(&admin)).await;
    assert_eq!(users["users"].as_array().unwrap().len(), 1);
    let listed = &users["users"][0];
    assert!(listed.get("pw_hash").is_none() && listed.get("password").is_none());

    // Audit trail.
    let entries = app.audit(&admin, "action=user.*&limit=100").await;
    let actions: Vec<&str> = entries
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions.iter().filter(|a| **a == "user.create").count(), 1);
    assert_eq!(actions.iter().filter(|a| **a == "user.update").count(), 4);
    assert_eq!(actions.iter().filter(|a| **a == "user.delete").count(), 1);
    assert!(entries
        .iter()
        .all(|e| e["user"] == ADMIN && e["result"] == "ok"));
    let reset = entries
        .iter()
        .find(|e| e["detail"]["password_reset"] == true)
        .unwrap();
    assert_eq!(reset["target"], "Gus");

    // Nothing secret anywhere in the audit table or the sessions table.
    let everything: Vec<String> = sqlx::query_scalar(
        "SELECT user || action || IFNULL(target,'') || detail || result FROM hmi_audit",
    )
    .fetch_all(app.state.pool())
    .await
    .unwrap();
    for secret in [
        "gus-secret-1",
        "gus-secret-2",
        ADMIN_PW,
        gus.as_str(),
        admin.as_str(),
    ] {
        assert!(
            everything.iter().all(|row| !row.contains(secret)),
            "leaked {secret}"
        );
    }
}

#[tokio::test]
async fn self_protection_and_last_admin() {
    let app = app().await;
    let admin = app.admin_token().await;

    // Nobody changes their own roles, disables or deletes themselves.
    let patch =
        |body: Value| app.call(Method::PATCH, "/users/root-admin", Some(&admin), Some(body));
    assert_eq!(
        patch(json!({"roles": ["viewer"]})).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        patch(json!({"disabled": true})).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        patch(json!({"password": "brand-new-pw-1"})).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.call(Method::DELETE, "/users/root-admin", Some(&admin), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // Re-sending the same roles is not a change.
    assert_eq!(
        patch(json!({"roles": ["useradmin", "sysadmin"]})).await.0,
        StatusCode::OK
    );

    // A second administrator can remove the first; the survivor then cannot be removed or
    // demoted by anybody else because nobody else holds user.admin.
    app.create(&admin, "second", "second-pass-1", &["useradmin"])
        .await;
    let second = app.token("second", "second-pass-1").await;
    assert_eq!(
        app.call(Method::DELETE, "/users/root-admin", Some(&second), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.call(Method::DELETE, "/users/second", Some(&second), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, users) = app.get("/users", Some(&second)).await;
    assert_eq!(users["users"].as_array().unwrap().len(), 1);
    // The audit log survives deleting its author.
    let entries = app.audit(&second, "action=user.delete").await;
    assert_eq!(entries.len(), 1);
}

#[tokio::test]
async fn changing_your_own_password() {
    let app = app().await;
    let admin = app.admin_token().await;
    let other_device = app.admin_token().await;

    let new = |old: &str, new: &str| json!({"old": old, "new": new});
    assert_eq!(
        app.post(
            "/auth/password",
            Some(&admin),
            new("not-the-pass-1", "fresh-pass-123")
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.post("/auth/password", Some(&admin), new(ADMIN_PW, "short"))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.post("/auth/password", Some(&admin), new(ADMIN_PW, ADMIN_PW))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.post("/auth/password", None, new(ADMIN_PW, "fresh-pass-123"))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(
        app.post(
            "/auth/password",
            Some(&admin),
            new(ADMIN_PW, "fresh-pass-123")
        )
        .await
        .0,
        StatusCode::OK
    );
    // This session stays, others end.
    assert_eq!(app.get("/auth/me", Some(&admin)).await.0, StatusCode::OK);
    assert_eq!(
        app.get("/auth/me", Some(&other_device)).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(app.login(ADMIN, ADMIN_PW).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(app.login(ADMIN, "fresh-pass-123").await.0, StatusCode::OK);

    let entries = app.audit(&admin, "action=auth.password").await;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries.iter().filter(|e| e["result"] == "fail").count(), 1);
}

#[tokio::test]
async fn audit_filters() {
    let app = app().await;
    let admin = app.admin_token().await;
    app.create(&admin, "hal", "hal-pass-123", &["viewer"]).await;
    app.login("hal", "wrong-pass-1").await;

    let all = app.audit(&admin, "limit=500").await;
    // newest first
    let ids: Vec<i64> = all.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] > w[1]));
    assert_eq!(app.audit(&admin, "limit=2").await.len(), 2);
    assert_eq!(app.audit(&admin, "user=HAL").await.len(), 1);
    assert_eq!(app.audit(&admin, "action=auth.login").await.len(), 2);
    assert_eq!(app.audit(&admin, "action=auth.*").await.len(), 3); // bootstrap + 2 logins
    assert!(app
        .audit(&admin, "from=2999-01-01T00:00:00Z")
        .await
        .is_empty());
    assert_eq!(
        app.audit(
            &admin,
            "from=2000-01-01T00:00:00Z&to=2999-01-01T00:00:00Z&limit=500"
        )
        .await
        .len(),
        all.len()
    );
    assert_eq!(
        app.get("/audit?from=yesterday", Some(&admin)).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn audit_sink_persists_publishes_and_fails_loudly() {
    let app = app().await;
    let mut events = app.state.bus().subscribe();
    let sink = app.state.audit();
    let entry = AuditEntry {
        at: chrono::Utc::now(),
        user: "tester".into(),
        action: "ops.commit".into(),
        target: Some("FV1001".into()),
        detail: json!({"old": 1.0, "new": 2.0}),
        result: "ok".into(),
    };
    sink.record(entry.clone()).await.unwrap();
    match events.recv().await.unwrap() {
        HmiEvent::Audit { payload } => {
            assert_eq!(payload["action"], "ops.commit");
            assert_eq!(payload["detail"]["new"], 2.0);
        }
        other => panic!("unexpected event {other:?}"),
    }
    let admin = app.admin_token().await;
    let entries = app.audit(&admin, "action=ops.commit").await;
    assert_eq!(entries[0]["target"], "FV1001");
    assert_eq!(entries[0]["detail"]["old"], 1.0);

    // A broken audit store must surface as an error (callers abort the write on it).
    sqlx::query("DROP TABLE hmi_audit")
        .execute(app.state.pool())
        .await
        .unwrap();
    assert!(sink.record(entry).await.is_err());
}

#[tokio::test]
async fn login_without_a_working_audit_log_issues_no_session() {
    let app = app().await;
    sqlx::query("DROP TABLE hmi_audit")
        .execute(app.state.pool())
        .await
        .unwrap();
    let (status, _) = app.login(ADMIN, ADMIN_PW).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hmi_session")
        .fetch_one(app.state.pool())
        .await
        .unwrap();
    assert_eq!(sessions, 0);
}
