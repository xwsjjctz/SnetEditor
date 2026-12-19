//! Trend groups: named pen sets (tags, colours, Y ranges) kept per user, optionally shared.
//! Table `hmi_trend_group`.

use super::HistoryService;
use crate::core::{ApiError, Capability, Principal, PrincipalSource, TagRegistry};
use crate::HmiState;
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};

const MAX_NAME_CHARS: usize = 100;
const MAX_PENS: usize = 64;
const MAX_GROUPS_PER_OWNER: i64 = 200;
const MAX_SPAN_SECONDS: i64 = 366 * 86_400;

pub(super) async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        "create table if not exists hmi_trend_group (\
             id integer primary key autoincrement, \
             owner text not null, \
             name text not null, \
             pens text not null, \
             span_seconds integer, \
             shared integer not null default 0 check (shared in (0, 1)), \
             created_at text not null, \
             updated_at text not null\
         )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "create unique index if not exists idx_hmi_trend_group_owner_name \
         on hmi_trend_group (owner, name collate nocase)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "create index if not exists idx_hmi_trend_group_shared on hmi_trend_group (shared)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Pen {
    pub tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct GroupRequest {
    name: Option<String>,
    pens: Option<Vec<Pen>>,
    /// `null` on a PUT keeps the stored value, so clearing is `0`.
    span_seconds: Option<i64>,
    shared: Option<bool>,
}

struct Group {
    id: i64,
    owner: String,
    name: String,
    pens: Vec<Pen>,
    span_seconds: Option<i64>,
    shared: bool,
    created_at: String,
    updated_at: String,
}

impl Group {
    fn from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Self, ApiError> {
        let pens: String = row.try_get("pens")?;
        Ok(Self {
            id: row.try_get("id")?,
            owner: row.try_get("owner")?,
            name: row.try_get("name")?,
            pens: serde_json::from_str(&pens)
                .map_err(|e| ApiError::internal(format!("stored trend group is damaged: {e}")))?,
            span_seconds: row.try_get("span_seconds")?,
            shared: row.try_get::<i64, _>("shared")? != 0,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    fn json(&self, viewer: &Principal) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "owner": self.owner,
            "mine": is_owner(viewer, &self.owner),
            "shared": self.shared,
            "span_seconds": self.span_seconds,
            "pens": self.pens,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }
}

/// Only a logged-in session owns groups; a read token or anonymous loopback caller only ever
/// sees the shared ones.
fn is_owner(principal: &Principal, owner: &str) -> bool {
    principal.source == PrincipalSource::Session && principal.user == owner
}

fn clean_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::bad_request(format!(
            "name must be 1..={MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

fn valid_color(color: &str) -> bool {
    color.strip_prefix('#').is_some_and(|hex| {
        matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit())
    })
}

/// Pens with registry tag names; unknown tags, bad colours or ranges are 400.
fn clean_pens(pens: Vec<Pen>, registry: &TagRegistry) -> Result<Vec<Pen>, ApiError> {
    if pens.is_empty() || pens.len() > MAX_PENS {
        return Err(ApiError::bad_request(format!(
            "pens must hold 1..={MAX_PENS} entries"
        )));
    }
    let mut unknown = Vec::new();
    let mut out: Vec<Pen> = Vec::new();
    for pen in pens {
        let Some(tag) = registry.by_name(&pen.tag) else {
            unknown.push(pen.tag);
            continue;
        };
        if out.iter().any(|p| p.tag == tag.name) {
            return Err(ApiError::bad_request(format!(
                "tag {} appears twice in pens",
                tag.name
            )));
        }
        if let Some(color) = &pen.color {
            if !valid_color(color) {
                return Err(ApiError::bad_request(format!(
                    "color {color:?} must look like #RRGGBB"
                )));
            }
        }
        for (label, value) in [("min", pen.min), ("max", pen.max)] {
            if value.is_some_and(|v| !v.is_finite()) {
                return Err(ApiError::bad_request(format!("{label} must be a number")));
            }
        }
        if let (Some(min), Some(max)) = (pen.min, pen.max) {
            if min >= max {
                return Err(ApiError::bad_request(format!(
                    "pen {}: min must be below max",
                    tag.name
                )));
            }
        }
        out.push(Pen {
            tag: tag.name.clone(),
            ..pen
        });
    }
    if !unknown.is_empty() {
        return Err(ApiError::bad_request(format!(
            "unknown tag(s): {}",
            unknown.join(", ")
        )));
    }
    Ok(out)
}

fn clean_span(span: i64) -> Result<Option<i64>, ApiError> {
    match span {
        0 => Ok(None),
        1..=MAX_SPAN_SECONDS => Ok(Some(span)),
        _ => Err(ApiError::bad_request(format!(
            "span_seconds must be 1..={MAX_SPAN_SECONDS} (0 clears it)"
        ))),
    }
}

async fn load(pool: &SqlitePool, id: i64) -> Result<Group, ApiError> {
    let row = sqlx::query("select * from hmi_trend_group where id = ?1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("trend group {id} does not exist")))?;
    Group::from_row(&row)
}

/// The group when `principal` may change it; others get 404 for a private group of someone
/// else (its existence is not theirs to know) and 403 for a shared one.
async fn owned(pool: &SqlitePool, principal: &Principal, id: i64) -> Result<Group, ApiError> {
    let group = load(pool, id).await?;
    if is_owner(principal, &group.owner) {
        Ok(group)
    } else if group.shared {
        Err(ApiError::forbidden(
            "only the owner can change a shared trend group",
        ))
    } else {
        Err(ApiError::not_found(format!(
            "trend group {id} does not exist"
        )))
    }
}

async fn name_taken(
    pool: &SqlitePool,
    owner: &str,
    name: &str,
    except: Option<i64>,
) -> Result<bool, ApiError> {
    let taken: i64 = sqlx::query_scalar(
        "select count(*) from hmi_trend_group \
         where owner = ?1 and name = ?2 collate nocase and id <> ?3",
    )
    .bind(owner)
    .bind(name)
    .bind(except.unwrap_or(-1))
    .fetch_one(pool)
    .await?;
    Ok(taken > 0)
}

/// Own groups plus the groups other users shared, own first.
pub(super) async fn list(
    State(state): State<HmiState>,
    principal: Principal,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let svc: &HistoryService = state.history();
    let rows = sqlx::query(
        "select * from hmi_trend_group \
         where shared = 1 or (?1 = 1 and owner = ?2) \
         order by (owner = ?2) desc, name collate nocase, id",
    )
    .bind(i64::from(principal.source == PrincipalSource::Session))
    .bind(&principal.user)
    .fetch_all(&svc.pool)
    .await?;
    let groups = rows
        .iter()
        .map(|row| Group::from_row(row).map(|g| g.json(&principal)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(json!({ "groups": groups })))
}

pub(super) async fn create(
    State(state): State<HmiState>,
    principal: Principal,
    Json(request): Json<GroupRequest>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    principal.require(Capability::View)?;
    principal.require_session()?;
    let svc: &HistoryService = state.history();
    let name = clean_name(
        request
            .name
            .as_deref()
            .ok_or_else(|| ApiError::bad_request("name is required"))?,
    )?;
    let pens = clean_pens(
        request
            .pens
            .ok_or_else(|| ApiError::bad_request("pens is required"))?,
        &svc.registry,
    )?;
    let span = request.span_seconds.map(clean_span).transpose()?.flatten();
    let owned_count: i64 =
        sqlx::query_scalar("select count(*) from hmi_trend_group where owner = ?1")
            .bind(&principal.user)
            .fetch_one(&svc.pool)
            .await?;
    if owned_count >= MAX_GROUPS_PER_OWNER {
        return Err(ApiError::conflict(format!(
            "at most {MAX_GROUPS_PER_OWNER} trend groups per user"
        )));
    }
    if name_taken(&svc.pool, &principal.user, &name, None).await? {
        return Err(ApiError::conflict(format!(
            "you already have a trend group named {name:?}"
        )));
    }
    let now = Utc::now().to_rfc3339();
    let id = sqlx::query(
        "insert into hmi_trend_group (owner, name, pens, span_seconds, shared, created_at, updated_at) \
         values (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
    )
    .bind(&principal.user)
    .bind(&name)
    .bind(serde_json::to_string(&pens).map_err(|e| ApiError::internal(e.to_string()))?)
    .bind(span)
    .bind(i64::from(request.shared.unwrap_or(false)))
    .bind(&now)
    .execute(&svc.pool)
    .await?
    .last_insert_rowid();
    let group = load(&svc.pool, id).await?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(group.json(&principal)),
    ))
}

/// Partial update: only the fields present change.
pub(super) async fn update(
    State(state): State<HmiState>,
    principal: Principal,
    Path(id): Path<i64>,
    Json(request): Json<GroupRequest>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    principal.require_session()?;
    let svc: &HistoryService = state.history();
    let mut group = owned(&svc.pool, &principal, id).await?;
    if let Some(name) = request.name.as_deref() {
        group.name = clean_name(name)?;
        if name_taken(&svc.pool, &group.owner, &group.name, Some(id)).await? {
            return Err(ApiError::conflict(format!(
                "you already have a trend group named {:?}",
                group.name
            )));
        }
    }
    if let Some(pens) = request.pens {
        group.pens = clean_pens(pens, &svc.registry)?;
    }
    if let Some(span) = request.span_seconds {
        group.span_seconds = clean_span(span)?;
    }
    if let Some(shared) = request.shared {
        group.shared = shared;
    }
    sqlx::query(
        "update hmi_trend_group set name = ?2, pens = ?3, span_seconds = ?4, shared = ?5, updated_at = ?6 \
         where id = ?1",
    )
    .bind(id)
    .bind(&group.name)
    .bind(serde_json::to_string(&group.pens).map_err(|e| ApiError::internal(e.to_string()))?)
    .bind(group.span_seconds)
    .bind(i64::from(group.shared))
    .bind(Utc::now().to_rfc3339())
    .execute(&svc.pool)
    .await?;
    Ok(Json(load(&svc.pool, id).await?.json(&principal)))
}

pub(super) async fn delete(
    State(state): State<HmiState>,
    principal: Principal,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    principal.require_session()?;
    let svc: &HistoryService = state.history();
    owned(&svc.pool, &principal, id).await?;
    sqlx::query("delete from hmi_trend_group where id = ?1")
        .bind(id)
        .execute(&svc.pool)
        .await?;
    Ok(Json(json!({ "deleted": id })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::synthetic_registry;

    fn pen(tag: &str) -> Pen {
        Pen {
            tag: tag.into(),
            color: None,
            min: None,
            max: None,
        }
    }

    #[test]
    fn pens_are_validated_against_the_registry() {
        let registry = synthetic_registry();
        let ok = clean_pens(vec![pen("fv1001"), pen("TI1001.AV")], &registry).unwrap();
        assert_eq!(ok[0].tag, "FV1001", "stored under the registry spelling");
        assert_eq!(ok[1].tag, "TI1001");
        assert!(clean_pens(vec![], &registry).is_err());
        assert!(clean_pens(vec![pen("NOPE")], &registry).is_err());
        assert!(clean_pens(vec![pen("FV1001"), pen("fv1001")], &registry).is_err());
        let mut bad = pen("FV1001");
        bad.color = Some("red".into());
        assert!(clean_pens(vec![bad], &registry).is_err());
        let mut inverted = pen("FV1001");
        (inverted.min, inverted.max) = (Some(5.0), Some(5.0));
        assert!(clean_pens(vec![inverted], &registry).is_err());
        let mut fine = pen("FV1001");
        (fine.color, fine.min, fine.max) = (Some("#1f77b4".into()), Some(0.0), Some(100.0));
        assert!(clean_pens(vec![fine], &registry).is_ok());
    }

    #[test]
    fn colours_names_and_spans() {
        assert!(valid_color("#abc") && valid_color("#A1B2C3") && valid_color("#11223344"));
        assert!(!valid_color("abc") && !valid_color("#12345") && !valid_color("#gggggg"));
        assert!(clean_name("  ").is_err());
        assert_eq!(clean_name(" 反应釜 ").unwrap(), "反应釜");
        assert_eq!(clean_span(0).unwrap(), None);
        assert_eq!(clean_span(3600).unwrap(), Some(3600));
        assert!(clean_span(-1).is_err() && clean_span(MAX_SPAN_SECONDS + 1).is_err());
    }
}
