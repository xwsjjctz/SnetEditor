//! SQLite persistence of the alarm module: `hmi_alarm_event` (history) and `hmi_alarm_state`
//! (per-tag shelve / suppress / out-of-service, surviving restarts).

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};

pub async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS hmi_alarm_event (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            alarm_id INTEGER,
            at_ms INTEGER NOT NULL,
            tag TEXT NOT NULL,
            station INTEGER NOT NULL,
            idx INTEGER NOT NULL,
            action TEXT NOT NULL,
            kind TEXT,
            level INTEGER,
            value REAL,
            limit_value REAL,
            user TEXT,
            source TEXT,
            detail TEXT
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS hmi_alarm_event_at ON hmi_alarm_event (at_ms)")
        .execute(pool)
        .await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS hmi_alarm_event_tag ON hmi_alarm_event (tag, at_ms)")
        .execute(pool)
        .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS hmi_alarm_state (
            station INTEGER NOT NULL,
            idx INTEGER NOT NULL,
            state TEXT NOT NULL,
            tag TEXT NOT NULL,
            until_ms INTEGER,
            reason TEXT NOT NULL DEFAULT '',
            user TEXT NOT NULL DEFAULT '',
            since_ms INTEGER NOT NULL,
            PRIMARY KEY (station, idx, state)
        )",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// One row of `hmi_alarm_event`.
#[derive(Clone, Debug)]
pub struct EventRow {
    pub alarm_id: Option<u64>,
    pub at_ms: i64,
    pub tag: String,
    pub station: u8,
    pub index: u16,
    pub action: &'static str,
    pub kind: Option<&'static str>,
    pub level: Option<u8>,
    pub value: Option<f64>,
    pub limit: Option<f64>,
    pub user: Option<String>,
    pub source: Option<&'static str>,
    pub detail: Value,
}

pub fn rfc3339(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

impl EventRow {
    /// JSON shape shared by the history endpoint and the bus payload.
    pub fn to_json(&self, id: Option<i64>) -> Value {
        let kind = self.kind.and_then(super::AlarmKind::from_key);
        json!({
            "id": id,
            "alarm_id": self.alarm_id,
            "at": rfc3339(self.at_ms),
            "tag": self.tag,
            "station": self.station,
            "index": self.index,
            "action": self.action,
            "kind": self.kind,
            "kind_zh": kind.map(super::AlarmKind::name_zh),
            "level": self.level,
            "level_zh": self.level.map(|level| snet_protocol::alarm_config::AlarmLevel::from_code(level).name_zh()),
            "value": self.value,
            "limit": self.limit,
            "user": self.user,
            "source": self.source,
            "detail": self.detail,
        })
    }
}

pub async fn insert_event(pool: &SqlitePool, row: &EventRow) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO hmi_alarm_event
            (alarm_id, at_ms, tag, station, idx, action, kind, level, value, limit_value, user, source, detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )
    .bind(row.alarm_id.map(|id| id as i64))
    .bind(row.at_ms)
    .bind(&row.tag)
    .bind(i64::from(row.station))
    .bind(i64::from(row.index))
    .bind(row.action)
    .bind(row.kind)
    .bind(row.level.map(i64::from))
    .bind(row.value)
    .bind(row.limit)
    .bind(row.user.as_deref())
    .bind(row.source)
    .bind(row.detail.to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Largest alarm id used so far (0 when the history is empty).
pub async fn max_alarm_id(pool: &SqlitePool) -> Result<u64, sqlx::Error> {
    let max: Option<i64> = sqlx::query_scalar("SELECT MAX(alarm_id) FROM hmi_alarm_event")
        .fetch_one(pool)
        .await?;
    Ok(max.unwrap_or(0).max(0) as u64)
}

/// Action of the newest `raise` / `present` / `ack` / `return` event of this point and kind.
pub async fn last_action(
    pool: &SqlitePool,
    station: u8,
    index: u16,
    kind: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT action FROM hmi_alarm_event
         WHERE station = ?1 AND idx = ?2 AND kind = ?3
           AND action IN ('raise', 'present', 'ack', 'return')
         ORDER BY at_ms DESC, id DESC LIMIT 1",
    )
    .bind(i64::from(station))
    .bind(i64::from(index))
    .bind(kind)
    .fetch_optional(pool)
    .await
}

#[derive(Clone, Debug, Default)]
pub struct HistoryQuery {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub tag: Option<String>,
    pub action: Option<String>,
    pub limit: i64,
}

/// Newest first.
pub async fn query_history(
    pool: &SqlitePool,
    query: &HistoryQuery,
) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, alarm_id, at_ms, tag, station, idx, action, kind, level, value, limit_value,
                user, source, detail
         FROM hmi_alarm_event
         WHERE (?1 IS NULL OR at_ms >= ?1)
           AND (?2 IS NULL OR at_ms <= ?2)
           AND (?3 IS NULL OR tag = ?3 COLLATE NOCASE)
           AND (?4 IS NULL OR action = ?4)
         ORDER BY at_ms DESC, id DESC
         LIMIT ?5",
    )
    .bind(query.from_ms)
    .bind(query.to_ms)
    .bind(query.tag.as_deref())
    .bind(query.action.as_deref())
    .bind(query.limit)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let at_ms: i64 = row.try_get("at_ms")?;
        let level: Option<i64> = row.try_get("level")?;
        let kind: Option<String> = row.try_get("kind")?;
        let kind_enum = kind.as_deref().and_then(super::AlarmKind::from_key);
        let detail: Option<String> = row.try_get("detail")?;
        out.push(json!({
            "id": row.try_get::<i64, _>("id")?,
            "alarm_id": row.try_get::<Option<i64>, _>("alarm_id")?,
            "at": rfc3339(at_ms),
            "tag": row.try_get::<String, _>("tag")?,
            "station": row.try_get::<i64, _>("station")?,
            "index": row.try_get::<i64, _>("idx")?,
            "action": row.try_get::<String, _>("action")?,
            "kind": kind,
            "kind_zh": kind_enum.map(super::AlarmKind::name_zh),
            "level": level,
            "level_zh": level.map(|level| snet_protocol::alarm_config::AlarmLevel::from_code(level as u8).name_zh()),
            "value": row.try_get::<Option<f64>, _>("value")?,
            "limit": row.try_get::<Option<f64>, _>("limit_value")?,
            "user": row.try_get::<Option<String>, _>("user")?,
            "source": row.try_get::<Option<String>, _>("source")?,
            "detail": detail
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or(Value::Null),
        }));
    }
    Ok(out)
}

/// A persisted tag state.
#[derive(Clone, Debug)]
pub struct StateRow {
    pub station: u8,
    pub index: u16,
    pub state: String,
    pub tag: String,
    pub until_ms: Option<i64>,
    pub reason: String,
    pub user: String,
    pub since_ms: i64,
}

pub async fn load_states(pool: &SqlitePool) -> Result<Vec<StateRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT station, idx, state, tag, until_ms, reason, user, since_ms FROM hmi_alarm_state",
    )
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(StateRow {
                station: row.try_get::<i64, _>("station")? as u8,
                index: row.try_get::<i64, _>("idx")? as u16,
                state: row.try_get("state")?,
                tag: row.try_get("tag")?,
                until_ms: row.try_get("until_ms")?,
                reason: row.try_get("reason")?,
                user: row.try_get("user")?,
                since_ms: row.try_get("since_ms")?,
            })
        })
        .collect()
}

pub async fn upsert_state(pool: &SqlitePool, row: &StateRow) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR REPLACE INTO hmi_alarm_state
            (station, idx, state, tag, until_ms, reason, user, since_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .bind(i64::from(row.station))
    .bind(i64::from(row.index))
    .bind(&row.state)
    .bind(&row.tag)
    .bind(row.until_ms)
    .bind(&row.reason)
    .bind(&row.user)
    .bind(row.since_ms)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_state(
    pool: &SqlitePool,
    station: u8,
    index: u16,
    state: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM hmi_alarm_state WHERE station = ?1 AND idx = ?2 AND state = ?3")
        .bind(i64::from(station))
        .bind(i64::from(index))
        .bind(state)
        .execute(pool)
        .await?;
    Ok(())
}
