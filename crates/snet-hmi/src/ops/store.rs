//! Persistence of operations (`hmi_op`): one row per prepared operation, updated as it moves
//! through `prepared` → `executing` → `done` / `failed`, or ends as `expired` / `abandoned`.
//!
//! The table is a log for `GET /ops/recent`; the authoritative record of a write is the audit
//! log. Failures to update a row after the controller was already written are logged, not fatal.

use super::model::Plan;
use crate::core::ApiError;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};

pub async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS hmi_op (
            id           TEXT PRIMARY KEY,
            user         TEXT NOT NULL,
            target       TEXT NOT NULL,
            operation    TEXT NOT NULL,
            value        REAL,
            steps        TEXT NOT NULL,
            confirm      TEXT NOT NULL,
            origin       TEXT,
            state        TEXT NOT NULL,
            result       TEXT,
            created_at   TEXT NOT NULL,
            expires_at   TEXT NOT NULL,
            committed_at TEXT,
            finished_at  TEXT
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS hmi_op_created ON hmi_op (created_at)")
        .execute(pool)
        .await?;
    Ok(())
}

/// Operations that were still open when the previous process ended can never be committed or
/// finished now; mark them so the history does not show them as live.
pub async fn close_stale(pool: &SqlitePool) -> Result<(), ApiError> {
    sqlx::query("UPDATE hmi_op SET state = 'abandoned' WHERE state = 'prepared'")
        .execute(pool)
        .await?;
    sqlx::query(
        "UPDATE hmi_op SET state = 'interrupted', result = COALESCE(result, 'process ended while executing') WHERE state = 'executing'",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn insert_prepared(
    pool: &SqlitePool,
    id: &str,
    user: &str,
    plan: &Plan,
    origin: Option<&str>,
    created: DateTime<Utc>,
    expires: DateTime<Utc>,
) -> Result<(), ApiError> {
    let steps =
        serde_json::to_string(&plan.steps).map_err(|e| ApiError::internal(e.to_string()))?;
    sqlx::query(
        "INSERT INTO hmi_op (id, user, target, operation, value, steps, confirm, origin, state, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'prepared', ?, ?)",
    )
    .bind(id)
    .bind(user)
    .bind(&plan.target)
    .bind(&plan.operation)
    .bind(plan.value)
    .bind(steps)
    .bind(plan.confirm.as_str())
    .bind(origin)
    .bind(created.to_rfc3339())
    .bind(expires.to_rfc3339())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn mark_executing(pool: &SqlitePool, id: &str, at: DateTime<Utc>) {
    let outcome =
        sqlx::query("UPDATE hmi_op SET state = 'executing', committed_at = ? WHERE id = ?")
            .bind(at.to_rfc3339())
            .bind(id)
            .execute(pool)
            .await;
    if let Err(error) = outcome {
        tracing::warn!(op = id, %error, "hmi_op: could not mark executing");
    }
}

pub async fn mark_finished(
    pool: &SqlitePool,
    id: &str,
    state: &str,
    result: &Value,
    at: DateTime<Utc>,
) {
    let outcome =
        sqlx::query("UPDATE hmi_op SET state = ?, result = ?, finished_at = ? WHERE id = ?")
            .bind(state)
            .bind(result.to_string())
            .bind(at.to_rfc3339())
            .bind(id)
            .execute(pool)
            .await;
    if let Err(error) = outcome {
        tracing::warn!(op = id, %error, "hmi_op: could not store result");
    }
}

pub async fn mark_expired(pool: &SqlitePool, id: &str, at: DateTime<Utc>) {
    let outcome = sqlx::query(
        "UPDATE hmi_op SET state = 'expired', finished_at = ? WHERE id = ? AND state = 'prepared'",
    )
    .bind(at.to_rfc3339())
    .bind(id)
    .execute(pool)
    .await;
    if let Err(error) = outcome {
        tracing::warn!(op = id, %error, "hmi_op: could not mark expired");
    }
}

pub async fn recent(pool: &SqlitePool, limit: i64) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, user, target, operation, value, steps, confirm, origin, state, result,
                created_at, expires_at, committed_at, finished_at
         FROM hmi_op ORDER BY created_at DESC, rowid DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let parse = |text: Option<String>| -> Value {
        text.map(|text| serde_json::from_str(&text).unwrap_or(Value::String(text)))
            .unwrap_or(Value::Null)
    };
    Ok(rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "user": row.get::<String, _>("user"),
                "target": row.get::<String, _>("target"),
                "operation": row.get::<String, _>("operation"),
                "value": row.get::<Option<f64>, _>("value"),
                "steps": parse(row.get::<Option<String>, _>("steps")),
                "confirm": row.get::<String, _>("confirm"),
                "origin": row.get::<Option<String>, _>("origin"),
                "state": row.get::<String, _>("state"),
                "result": parse(row.get::<Option<String>, _>("result")),
                "created_at": row.get::<String, _>("created_at"),
                "expires_at": row.get::<String, _>("expires_at"),
                "committed_at": row.get::<Option<String>, _>("committed_at"),
                "finished_at": row.get::<Option<String>, _>("finished_at"),
            })
        })
        .collect())
}
