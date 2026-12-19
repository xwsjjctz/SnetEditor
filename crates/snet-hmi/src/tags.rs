//! Tag registry built from the engineering project, and `GET /tags`.
//!
//! Read-only: the registry is built once at start-up from the point table, `alarm.db` and
//! `dgrp.db` of the project (design §5).

use crate::core::{ApiError, Capability, IoLink, Principal, Tag, TagId, TagRegistry, ValueKind};
use crate::{HmiConfig, HmiState};
use anyhow::Context;
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use snet_protocol::{
    alarm_config::{read_alarm_db, AlarmRecord, AlarmSettings},
    parse_project_directory,
    project_points::read_point_groups,
    ProjectValueType,
};
use std::collections::HashMap;

/// Default and maximum page size of `GET /tags`.
const DEFAULT_LIMIT: usize = 500;
const MAX_LIMIT: usize = 20_000;

/// Build the registry from `config.project` (point table, ranges, units, I/O links, point
/// groups, alarm summary). No project = empty registry. A project that cannot be parsed is an
/// error: the service must not start with a silently empty point table.
pub fn registry_from_project(config: &HmiConfig) -> anyhow::Result<TagRegistry> {
    let Some(project) = &config.project else {
        return Ok(TagRegistry::default());
    };
    let unit_catalog = config
        .system_dir
        .as_ref()
        .map(|dir| dir.join("unit_0.ut"))
        .filter(|path| path.is_file());
    let catalog = parse_project_directory(project, unit_catalog.as_deref())
        .with_context(|| format!("parsing the engineering project {}", project.display()))?;

    if let Some(wanted) = &config.data_directory {
        if !wanted.eq_ignore_ascii_case(&catalog.data_directory) {
            // `parse_project_directory` picks the station with the largest point table; the
            // alarm and group files must come from the same station as the points.
            tracing::warn!(
                wanted = %wanted,
                used = %catalog.data_directory,
                "configured data directory differs from the station the point table was read from"
            );
        }
    }
    let rdb = project.join(&catalog.data_directory).join("rdb");

    let alarm_path = rdb.join("alarm.db");
    let alarms: HashMap<u16, AlarmRecord> = if alarm_path.is_file() {
        read_alarm_db(&alarm_path)?
            .by_index()
            .into_iter()
            .map(|(index, record)| (index, *record))
            .collect()
    } else {
        HashMap::new()
    };

    let mut group_of: HashMap<u16, String> = HashMap::new();
    for group in read_point_groups(&rdb)? {
        for member in group.members {
            group_of.entry(member).or_insert_with(|| group.name.clone());
        }
    }

    let tags = catalog
        .points
        .iter()
        .map(|point| {
            let range = match (point.engineering_low, point.engineering_high) {
                (Some(low), Some(high)) => Some((f64::from(low), f64::from(high))),
                _ => None,
            };
            let io = match (point.module_address, point.channel) {
                (Some(slot), Some(channel)) => Some(IoLink { slot, channel }),
                _ => None,
            };
            Tag {
                id: TagId {
                    station: point.station,
                    index: point.packed_index,
                },
                name: point.tag.clone(),
                comment: point.comment.clone(),
                unit: point.unit.clone(),
                kind: match point.value_type {
                    ProjectValueType::Float32 => ValueKind::Float,
                    ProjectValueType::Int32 => ValueKind::Int,
                    ProjectValueType::Unknown => ValueKind::Other,
                },
                range,
                io,
                group: group_of.get(&point.packed_index).cloned(),
                info_id: point.info_id,
                alarm: alarms
                    .get(&point.packed_index)
                    .map(|record| alarm_summary(record, point.value_type)),
            }
        })
        .collect();
    Ok(TagRegistry::new(tags))
}

/// `f32` as the shortest decimal that reads back to the same `f32` (no `0.1 -> 0.10000000149`).
fn short_f32(value: f32) -> Value {
    value
        .to_string()
        .parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map_or(Value::Null, Value::Number)
}

fn opt_f32(value: Option<f32>) -> Value {
    value.map_or(Value::Null, short_f32)
}

/// Compact alarm configuration of one point:
/// analog `{"kind":"analog","level","high_high","high","low","low_low","deviation","deadband"}`
/// (a limit is `null` unless its enable bit is set), switch
/// `{"kind":"switch","level","switch_type":"on"|"off"|"change"|null}`.
fn alarm_summary(record: &AlarmRecord, value_type: ProjectValueType) -> Value {
    let level = record.level();
    let level_json =
        json!({"level": format!("{level:?}").to_lowercase(), "level_code": level as u8});
    let mut summary = match record.settings(value_type) {
        AlarmSettings::Analog(analog) => json!({
            "kind": "analog",
            "high_high": opt_f32(analog.high_high),
            "high": opt_f32(analog.high),
            "low": opt_f32(analog.low),
            "low_low": opt_f32(analog.low_low),
            "deviation": opt_f32(analog.deviation),
            "deadband": short_f32(analog.deadband),
        }),
        AlarmSettings::Switch(switch_type) => json!({
            "kind": "switch",
            "switch_type": switch_type.map(|kind| format!("{kind:?}").to_lowercase()),
        }),
        AlarmSettings::Other => json!({"kind": "other"}),
    };
    if let (Some(target), Some(extra)) = (summary.as_object_mut(), level_json.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    summary
}

pub fn routes() -> Router<HmiState> {
    Router::new()
        .route("/tags", get(list_tags))
        .route("/tags/{name}", get(get_tag))
}

#[derive(Debug, Default, Deserialize)]
struct TagsQuery {
    q: Option<String>,
    group: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

/// `GET /tags?q=&group=&limit=&offset=` — `q` is a case-insensitive substring of the tag name
/// or comment, `group` an exact (case-insensitive) point group name.
/// Response: `{"total", "offset", "limit", "tags": [Tag…]}` (`total` counts all matches).
async fn list_tags(
    State(state): State<HmiState>,
    principal: Principal,
    Query(query): Query<TagsQuery>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let needle = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_lowercase);
    let group = query
        .group
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    let offset = query.offset.unwrap_or(0);

    let matches = |tag: &&Tag| {
        if let Some(group) = group {
            if !tag
                .group
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(group))
            {
                return false;
            }
        }
        if let Some(needle) = &needle {
            let in_name = tag.name.to_lowercase().contains(needle);
            let in_comment = tag
                .comment
                .as_deref()
                .is_some_and(|comment| comment.to_lowercase().contains(needle));
            if !in_name && !in_comment {
                return false;
            }
        }
        true
    };
    let all = state.registry().all();
    let total = all.iter().filter(matches).count();
    let page: Vec<&Tag> = all
        .iter()
        .filter(matches)
        .skip(offset)
        .take(limit)
        .collect();
    Ok(Json(json!({
        "total": total,
        "offset": offset,
        "limit": limit,
        "tags": page,
    })))
}

/// `GET /tags/{name}` — one tag (case-insensitive, optional `.AV`), 404 when unknown.
async fn get_tag(
    State(state): State<HmiState>,
    principal: Principal,
    Path(name): Path<String>,
) -> Result<Json<Tag>, ApiError> {
    principal.require(Capability::View)?;
    state
        .registry()
        .by_name(&name)
        .cloned()
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("unknown tag {name}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::alarm_config::{MASK_HIGH, MASK_LOW};

    fn record(mask: u16, level_word: u16) -> AlarmRecord {
        AlarmRecord {
            index: 1,
            system: false,
            reserved_02: 0,
            mask,
            level_word,
            reserved_08: 0,
            reserved_0a: 0,
            high_high: 90.0,
            high: 80.1,
            low: 20.0,
            low_low: 10.0,
            deviation: 1.0,
            deadband: 0.5,
            reserved_24: 0,
        }
    }

    #[test]
    fn analog_summary_lists_only_enabled_limits() {
        let summary = alarm_summary(&record(MASK_HIGH | MASK_LOW, 2), ProjectValueType::Float32);
        assert_eq!(summary["kind"], "analog");
        assert_eq!(summary["level"], "severe");
        assert_eq!(summary["level_code"], 2);
        assert_eq!(summary["high"], 80.1);
        assert_eq!(summary["low"], 20.0);
        assert_eq!(summary["high_high"], Value::Null);
        assert_eq!(summary["deadband"], 0.5);
    }

    #[test]
    fn switch_summary_names_the_type() {
        let on = alarm_summary(&record(0x20, 0), ProjectValueType::Int32);
        assert_eq!(on["kind"], "switch");
        assert_eq!(on["switch_type"], "on");
        assert_eq!(on["level"], "general");
        let none = alarm_summary(&record(0, 3), ProjectValueType::Int32);
        assert_eq!(none["switch_type"], Value::Null);
        assert_eq!(none["level"], "emergency");
    }

    #[test]
    fn no_project_gives_an_empty_registry() {
        let registry = registry_from_project(&HmiConfig::default()).unwrap();
        assert!(registry.is_empty());
    }

    #[test]
    fn unparsable_project_is_an_error() {
        let dir = std::env::temp_dir().join(format!("snet-hmi-noproject-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = HmiConfig {
            project: Some(dir.clone()),
            ..Default::default()
        };
        assert!(registry_from_project(&config).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
