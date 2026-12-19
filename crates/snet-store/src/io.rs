use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::Serialize;
use snet_protocol::{IoDiagnostic, IoModule, IoSample, IoScanBlock};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};
use std::collections::HashMap;

/// Physical I/O history (per-channel rows and 512-byte module buckets) is a
/// debugging buffer, not an archive: anything older is purged.
pub const SNET_IO_HISTORY_RETENTION_SECONDS: u32 = 3600;
/// Unchanged channels still get a row this often so trends and activity
/// windows are never empty while the scan is live.
pub const SNET_IO_HISTORY_KEEPALIVE_MILLIS: i64 = 10_000;

#[derive(Clone, Debug, Default)]
pub struct SnetIoQuery {
    pub connector_id: Option<String>,
    pub station: Option<u8>,
    pub module_index: Option<u8>,
    pub channel: Option<u8>,
    pub fresh_only: bool,
    pub limit: u32,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SnetIoSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub module_index: u8,
    pub node_address: u8,
    pub board_type: u8,
    pub sample: IoSample,
    pub observed_at: String,
    pub sender: String,
    pub fresh: bool,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SnetIoModuleSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub module: IoModule,
    pub observed_at: String,
    pub sender: String,
    pub fresh: bool,
}

/// Does not join engineering tags, process units, or Type-2 packed indices.
#[allow(clippy::too_many_arguments)]
pub async fn persist_snet_io_block(
    pool: &SqlitePool,
    connector_id: &str,
    sender: &str,
    received_at: DateTime<Utc>,
    stale_after_seconds: u32,
    history_interval_seconds: u32,
    block: &IoScanBlock,
) -> Result<()> {
    if stale_after_seconds == 0 || history_interval_seconds == 0 {
        bail!("SNet I/O intervals must be positive");
    }
    let millis = received_at.timestamp_millis();
    let time = received_at.to_rfc3339();
    let bucket = received_at
        .timestamp()
        .div_euclid(i64::from(history_interval_seconds));
    let mut tx = pool.begin().await?;
    for module in &block.modules {
        let encoded = serde_json::to_string(module)?;
        sqlx::query("insert into snet_io_module_history (connector_id, station, module_index, sample_bucket, module_json, sender, observed_at, observed_millis) values (?1,?2,?3,?4,?5,?6,?7,?8) on conflict do nothing")
            .bind(connector_id).bind(block.station).bind(module.module_index).bind(bucket).bind(&encoded).bind(sender).bind(&time).bind(millis).execute(&mut *tx).await?;
        let result=sqlx::query("insert into snet_io_module_latest (connector_id, station, module_index, module_json, sender, observed_at, observed_millis, stale_after_seconds) values (?1,?2,?3,?4,?5,?6,?7,?8) on conflict(connector_id, station, module_index) do update set module_json=excluded.module_json, sender=excluded.sender, observed_at=excluded.observed_at, observed_millis=excluded.observed_millis, stale_after_seconds=excluded.stale_after_seconds where excluded.observed_millis >= snet_io_module_latest.observed_millis")
            .bind(connector_id).bind(block.station).bind(module.module_index).bind(&encoded).bind(sender).bind(&time).bind(millis).bind(stale_after_seconds).execute(&mut *tx).await?;
        if result.rows_affected() == 0 {
            continue;
        }
        // A board swap, empty slot or reduced channel count invalidates old
        // channel rows. Keep the opaque replacement module for inspection.
        sqlx::query("delete from snet_io_channel_latest where connector_id=?1 and station=?2 and module_index=?3")
            .bind(connector_id).bind(block.station).bind(module.module_index).execute(&mut *tx).await?;
        let samples = module
            .samples
            .iter()
            .map(|s| Ok((s.channel, serde_json::to_string(s)?)))
            .collect::<Result<Vec<_>>>()?;
        if !samples.is_empty() {
            let mut insert=QueryBuilder::<Sqlite>::new("insert into snet_io_channel_latest (connector_id, station, module_index, channel, sample_json) ");
            insert.push_values(&samples, |mut row, (channel, json)| {
                row.push_bind(connector_id)
                    .push_bind(block.station)
                    .push_bind(module.module_index)
                    .push_bind(*channel)
                    .push_bind(json);
            });
            insert.build().execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

fn filters(builder: &mut QueryBuilder<'_, Sqlite>, query: &SnetIoQuery, now: i64) {
    if let Some(id) = &query.connector_id {
        builder.push(" and m.connector_id = ").push_bind(id.clone());
    }
    if let Some(station) = query.station {
        builder.push(" and m.station = ").push_bind(station);
    }
    if let Some(module) = query.module_index {
        builder.push(" and m.module_index = ").push_bind(module);
    }
    if query.fresh_only {
        builder
            .push(" and m.observed_millis + m.stale_after_seconds * 1000 >= ")
            .push_bind(now);
    }
}

pub async fn list_snet_io_snapshots(
    pool: &SqlitePool,
    query: &SnetIoQuery,
) -> Result<Vec<SnetIoSnapshot>> {
    let now = Utc::now().timestamp_millis();
    let mut builder=QueryBuilder::<Sqlite>::new("select m.*, c.sample_json from snet_io_module_latest m join snet_io_channel_latest c using(connector_id, station, module_index) where 1=1");
    filters(&mut builder, query, now);
    if let Some(channel) = query.channel {
        builder.push(" and c.channel = ").push_bind(channel);
    }
    builder
        .push(" order by m.connector_id, m.station, m.module_index, c.channel limit ")
        .push_bind(query.limit.clamp(1, 10_000));
    let rows = builder.build().fetch_all(pool).await?;
    rows.into_iter()
        .map(|row| {
            let module: IoModule = serde_json::from_str(row.try_get("module_json")?)?;
            Ok(SnetIoSnapshot {
                connector_id: row.try_get("connector_id")?,
                station: row.try_get("station")?,
                module_index: module.module_index,
                node_address: module.node_address,
                board_type: module.board_type,
                sample: serde_json::from_str(row.try_get("sample_json")?)?,
                observed_at: row.try_get("observed_at")?,
                sender: row.try_get("sender")?,
                fresh: row
                    .try_get::<i64, _>("observed_millis")?
                    .saturating_add(row.try_get::<i64, _>("stale_after_seconds")? * 1000)
                    >= now,
            })
        })
        .collect()
}

pub async fn list_snet_io_modules(
    pool: &SqlitePool,
    query: &SnetIoQuery,
) -> Result<Vec<SnetIoModuleSnapshot>> {
    let now = Utc::now().timestamp_millis();
    let mut builder =
        QueryBuilder::<Sqlite>::new("select m.* from snet_io_module_latest m where 1=1");
    filters(&mut builder, query, now);
    if let Some(channel) = query.channel {
        builder.push(" and exists(select 1 from snet_io_channel_latest c where c.connector_id=m.connector_id and c.station=m.station and c.module_index=m.module_index and c.channel=").push_bind(channel).push(")");
    }
    builder
        .push(" order by m.connector_id, m.station, m.module_index limit ")
        .push_bind(query.limit.clamp(1, 10_000));
    let rows = builder.build().fetch_all(pool).await?;
    rows.into_iter()
        .map(|row| {
            Ok(SnetIoModuleSnapshot {
                connector_id: row.try_get("connector_id")?,
                station: row.try_get("station")?,
                module: serde_json::from_str(row.try_get("module_json")?)?,
                observed_at: row.try_get("observed_at")?,
                sender: row.try_get("sender")?,
                fresh: row
                    .try_get::<i64, _>("observed_millis")?
                    .saturating_add(row.try_get::<i64, _>("stale_after_seconds")? * 1000)
                    >= now,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct SnetIoHistoryPoint {
    pub observed_millis: i64,
    pub raw_value: Option<u32>,
    pub status_raw: u16,
    pub diagnostic: IoDiagnostic,
    pub decoded_value: Option<f64>,
    pub value: Option<f64>,
    /// False for a channel's first observation and for keep-alive rows.
    pub changed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SnetIoHistoryRow {
    pub station: u8,
    pub module_index: u8,
    pub channel: u8,
    pub point: SnetIoHistoryPoint,
}

type ChannelKey = (String, u8, u8, u8);

/// Decides which decoded samples enter the rolling channel history: a row on
/// every raw/status change, otherwise one keep-alive per interval.
#[derive(Debug, Default)]
pub struct SnetIoHistoryRecorder {
    last: HashMap<ChannelKey, (Option<u32>, u16, i64)>,
}

impl SnetIoHistoryRecorder {
    pub fn select(
        &mut self,
        connector_id: &str,
        observed_at: DateTime<Utc>,
        block: &IoScanBlock,
    ) -> Vec<SnetIoHistoryRow> {
        let millis = observed_at.timestamp_millis();
        let mut rows = Vec::new();
        for module in &block.modules {
            for sample in &module.samples {
                let key = (
                    connector_id.to_owned(),
                    block.station,
                    module.module_index,
                    sample.channel,
                );
                let changed = match self.last.get(&key) {
                    None => false,
                    Some(&(raw, status, written)) => {
                        let changed = raw != sample.raw_value || status != sample.status_raw;
                        if !changed && millis - written < SNET_IO_HISTORY_KEEPALIVE_MILLIS {
                            continue;
                        }
                        changed
                    }
                };
                self.last
                    .insert(key, (sample.raw_value, sample.status_raw, millis));
                rows.push(SnetIoHistoryRow {
                    station: block.station,
                    module_index: module.module_index,
                    channel: sample.channel,
                    point: SnetIoHistoryPoint {
                        observed_millis: millis,
                        raw_value: sample.raw_value,
                        status_raw: sample.status_raw,
                        diagnostic: sample.diagnostic,
                        decoded_value: sample.decoded_value,
                        value: sample.value,
                        changed,
                    },
                });
            }
        }
        rows
    }

    /// Forget every baseline, e.g. after a failed write, so the next scan
    /// re-establishes them instead of silently skipping lost changes.
    pub fn reset(&mut self) {
        self.last.clear();
    }
}

fn diagnostic_text(diagnostic: IoDiagnostic) -> Result<String> {
    Ok(serde_json::to_value(diagnostic)?
        .as_str()
        .unwrap_or("unknown")
        .to_owned())
}

pub async fn persist_snet_io_history(
    pool: &SqlitePool,
    connector_id: &str,
    rows: &[SnetIoHistoryRow],
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let diagnostics = rows
        .iter()
        .map(|row| diagnostic_text(row.point.diagnostic))
        .collect::<Result<Vec<_>>>()?;
    let mut insert = QueryBuilder::<Sqlite>::new("insert into snet_io_channel_history (connector_id, station, module_index, channel, observed_millis, raw_value, status_raw, diagnostic, decoded_value, value, changed) ");
    insert.push_values(rows.iter().zip(&diagnostics), |mut b, (row, diagnostic)| {
        b.push_bind(connector_id)
            .push_bind(row.station)
            .push_bind(row.module_index)
            .push_bind(row.channel)
            .push_bind(row.point.observed_millis)
            .push_bind(row.point.raw_value.map(i64::from))
            .push_bind(row.point.status_raw)
            .push_bind(diagnostic)
            .push_bind(row.point.decoded_value)
            .push_bind(row.point.value)
            .push_bind(row.point.changed);
    });
    insert.build().execute(pool).await?;
    Ok(())
}

/// Delete channel rows and module buckets observed before `cutoff`.
pub async fn purge_snet_io_history(pool: &SqlitePool, cutoff: DateTime<Utc>) -> Result<u64> {
    let millis = cutoff.timestamp_millis();
    let channels = sqlx::query("delete from snet_io_channel_history where observed_millis < ?1")
        .bind(millis)
        .execute(pool)
        .await?;
    let modules = sqlx::query("delete from snet_io_module_history where observed_millis < ?1")
        .bind(millis)
        .execute(pool)
        .await?;
    Ok(channels.rows_affected() + modules.rows_affected())
}

fn window_start(window_seconds: u32) -> i64 {
    let seconds = window_seconds.clamp(1, SNET_IO_HISTORY_RETENTION_SECONDS);
    Utc::now().timestamp_millis() - i64::from(seconds) * 1000
}

#[derive(Clone, Debug)]
pub struct SnetIoHistoryQuery {
    pub connector_id: String,
    pub station: u8,
    pub module_index: u8,
    pub channel: u8,
    /// Clamped to the retention window.
    pub window_seconds: u32,
    pub limit: u32,
}

/// Oldest first; the newest points survive when `limit` truncates.
pub async fn list_snet_io_channel_history(
    pool: &SqlitePool,
    query: &SnetIoHistoryQuery,
) -> Result<Vec<SnetIoHistoryPoint>> {
    let rows = sqlx::query("select * from (select observed_millis, raw_value, status_raw, diagnostic, decoded_value, value, changed from snet_io_channel_history where connector_id=?1 and station=?2 and module_index=?3 and channel=?4 and observed_millis >= ?5 order by observed_millis desc limit ?6) order by observed_millis")
        .bind(&query.connector_id)
        .bind(query.station)
        .bind(query.module_index)
        .bind(query.channel)
        .bind(window_start(query.window_seconds))
        .bind(query.limit.clamp(1, 20_000))
        .fetch_all(pool)
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(SnetIoHistoryPoint {
                observed_millis: row.try_get("observed_millis")?,
                raw_value: optional_u32(&row, "raw_value")?,
                status_raw: row.try_get("status_raw")?,
                diagnostic: serde_json::from_value(serde_json::Value::String(
                    row.try_get("diagnostic")?,
                ))?,
                decoded_value: row.try_get("decoded_value")?,
                value: row.try_get("value")?,
                changed: row.try_get("changed")?,
            })
        })
        .collect()
}

fn optional_u32(row: &sqlx::sqlite::SqliteRow, name: &str) -> Result<Option<u32>> {
    Ok(row
        .try_get::<Option<i64>, _>(name)?
        .map(u32::try_from)
        .transpose()?)
}

/// Per-channel movement inside a recent window, used to find which physical
/// channel reacts while a field signal is deliberately exercised.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct SnetIoChannelActivity {
    pub connector_id: String,
    pub station: u8,
    pub module_index: u8,
    pub channel: u8,
    pub samples: u32,
    pub changes: u32,
    pub raw_min: Option<u32>,
    pub raw_max: Option<u32>,
    pub decoded_min: Option<f64>,
    pub decoded_max: Option<f64>,
    pub last_change_millis: Option<i64>,
}

pub async fn list_snet_io_activity(
    pool: &SqlitePool,
    connector_id: Option<&str>,
    window_seconds: u32,
) -> Result<Vec<SnetIoChannelActivity>> {
    let mut builder = QueryBuilder::<Sqlite>::new("select connector_id, station, module_index, channel, count(*) samples, sum(changed) changes, min(raw_value) raw_min, max(raw_value) raw_max, min(decoded_value) decoded_min, max(decoded_value) decoded_max, max(case when changed = 1 then observed_millis end) last_change_millis from snet_io_channel_history where observed_millis >= ");
    builder.push_bind(window_start(window_seconds));
    if let Some(id) = connector_id {
        builder
            .push(" and connector_id = ")
            .push_bind(id.to_owned());
    }
    builder.push(" group by connector_id, station, module_index, channel order by connector_id, station, module_index, channel");
    let rows = builder.build().fetch_all(pool).await?;
    rows.into_iter()
        .map(|row| {
            Ok(SnetIoChannelActivity {
                connector_id: row.try_get("connector_id")?,
                station: row.try_get("station")?,
                module_index: row.try_get("module_index")?,
                channel: row.try_get("channel")?,
                samples: row.try_get("samples")?,
                changes: row.try_get("changes")?,
                raw_min: optional_u32(&row, "raw_min")?,
                raw_max: optional_u32(&row, "raw_max")?,
                decoded_min: row.try_get("decoded_min")?,
                decoded_max: row.try_get("decoded_max")?,
                last_change_millis: row.try_get("last_change_millis")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use snet_protocol::IoKind;

    fn block(raw: u16, status: u16) -> IoScanBlock {
        let decoded = f64::from(raw) / 32.0 - 250.0;
        let sample = |channel| IoSample {
            channel,
            kind: IoKind::Ai,
            signal_type: 0x2e,
            signal_name: None,
            raw_value: Some(u32::from(raw)),
            status_raw: status,
            diagnostic: if status == 0 {
                IoDiagnostic::Normal
            } else {
                IoDiagnostic::ChannelAbnormal
            },
            decoded_value: Some(decoded),
            value: (status == 0).then_some(decoded),
            unit: Some("℃".into()),
            raw_record: vec![0; 28],
        };
        IoScanBlock {
            station: 2,
            subtype: 4,
            modules: vec![IoModule {
                module_index: 3,
                node_address: 40,
                board_type: 6,
                board_name: Some("UW5214".into()),
                online: true,
                raw: vec![0; 512],
                samples: vec![sample(0), sample(1)],
            }],
        }
    }

    #[test]
    fn recorder_writes_baseline_changes_and_keepalives_only() {
        let mut recorder = SnetIoHistoryRecorder::default();
        let t0 = Utc::now();
        let at = |millis| t0 + Duration::milliseconds(millis);
        let first = recorder.select("io", t0, &block(9000, 0));
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|row| !row.point.changed));
        assert!(recorder.select("io", at(1000), &block(9000, 0)).is_empty());
        // Each connector keeps its own baselines.
        assert_eq!(recorder.select("other", at(1000), &block(9000, 0)).len(), 2);
        let changed = recorder.select("io", at(2000), &block(9001, 0));
        assert_eq!(changed.len(), 2);
        assert!(changed.iter().all(|row| row.point.changed));
        let status = recorder.select("io", at(3000), &block(9001, 0x10));
        assert!(status.iter().all(|row| row.point.changed));
        assert_eq!(status[0].point.value, None);
        assert_eq!(status[0].point.diagnostic, IoDiagnostic::ChannelAbnormal);
        assert!(recorder
            .select("io", at(12_999), &block(9001, 0x10))
            .is_empty());
        let keepalive = recorder.select("io", at(13_000), &block(9001, 0x10));
        assert_eq!(keepalive.len(), 2);
        assert!(keepalive.iter().all(|row| !row.point.changed));
        recorder.reset();
        let rebaselined = recorder.select("io", at(14_000), &block(9002, 0));
        assert_eq!(rebaselined.len(), 2);
        assert!(rebaselined.iter().all(|row| !row.point.changed));
    }

    #[tokio::test]
    async fn history_activity_and_purge_follow_the_retention_window() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::migrate(&pool).await.unwrap();
        let now = Utc::now();
        let mut recorder = SnetIoHistoryRecorder::default();
        for (offset, raw) in [(-5000, 100u16), (-30, 200), (-25, 200), (-10, 150)] {
            let at = now + Duration::seconds(offset);
            let scan = block(raw, 0);
            let rows = recorder.select("io", at, &scan);
            persist_snet_io_history(&pool, "io", &rows).await.unwrap();
            persist_snet_io_block(&pool, "io", "test", at, 15, 60, &scan)
                .await
                .unwrap();
        }
        let query = SnetIoHistoryQuery {
            connector_id: "io".into(),
            station: 2,
            module_index: 3,
            channel: 1,
            window_seconds: u32::MAX,
            limit: 100,
        };
        // The 5000 s old row is outside the clamped one-hour window even
        // before any purge runs; the unchanged -25 s scan wrote nothing.
        let points = list_snet_io_channel_history(&pool, &query).await.unwrap();
        assert_eq!(
            points.iter().map(|p| p.raw_value).collect::<Vec<_>>(),
            [Some(200), Some(150)]
        );
        assert_eq!(points[1].diagnostic, IoDiagnostic::Normal);
        assert_eq!(points[1].decoded_value, Some(150.0 / 32.0 - 250.0));
        assert!(points.iter().all(|p| p.changed));
        let newest = list_snet_io_channel_history(
            &pool,
            &SnetIoHistoryQuery {
                limit: 1,
                ..query.clone()
            },
        )
        .await
        .unwrap();
        assert_eq!(newest.len(), 1);
        assert_eq!(newest[0].raw_value, Some(150));

        let activity = list_snet_io_activity(&pool, Some("io"), 60).await.unwrap();
        assert_eq!(activity.len(), 2);
        let ch1 = &activity[1];
        assert_eq!((ch1.channel, ch1.samples, ch1.changes), (1, 2, 2));
        assert_eq!((ch1.raw_min, ch1.raw_max), (Some(150), Some(200)));
        assert_eq!(
            ch1.last_change_millis,
            Some((now + Duration::seconds(-10)).timestamp_millis())
        );
        assert!(list_snet_io_activity(&pool, Some("missing"), 60)
            .await
            .unwrap()
            .is_empty());

        let cutoff = now - Duration::seconds(i64::from(SNET_IO_HISTORY_RETENTION_SECONDS));
        // Two channel rows and one module bucket from the stale scan.
        assert_eq!(purge_snet_io_history(&pool, cutoff).await.unwrap(), 3);
        assert_eq!(purge_snet_io_history(&pool, cutoff).await.unwrap(), 0);
        let channel_rows: i64 = sqlx::query_scalar("select count(*) from snet_io_channel_history")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(channel_rows, 4);
        let module_rows: i64 = sqlx::query_scalar("select count(*) from snet_io_module_history")
            .fetch_one(&pool)
            .await
            .unwrap();
        // The -30/-25/-10 s scans share one 60 s bucket unless a minute
        // boundary falls between them.
        let buckets: std::collections::HashSet<i64> = [-30, -25, -10]
            .into_iter()
            .map(|offset| (now + Duration::seconds(offset)).timestamp().div_euclid(60))
            .collect();
        assert_eq!(module_rows, buckets.len() as i64);
        pool.close().await;
    }
}
