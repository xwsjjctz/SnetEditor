use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::Serialize;
use snet_protocol::{ProjectCatalog, ProjectValueType, RdbBlock, StatusKind};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};

#[derive(Clone, Debug, Serialize)]
pub struct SnetProjectImportSummary {
    pub project_id: String,
    pub project_name: String,
    pub station: u8,
    pub fingerprint: String,
    pub points: usize,
    pub replaced_active_project: bool,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SnetProjectRecord {
    pub id: String,
    pub project_name: String,
    pub station: u8,
    pub station_name: String,
    pub fingerprint: String,
    pub parser_version: u32,
    pub data_directory: String,
    pub source_label: String,
    pub active: bool,
    pub imported_at: String,
    pub point_count: i64,
}

#[derive(Clone, Debug, Default)]
pub struct SnetPointQuery {
    pub station: Option<u8>,
    pub packed_index: Option<u16>,
    pub info_id: Option<u32>,
    pub tag: Option<String>,
    pub limit: u32,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SnetPointCatalogEntry {
    pub project_id: String,
    pub project_name: String,
    pub station: u8,
    pub station_name: String,
    pub packed_index: u16,
    pub info_id: u32,
    pub tag: String,
    pub comment: Option<String>,
    pub unit_id: Option<u32>,
    pub unit: Option<String>,
    pub engineering_low: Option<f32>,
    pub engineering_high: Option<f32>,
    pub value_type: String,
    pub value_type_code: u8,
    pub module_address: Option<u8>,
    pub channel: Option<u8>,
    pub mapping_confidence: String,
}

#[derive(Clone, Debug, Default)]
pub struct SnetSnapshotQuery {
    pub connector_id: Option<String>,
    pub station: Option<u8>,
    pub packed_index: Option<u16>,
    pub tag: Option<String>,
    pub fresh_only: bool,
    pub limit: u32,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SnetPointSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub packed_index: u16,
    pub info_id: Option<u32>,
    pub tag: Option<String>,
    pub comment: Option<String>,
    pub unit: Option<String>,
    pub engineering_low: Option<f32>,
    pub engineering_high: Option<f32>,
    pub value_type: Option<String>,
    pub raw_value: Option<u32>,
    pub value: Option<f64>,
    pub alarm_raw: Option<u16>,
    pub quality_raw: Option<u16>,
    pub value_updated_at: Option<String>,
    pub alarm_updated_at: Option<String>,
    pub quality_updated_at: Option<String>,
    pub last_sender: String,
    pub last_received_at: String,
    pub stale_after_seconds: u32,
    pub fresh: bool,
}

/// Persist one decoded RDB block. Latest state records every observed address;
/// history is sampled only for points present in the active engineering
/// catalogue, keeping unconfigured padding values out of analytical storage.
pub async fn persist_snet_block(
    pool: &SqlitePool,
    connector_id: &str,
    sender: &str,
    received_at: DateTime<Utc>,
    stale_after_seconds: u32,
    history_interval_seconds: u32,
    block: &RdbBlock,
) -> Result<()> {
    if stale_after_seconds == 0 || history_interval_seconds == 0 {
        bail!("SNet stale and history intervals must be greater than zero");
    }
    let observed_at = received_at.to_rfc3339();
    let observed_epoch = received_at.timestamp();
    let mut transaction = pool.begin().await?;

    match block {
        RdbBlock::Current(block) => {
            for samples in block.samples.chunks(200) {
                let mut builder = QueryBuilder::<Sqlite>::new(
                    "insert into snet_point_latest (connector_id, station, packed_index, raw_value, value_updated_at, value_updated_epoch, last_sender, last_received_at, last_received_epoch, stale_after_seconds) ",
                );
                builder.push_values(samples, |mut row, sample| {
                    row.push_bind(connector_id)
                        .push_bind(sample.address.station)
                        .push_bind(sample.address.packed_index)
                        .push_bind(i64::from(sample.raw))
                        .push_bind(&observed_at)
                        .push_bind(observed_epoch)
                        .push_bind(sender)
                        .push_bind(&observed_at)
                        .push_bind(observed_epoch)
                        .push_bind(stale_after_seconds);
                });
                builder.push(
                    " on conflict(connector_id, station, packed_index) do update set raw_value = excluded.raw_value, value_updated_at = excluded.value_updated_at, value_updated_epoch = excluded.value_updated_epoch, last_sender = excluded.last_sender, last_received_at = excluded.last_received_at, last_received_epoch = excluded.last_received_epoch, stale_after_seconds = excluded.stale_after_seconds",
                );
                builder.build().execute(&mut *transaction).await?;
            }

            if let (Some(first), Some(last)) = (block.samples.first(), block.samples.last()) {
                let sample_bucket = observed_epoch.div_euclid(i64::from(history_interval_seconds));
                sqlx::query(
                    "insert into snet_point_history (connector_id, station, packed_index, sample_bucket, observed_at, observed_epoch, raw_value, alarm_raw, quality_raw, sender) \
                     select latest.connector_id, latest.station, latest.packed_index, ?1, ?2, ?3, latest.raw_value, latest.alarm_raw, latest.quality_raw, latest.last_sender \
                     from snet_point_latest latest join snet_project_catalog project on project.station = latest.station and project.active = 1 \
                     join snet_point_catalog point on point.project_id = project.id and point.station = latest.station and point.packed_index = latest.packed_index \
                     where latest.connector_id = ?4 and latest.station = ?5 and latest.packed_index between ?6 and ?7 and latest.raw_value is not null \
                     on conflict(connector_id, station, packed_index, sample_bucket) do nothing",
                )
                .bind(sample_bucket)
                .bind(&observed_at)
                .bind(observed_epoch)
                .bind(connector_id)
                .bind(block.station)
                .bind(first.address.packed_index)
                .bind(last.address.packed_index)
                .execute(&mut *transaction)
                .await
                .context("failed to sample SNet point history")?;
            }
        }
        RdbBlock::Status(block) => {
            let (value_column, time_column, epoch_column) = match block.kind {
                StatusKind::Alarm => ("alarm_raw", "alarm_updated_at", "alarm_updated_epoch"),
                StatusKind::Quality => {
                    ("quality_raw", "quality_updated_at", "quality_updated_epoch")
                }
            };
            for samples in block.samples.chunks(200) {
                let mut builder = QueryBuilder::<Sqlite>::new(format!(
                    "insert into snet_point_latest (connector_id, station, packed_index, {value_column}, {time_column}, {epoch_column}, last_sender, last_received_at, last_received_epoch, stale_after_seconds) "
                ));
                builder.push_values(samples, |mut row, sample| {
                    row.push_bind(connector_id)
                        .push_bind(sample.address.station)
                        .push_bind(sample.address.packed_index)
                        .push_bind(sample.raw)
                        .push_bind(&observed_at)
                        .push_bind(observed_epoch)
                        .push_bind(sender)
                        .push_bind(&observed_at)
                        .push_bind(observed_epoch)
                        .push_bind(stale_after_seconds);
                });
                builder.push(format!(
                    " on conflict(connector_id, station, packed_index) do update set {value_column} = excluded.{value_column}, {time_column} = excluded.{time_column}, {epoch_column} = excluded.{epoch_column}, last_sender = excluded.last_sender, last_received_at = excluded.last_received_at, last_received_epoch = excluded.last_received_epoch, stale_after_seconds = excluded.stale_after_seconds"
                ));
                builder.build().execute(&mut *transaction).await?;
            }
        }
    }

    transaction.commit().await?;
    Ok(())
}

pub async fn list_snet_snapshots(
    pool: &SqlitePool,
    query: &SnetSnapshotQuery,
) -> Result<Vec<SnetPointSnapshot>> {
    let limit = query.limit.clamp(1, 10_000);
    let now = Utc::now().timestamp();
    let mut builder = QueryBuilder::<Sqlite>::new(
        "select latest.connector_id, latest.station, latest.packed_index, point.info_id, point.tag, point.comment, point.unit, point.engineering_low, point.engineering_high, point.value_type, latest.raw_value, latest.alarm_raw, latest.quality_raw, latest.value_updated_at, latest.value_updated_epoch, latest.alarm_updated_at, latest.quality_updated_at, latest.last_sender, latest.last_received_at, latest.stale_after_seconds \
         from snet_point_latest latest left join snet_project_catalog project on project.station = latest.station and project.active = 1 \
         left join snet_point_catalog point on point.project_id = project.id and point.station = latest.station and point.packed_index = latest.packed_index where 1 = 1",
    );
    if let Some(connector_id) = query.connector_id.as_deref() {
        builder
            .push(" and latest.connector_id = ")
            .push_bind(connector_id);
    }
    if let Some(station) = query.station {
        builder.push(" and latest.station = ").push_bind(station);
    }
    if let Some(index) = query.packed_index {
        builder.push(" and latest.packed_index = ").push_bind(index);
    }
    if let Some(tag) = query.tag.as_deref() {
        builder
            .push(" and point.tag like ")
            .push_bind(format!("%{tag}%"));
    }
    if query.fresh_only {
        builder
            .push(" and latest.value_updated_epoch is not null and latest.value_updated_epoch + latest.stale_after_seconds >= ")
            .push_bind(now);
    }
    builder
        .push(" order by latest.station, latest.packed_index limit ")
        .push_bind(limit);
    let rows = builder
        .build()
        .fetch_all(pool)
        .await
        .context("failed to query SNet point snapshots")?;
    rows.into_iter()
        .map(|row| snapshot_from_row(row, now))
        .collect()
}

/// Time range and point of a [`list_snet_point_history`] query.
#[derive(Clone, Debug, Default)]
pub struct SnetPointHistoryQuery {
    pub station: u8,
    pub packed_index: u16,
    /// Inclusive bounds on `observed_epoch` (Unix seconds); `None` = open.
    pub from_epoch: Option<i64>,
    pub to_epoch: Option<i64>,
    /// Row cap (clamped to 1..=5 000 000).
    pub limit: u32,
}

/// One sampled value of `snet_point_history` (raw words, as received).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SnetPointHistoryRow {
    pub observed_epoch: i64,
    pub raw_value: u32,
    pub alarm_raw: Option<u16>,
    pub quality_raw: Option<u16>,
}

/// Down-sampled history of one point, oldest first. Several receivers (connectors) may have
/// sampled the same point; their rows are merged to one per second (the row of the
/// alphabetically first connector). Read-only.
pub async fn list_snet_point_history(
    pool: &SqlitePool,
    query: &SnetPointHistoryQuery,
) -> Result<Vec<SnetPointHistoryRow>> {
    let limit = i64::from(query.limit.clamp(1, 5_000_000));
    let rows = sqlx::query(
        "select observed_epoch, raw_value, alarm_raw, quality_raw, min(connector_id) \
         from snet_point_history \
         where station = ?1 and packed_index = ?2 \
           and (?3 is null or observed_epoch >= ?3) and (?4 is null or observed_epoch <= ?4) \
         group by observed_epoch order by observed_epoch limit ?5",
    )
    .bind(query.station)
    .bind(query.packed_index)
    .bind(query.from_epoch)
    .bind(query.to_epoch)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to query SNet point history")?;
    rows.into_iter()
        .map(|row| {
            let raw: i64 = row.try_get("raw_value")?;
            Ok(SnetPointHistoryRow {
                observed_epoch: row.try_get("observed_epoch")?,
                raw_value: u32::try_from(raw).context("stored SNet raw value is out of range")?,
                alarm_raw: row
                    .try_get::<Option<i64>, _>("alarm_raw")?
                    .and_then(|v| u16::try_from(v).ok()),
                quality_raw: row
                    .try_get::<Option<i64>, _>("quality_raw")?
                    .and_then(|v| u16::try_from(v).ok()),
            })
        })
        .collect()
}

pub async fn import_snet_project(
    pool: &SqlitePool,
    catalog: &ProjectCatalog,
    source_label: &str,
) -> Result<SnetProjectImportSummary> {
    let mut transaction = pool.begin().await?;
    let replaced_active_project: bool = sqlx::query_scalar(
        "select exists(select 1 from snet_project_catalog where station = ?1 and active = 1 and id <> ?2)",
    )
    .bind(catalog.station)
    .bind(&catalog.fingerprint)
    .fetch_one(&mut *transaction)
    .await
    .context("failed to inspect active SNet project")?;

    sqlx::query("update snet_project_catalog set active = 0 where station = ?1 and id <> ?2")
        .bind(catalog.station)
        .bind(&catalog.fingerprint)
        .execute(&mut *transaction)
        .await
        .context("failed to deactivate previous SNet project")?;
    sqlx::query(
        "insert into snet_project_catalog (id, project_name, station, station_name, fingerprint, parser_version, data_directory, source_label, active) \
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1) \
         on conflict(id) do update set project_name = excluded.project_name, station = excluded.station, \
         station_name = excluded.station_name, parser_version = excluded.parser_version, \
         data_directory = excluded.data_directory, source_label = excluded.source_label, active = 1, \
         imported_at = current_timestamp",
    )
    .bind(&catalog.fingerprint)
    .bind(&catalog.project_name)
    .bind(catalog.station)
    .bind(&catalog.station_name)
    .bind(&catalog.fingerprint)
    .bind(catalog.parser_version)
    .bind(&catalog.data_directory)
    .bind(source_label)
    .execute(&mut *transaction)
    .await
    .context("failed to upsert SNet project")?;
    sqlx::query("delete from snet_point_catalog where project_id = ?1")
        .bind(&catalog.fingerprint)
        .execute(&mut *transaction)
        .await
        .context("failed to replace SNet point catalogue")?;

    for chunk in catalog.points.chunks(200) {
        let mut builder = QueryBuilder::<Sqlite>::new(
            "insert into snet_point_catalog (project_id, station, packed_index, info_id, tag, comment, unit_id, unit, engineering_low, engineering_high, value_type, value_type_code, module_address, channel, base_flags, mapping_confidence, raw_base, raw_info, raw_dev) ",
        );
        builder.push_values(chunk, |mut row, point| {
            let value_type = match point.value_type {
                ProjectValueType::Float32 => "float32",
                ProjectValueType::Int32 => "int32",
                ProjectValueType::Unknown => "unknown",
            };
            row.push_bind(&catalog.fingerprint)
                .push_bind(point.station)
                .push_bind(point.packed_index)
                .push_bind(i64::from(point.info_id))
                .push_bind(&point.tag)
                .push_bind(&point.comment)
                .push_bind(point.unit_id)
                .push_bind(&point.unit)
                .push_bind(point.engineering_low)
                .push_bind(point.engineering_high)
                .push_bind(value_type)
                .push_bind(point.value_type_code)
                .push_bind(point.module_address)
                .push_bind(point.channel)
                .push_bind(point.base_flags)
                .push_bind(point.mapping_confidence)
                .push_bind(&point.raw_base)
                .push_bind(&point.raw_info)
                .push_bind(&point.raw_dev);
        });
        builder
            .build()
            .execute(&mut *transaction)
            .await
            .context("failed to insert SNet points")?;
    }
    transaction.commit().await?;

    Ok(SnetProjectImportSummary {
        project_id: catalog.fingerprint.clone(),
        project_name: catalog.project_name.clone(),
        station: catalog.station,
        fingerprint: catalog.fingerprint.clone(),
        points: catalog.points.len(),
        replaced_active_project,
    })
}

pub async fn list_snet_projects(pool: &SqlitePool) -> Result<Vec<SnetProjectRecord>> {
    let rows = sqlx::query(
        "select project.id, project.project_name, project.station, project.station_name, \
         project.fingerprint, project.parser_version, project.data_directory, project.source_label, \
         project.active, project.imported_at, count(point.packed_index) as point_count \
         from snet_project_catalog project left join snet_point_catalog point on point.project_id = project.id \
         group by project.id order by project.active desc, project.station, project.imported_at desc",
    )
    .fetch_all(pool)
    .await
    .context("failed to list SNet projects")?;
    rows.into_iter().map(project_from_row).collect()
}

pub async fn list_snet_points(
    pool: &SqlitePool,
    query: &SnetPointQuery,
) -> Result<Vec<SnetPointCatalogEntry>> {
    let limit = query.limit.clamp(1, 10_000);
    let mut builder = QueryBuilder::<Sqlite>::new(
        "select point.project_id, project.project_name, point.station, project.station_name, \
         point.packed_index, point.info_id, point.tag, point.comment, point.unit_id, point.unit, \
         point.engineering_low, point.engineering_high, point.value_type, point.value_type_code, \
         point.module_address, point.channel, point.mapping_confidence \
         from snet_point_catalog point join snet_project_catalog project on project.id = point.project_id \
         where project.active = 1",
    );
    if let Some(station) = query.station {
        builder.push(" and point.station = ").push_bind(station);
    }
    if let Some(index) = query.packed_index {
        builder.push(" and point.packed_index = ").push_bind(index);
    }
    if let Some(info_id) = query.info_id {
        builder
            .push(" and point.info_id = ")
            .push_bind(i64::from(info_id));
    }
    if let Some(tag) = query.tag.as_deref() {
        builder
            .push(" and point.tag like ")
            .push_bind(format!("%{tag}%"));
    }
    builder
        .push(" order by point.station, point.packed_index limit ")
        .push_bind(limit);
    let rows = builder
        .build()
        .fetch_all(pool)
        .await
        .context("failed to query SNet points")?;
    rows.into_iter().map(point_from_row).collect()
}

pub async fn get_active_snet_point(
    pool: &SqlitePool,
    station: u8,
    packed_index: u16,
) -> Result<Option<SnetPointCatalogEntry>> {
    let mut points = list_snet_points(
        pool,
        &SnetPointQuery {
            station: Some(station),
            packed_index: Some(packed_index),
            limit: 1,
            ..SnetPointQuery::default()
        },
    )
    .await?;
    Ok(points.pop())
}

fn project_from_row(row: sqlx::sqlite::SqliteRow) -> Result<SnetProjectRecord> {
    Ok(SnetProjectRecord {
        id: row.try_get("id")?,
        project_name: row.try_get("project_name")?,
        station: row.try_get("station")?,
        station_name: row.try_get("station_name")?,
        fingerprint: row.try_get("fingerprint")?,
        parser_version: row.try_get("parser_version")?,
        data_directory: row.try_get("data_directory")?,
        source_label: row.try_get("source_label")?,
        active: row.try_get("active")?,
        imported_at: row.try_get("imported_at")?,
        point_count: row.try_get("point_count")?,
    })
}

fn point_from_row(row: sqlx::sqlite::SqliteRow) -> Result<SnetPointCatalogEntry> {
    let info_id: i64 = row.try_get("info_id")?;
    Ok(SnetPointCatalogEntry {
        project_id: row.try_get("project_id")?,
        project_name: row.try_get("project_name")?,
        station: row.try_get("station")?,
        station_name: row.try_get("station_name")?,
        packed_index: row.try_get("packed_index")?,
        info_id: u32::try_from(info_id).context("stored SNet InfoID is out of range")?,
        tag: row.try_get("tag")?,
        comment: row.try_get("comment")?,
        unit_id: row.try_get("unit_id")?,
        unit: row.try_get("unit")?,
        engineering_low: row.try_get("engineering_low")?,
        engineering_high: row.try_get("engineering_high")?,
        value_type: row.try_get("value_type")?,
        value_type_code: row.try_get("value_type_code")?,
        module_address: row.try_get("module_address")?,
        channel: row.try_get("channel")?,
        mapping_confidence: row.try_get("mapping_confidence")?,
    })
}

fn snapshot_from_row(row: sqlx::sqlite::SqliteRow, now: i64) -> Result<SnetPointSnapshot> {
    let info_id = row
        .try_get::<Option<i64>, _>("info_id")?
        .map(u32::try_from)
        .transpose()
        .context("stored SNet InfoID is out of range")?;
    let raw_value = row
        .try_get::<Option<i64>, _>("raw_value")?
        .map(u32::try_from)
        .transpose()
        .context("stored SNet raw value is out of range")?;
    let alarm_raw = row
        .try_get::<Option<i64>, _>("alarm_raw")?
        .map(u16::try_from)
        .transpose()
        .context("stored SNet alarm status is out of range")?;
    let quality_raw = row
        .try_get::<Option<i64>, _>("quality_raw")?
        .map(u16::try_from)
        .transpose()
        .context("stored SNet quality status is out of range")?;
    let value_type: Option<String> = row.try_get("value_type")?;
    let value = match (raw_value, value_type.as_deref()) {
        (Some(raw), Some("float32")) => Some(f64::from(f32::from_bits(raw))),
        (Some(raw), Some("int32")) => Some(f64::from(raw as i32)),
        _ => None,
    };
    let value_updated_epoch: Option<i64> = row.try_get("value_updated_epoch")?;
    let stale_after_seconds: u32 = row.try_get("stale_after_seconds")?;
    let fresh = value_updated_epoch
        .is_some_and(|updated| updated.saturating_add(i64::from(stale_after_seconds)) >= now);
    Ok(SnetPointSnapshot {
        connector_id: row.try_get("connector_id")?,
        station: row.try_get("station")?,
        packed_index: row.try_get("packed_index")?,
        info_id,
        tag: row.try_get("tag")?,
        comment: row.try_get("comment")?,
        unit: row.try_get("unit")?,
        engineering_low: row.try_get("engineering_low")?,
        engineering_high: row.try_get("engineering_high")?,
        value_type,
        raw_value,
        value,
        alarm_raw,
        quality_raw,
        value_updated_at: row.try_get("value_updated_at")?,
        alarm_updated_at: row.try_get("alarm_updated_at")?,
        quality_updated_at: row.try_get("quality_updated_at")?,
        last_sender: row.try_get("last_sender")?,
        last_received_at: row.try_get("last_received_at")?,
        stale_after_seconds,
        fresh,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::{
        CurrentBlock, CurrentSample, PointAddress, ProjectPoint, ProjectValueType, StatusBlock,
        StatusSample,
    };
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::migrate(&pool).await.unwrap();
        pool
    }

    fn catalog(fingerprint: &str, tag: &str) -> ProjectCatalog {
        ProjectCatalog {
            wire_project_id: None,
            project_name: "Test Project".into(),
            station: 2,
            station_name: "CS2".into(),
            fingerprint: fingerprint.into(),
            parser_version: 1,
            data_directory: "Data01".into(),
            points: vec![ProjectPoint {
                station: 2,
                packed_index: 0x1234,
                info_id: 0xF160_1234,
                tag: tag.into(),
                comment: Some("测试点".into()),
                unit_id: Some(5),
                unit: Some("摄氏度".into()),
                engineering_low: Some(-50.0),
                engineering_high: Some(200.0),
                value_type: ProjectValueType::Int32,
                value_type_code: 1,
                module_address: Some(3),
                channel: Some(7),
                base_flags: 0x4000,
                mapping_confidence: "binary_verified",
                raw_base: vec![1; 52],
                raw_info: Some(vec![2; 68]),
                raw_dev: Some(vec![3; 64]),
            }],
        }
    }

    #[tokio::test]
    async fn imports_queries_and_atomically_replaces_active_station_project() {
        let pool = pool().await;
        let first = import_snet_project(&pool, &catalog("fingerprint-a", "TI1001"), "first")
            .await
            .unwrap();
        assert!(!first.replaced_active_project);
        assert_eq!(first.points, 1);

        let point = get_active_snet_point(&pool, 2, 0x1234)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(point.info_id, 0xF160_1234);
        assert_eq!(point.tag, "TI1001");
        assert_eq!(point.engineering_low, Some(-50.0));

        let second = import_snet_project(&pool, &catalog("fingerprint-b", "TI1001_NEW"), "second")
            .await
            .unwrap();
        assert!(second.replaced_active_project);
        let projects = list_snet_projects(&pool).await.unwrap();
        assert_eq!(projects.len(), 2);
        assert_eq!(projects.iter().filter(|project| project.active).count(), 1);
        let point = get_active_snet_point(&pool, 2, 0x1234)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(point.tag, "TI1001_NEW");
    }

    #[tokio::test]
    async fn persists_combined_latest_state_and_bucketed_mapped_history() {
        let pool = pool().await;
        import_snet_project(&pool, &catalog("fingerprint-a", "TI1001"), "test")
            .await
            .unwrap();
        let address = PointAddress {
            station: 2,
            packed_index: 0x1234,
        };
        let now = Utc::now();
        for (kind, raw) in [(StatusKind::Alarm, 4), (StatusKind::Quality, 7)] {
            persist_snet_block(
                &pool,
                "snet-main",
                "192.0.2.10:46286",
                now,
                15,
                60,
                &RdbBlock::Status(StatusBlock {
                    station: 2,
                    group: 1,
                    chunk: 1,
                    kind,
                    samples: vec![StatusSample { address, raw }],
                }),
            )
            .await
            .unwrap();
        }
        persist_snet_block(
            &pool,
            "snet-main",
            "192.0.2.10:46286",
            now,
            15,
            60,
            &RdbBlock::Current(CurrentBlock {
                station: 2,
                group: 1,
                chunk: 2,
                samples: vec![CurrentSample {
                    address,
                    raw: (-12_i32) as u32,
                }],
            }),
        )
        .await
        .unwrap();

        let snapshots = list_snet_snapshots(
            &pool,
            &SnetSnapshotQuery {
                tag: Some("TI1001".into()),
                limit: 10,
                ..SnetSnapshotQuery::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(snapshots.len(), 1);
        let snapshot = &snapshots[0];
        assert_eq!(snapshot.raw_value, Some((-12_i32) as u32));
        assert_eq!(snapshot.value, Some(-12.0));
        assert_eq!(snapshot.alarm_raw, Some(4));
        assert_eq!(snapshot.quality_raw, Some(7));
        assert_eq!(snapshot.tag.as_deref(), Some("TI1001"));
        assert!(snapshot.fresh);

        let history_count: i64 = sqlx::query_scalar("select count(*) from snet_point_history")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(history_count, 1);
    }

    #[tokio::test]
    async fn lists_point_history_in_time_order_and_merges_connectors() {
        let pool = pool().await;
        for (connector, epoch, raw, quality) in [
            ("cs2", 300_i64, 3_u32, None),
            ("cs1", 100, 1, Some(4_u16)),
            ("cs1", 200, 2, None),
            ("cs2", 200, 22, None),
        ] {
            sqlx::query(
                "insert into snet_point_history (connector_id, station, packed_index, sample_bucket, observed_at, observed_epoch, raw_value, quality_raw, sender) \
                 values (?1, 2, 7, ?2, '', ?2, ?3, ?4, 's')",
            )
            .bind(connector)
            .bind(epoch)
            .bind(raw)
            .bind(quality)
            .execute(&pool)
            .await
            .unwrap();
        }
        let query = |from, to, limit| SnetPointHistoryQuery {
            station: 2,
            packed_index: 7,
            from_epoch: from,
            to_epoch: to,
            limit,
        };
        let all = list_snet_point_history(&pool, &query(None, None, 100))
            .await
            .unwrap();
        let got: Vec<_> = all
            .iter()
            .map(|r| (r.observed_epoch, r.raw_value))
            .collect();
        assert_eq!(got, vec![(100, 1), (200, 2), (300, 3)]);
        assert_eq!(all[0].quality_raw, Some(4));
        let window = list_snet_point_history(&pool, &query(Some(150), Some(250), 100))
            .await
            .unwrap();
        assert_eq!(window.len(), 1);
        let capped = list_snet_point_history(&pool, &query(None, None, 2))
            .await
            .unwrap();
        assert_eq!(capped.len(), 2);
        let other = list_snet_point_history(
            &pool,
            &SnetPointHistoryQuery {
                packed_index: 8,
                ..query(None, None, 10)
            },
        )
        .await
        .unwrap();
        assert!(other.is_empty());
    }
}
