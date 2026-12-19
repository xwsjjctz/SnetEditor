//! Latest controller status (Type-1 subtype 1) and module communication
//! counters (Type-1 subtype 23). Neither joins engineering tags.
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::Serialize;
use snet_protocol::{assess_io_comm, ControllerStatus, IoCommBlock, IoCommState};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};
use std::collections::{HashMap, VecDeque};

/// Counter deltas are reported over roughly this window.
pub const SNET_IO_COMM_WINDOW_MILLIS: i64 = 10_000;
/// A baseline younger than this would make the deltas meaningless.
pub const SNET_IO_COMM_MIN_WINDOW_MILLIS: i64 = 2_000;

type CommBaseline = (i64, Vec<[u32; 4]>);

/// Keeps recent counter observations per station so each write can carry a
/// baseline about [`SNET_IO_COMM_WINDOW_MILLIS`] old.
#[derive(Debug, Default)]
pub struct SnetIoCommRecorder {
    recent: HashMap<(String, u8), VecDeque<CommBaseline>>,
}

impl SnetIoCommRecorder {
    pub fn baseline(
        &mut self,
        connector_id: &str,
        observed_at: DateTime<Utc>,
        block: &IoCommBlock,
    ) -> Option<CommBaseline> {
        let millis = observed_at.timestamp_millis();
        let queue = self
            .recent
            .entry((connector_id.to_owned(), block.station))
            .or_default();
        // Out-of-order input (e.g. a replay restarting) cannot be compared.
        if queue.back().is_some_and(|(at, _)| *at > millis) {
            queue.clear();
        }
        queue.push_back((millis, block.counters.clone()));
        while queue.len() > 1 && queue[1].0 <= millis - SNET_IO_COMM_WINDOW_MILLIS {
            queue.pop_front();
        }
        let (at, counters) = queue.front()?;
        (millis - at >= SNET_IO_COMM_MIN_WINDOW_MILLIS).then(|| (*at, counters.clone()))
    }
}

fn check_stale(stale_after_seconds: u32) -> Result<()> {
    if stale_after_seconds == 0 {
        bail!("SNet stale interval must be positive");
    }
    Ok(())
}

pub async fn persist_snet_controller_status(
    pool: &SqlitePool,
    connector_id: &str,
    sender: &str,
    received_at: DateTime<Utc>,
    stale_after_seconds: u32,
    status: &ControllerStatus,
) -> Result<()> {
    check_stale(stale_after_seconds)?;
    sqlx::query("insert into snet_controller_latest (connector_id, station, snet_address, status_json, sender, observed_at, observed_millis, stale_after_seconds) values (?1,?2,?3,?4,?5,?6,?7,?8) on conflict(connector_id, station, snet_address) do update set status_json=excluded.status_json, sender=excluded.sender, observed_at=excluded.observed_at, observed_millis=excluded.observed_millis, stale_after_seconds=excluded.stale_after_seconds where excluded.observed_millis >= snet_controller_latest.observed_millis")
        .bind(connector_id)
        .bind(status.station)
        .bind(status.snet_address)
        .bind(serde_json::to_string(status)?)
        .bind(sender)
        .bind(received_at.to_rfc3339())
        .bind(received_at.timestamp_millis())
        .bind(stale_after_seconds)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn persist_snet_io_comm(
    pool: &SqlitePool,
    connector_id: &str,
    sender: &str,
    received_at: DateTime<Utc>,
    stale_after_seconds: u32,
    block: &IoCommBlock,
    baseline: Option<&CommBaseline>,
) -> Result<()> {
    check_stale(stale_after_seconds)?;
    let baseline_json = baseline
        .map(|(_, counters)| serde_json::to_string(counters))
        .transpose()?;
    sqlx::query("insert into snet_io_comm_latest (connector_id, station, counters_json, baseline_json, baseline_millis, sender, observed_at, observed_millis, stale_after_seconds) values (?1,?2,?3,?4,?5,?6,?7,?8,?9) on conflict(connector_id, station) do update set counters_json=excluded.counters_json, baseline_json=excluded.baseline_json, baseline_millis=excluded.baseline_millis, sender=excluded.sender, observed_at=excluded.observed_at, observed_millis=excluded.observed_millis, stale_after_seconds=excluded.stale_after_seconds where excluded.observed_millis >= snet_io_comm_latest.observed_millis")
        .bind(connector_id)
        .bind(block.station)
        .bind(serde_json::to_string(&block.counters)?)
        .bind(baseline_json)
        .bind(baseline.map(|(at, _)| *at))
        .bind(sender)
        .bind(received_at.to_rfc3339())
        .bind(received_at.timestamp_millis())
        .bind(stale_after_seconds)
        .execute(pool)
        .await?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SnetControllerSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub status: ControllerStatus,
    pub sender: String,
    pub observed_at: String,
    pub observed_millis: i64,
    pub fresh: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct SnetIoCommModule {
    pub module_index: u8,
    pub counters: [u32; 4],
    /// Change since the baseline; None while pending or after a reset.
    pub delta: Option<[u32; 4]>,
    pub state: IoCommState,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SnetIoCommSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub sender: String,
    pub observed_at: String,
    pub observed_millis: i64,
    pub fresh: bool,
    /// Span between baseline and latest observation, when a baseline exists.
    pub window_millis: Option<i64>,
    pub modules: Vec<SnetIoCommModule>,
}

fn station_filters(
    builder: &mut QueryBuilder<'_, Sqlite>,
    connector_id: Option<&str>,
    station: Option<u8>,
) {
    if let Some(id) = connector_id {
        builder
            .push(" and connector_id = ")
            .push_bind(id.to_owned());
    }
    if let Some(station) = station {
        builder.push(" and station = ").push_bind(station);
    }
}

fn is_fresh(row: &sqlx::sqlite::SqliteRow, now: i64) -> Result<bool> {
    Ok(row
        .try_get::<i64, _>("observed_millis")?
        .saturating_add(row.try_get::<i64, _>("stale_after_seconds")? * 1000)
        >= now)
}

pub async fn list_snet_controllers(
    pool: &SqlitePool,
    connector_id: Option<&str>,
    station: Option<u8>,
) -> Result<Vec<SnetControllerSnapshot>> {
    let now = Utc::now().timestamp_millis();
    let mut builder = QueryBuilder::<Sqlite>::new("select * from snet_controller_latest where 1=1");
    station_filters(&mut builder, connector_id, station);
    builder.push(" order by connector_id, station, snet_address");
    let rows = builder.build().fetch_all(pool).await?;
    rows.into_iter()
        .map(|row| {
            Ok(SnetControllerSnapshot {
                connector_id: row.try_get("connector_id")?,
                station: row.try_get("station")?,
                status: serde_json::from_str(row.try_get("status_json")?)?,
                sender: row.try_get("sender")?,
                observed_at: row.try_get("observed_at")?,
                observed_millis: row.try_get("observed_millis")?,
                fresh: is_fresh(&row, now)?,
            })
        })
        .collect()
}

pub async fn list_snet_io_comm(
    pool: &SqlitePool,
    connector_id: Option<&str>,
    station: Option<u8>,
) -> Result<Vec<SnetIoCommSnapshot>> {
    let now = Utc::now().timestamp_millis();
    let mut builder = QueryBuilder::<Sqlite>::new("select * from snet_io_comm_latest where 1=1");
    station_filters(&mut builder, connector_id, station);
    builder.push(" order by connector_id, station");
    let rows = builder.build().fetch_all(pool).await?;
    rows.into_iter()
        .map(|row| {
            let counters: Vec<[u32; 4]> = serde_json::from_str(row.try_get("counters_json")?)?;
            let baseline: Option<Vec<[u32; 4]>> = row
                .try_get::<Option<String>, _>("baseline_json")?
                .map(|json| serde_json::from_str(&json))
                .transpose()?
                .filter(|rows: &Vec<[u32; 4]>| rows.len() == counters.len());
            let observed_millis: i64 = row.try_get("observed_millis")?;
            let window_millis = baseline
                .as_ref()
                .and(row.try_get::<Option<i64>, _>("baseline_millis")?)
                .map(|at| observed_millis - at);
            let modules = counters
                .iter()
                .enumerate()
                .map(|(index, now)| {
                    let (delta, state) = match &baseline {
                        Some(before) => assess_io_comm(before[index], *now),
                        None => (None, IoCommState::Pending),
                    };
                    SnetIoCommModule {
                        module_index: index as u8,
                        counters: *now,
                        delta,
                        state,
                    }
                })
                .collect();
            Ok(SnetIoCommSnapshot {
                connector_id: row.try_get("connector_id")?,
                station: row.try_get("station")?,
                sender: row.try_get("sender")?,
                observed_at: row.try_get("observed_at")?,
                observed_millis,
                fresh: is_fresh(&row, now)?,
                window_millis,
                modules,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn comm(station: u8, base: u32) -> IoCommBlock {
        let mut counters = vec![[base, base, base, base]; 64];
        counters[17] = [base, base, 0, 0];
        IoCommBlock { station, counters }
    }

    fn controller(snet_address: u8, cpu: u32) -> ControllerStatus {
        ControllerStatus {
            station: 0,
            snet_address,
            hardware_code: 0x82,
            cnet_ok: [true, true],
            project_id: 0x1122_3344_5566_7788,
            rdb_version: 80,
            apu_version: 1583,
            program_version: 20_051_212,
            io_version: 212,
            run_flags: 0xC7,
            main_run: snet_address == 2,
            system_time_seconds: Some(7683),
            cpu_usage_percent: cpu,
            memory_total: 1024,
            memory_free: 512,
            memory_usage_percent: Some(50),
            cnet_load_raw: [1, 2],
            raw: vec![0; 0xC0],
        }
    }

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::migrate(&pool).await.unwrap();
        pool
    }

    #[test]
    fn recorder_keeps_a_baseline_about_one_window_old() {
        let mut recorder = SnetIoCommRecorder::default();
        let t0 = Utc::now();
        let at = |ms| t0 + Duration::milliseconds(ms);
        assert!(recorder.baseline("io", t0, &comm(0, 0)).is_none());
        // Younger than the minimum window.
        assert!(recorder.baseline("io", at(1500), &comm(0, 1)).is_none());
        let (base_at, base) = recorder.baseline("io", at(2000), &comm(0, 2)).unwrap();
        assert_eq!((base_at, base[0][0]), (t0.timestamp_millis(), 0));
        for ms in (2500..12_000).step_by(500) {
            recorder.baseline("io", at(ms), &comm(0, 3));
        }
        // At 12 s the newest observation at least 10 s old is the 2 s one.
        let (base_at, base) = recorder.baseline("io", at(12_000), &comm(0, 99)).unwrap();
        assert_eq!(base_at, at(2000).timestamp_millis());
        assert_eq!(base[0][0], 2);
        // Stations and connectors keep separate baselines.
        assert!(recorder.baseline("io", at(12_000), &comm(1, 0)).is_none());
        assert!(recorder
            .baseline("other", at(12_000), &comm(0, 0))
            .is_none());
        // Going back in time restarts the window.
        assert!(recorder.baseline("io", at(5_000), &comm(0, 5)).is_none());
    }

    #[tokio::test]
    async fn controller_rows_keep_the_newest_status_per_controller() {
        let pool = pool().await;
        let now = Utc::now();
        persist_snet_controller_status(
            &pool,
            "c",
            "203.0.113.2:65533",
            now,
            15,
            &controller(2, 12),
        )
        .await
        .unwrap();
        persist_snet_controller_status(
            &pool,
            "c",
            "203.0.113.3:65533",
            now,
            15,
            &controller(3, 27),
        )
        .await
        .unwrap();
        // An older replayed status does not overwrite the newer one.
        persist_snet_controller_status(
            &pool,
            "c",
            "203.0.113.2:65533",
            now - Duration::seconds(60),
            15,
            &controller(2, 99),
        )
        .await
        .unwrap();
        let rows = list_snet_controllers(&pool, Some("c"), None).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status.snet_address, 2);
        assert_eq!(rows[0].status.cpu_usage_percent, 12);
        assert!(rows[0].status.main_run && !rows[1].status.main_run);
        assert!(rows.iter().all(|row| row.fresh));
        assert!(list_snet_controllers(&pool, Some("c"), Some(1))
            .await
            .unwrap()
            .is_empty());
        assert!(
            persist_snet_controller_status(&pool, "c", "s", now, 0, &controller(2, 0))
                .await
                .is_err()
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn comm_rows_report_states_from_the_stored_baseline() {
        let pool = pool().await;
        let now = Utc::now();
        persist_snet_io_comm(&pool, "c", "s", now, 15, &comm(0, 100), None)
            .await
            .unwrap();
        let pending = list_snet_io_comm(&pool, None, None).await.unwrap();
        assert_eq!(pending[0].window_millis, None);
        assert!(pending[0]
            .modules
            .iter()
            .all(|m| m.state == IoCommState::Pending && m.delta.is_none()));

        let later = now + Duration::seconds(10);
        let baseline = (now.timestamp_millis(), comm(0, 100).counters);
        let mut current = comm(0, 150);
        current.counters[3] = [90, 150, 90, 150]; // went backwards
        current.counters[17] = [150, 150, 0, 0];
        current.counters[20] = [100, 100, 100, 100];
        persist_snet_io_comm(&pool, "c", "s", later, 15, &current, Some(&baseline))
            .await
            .unwrap();
        let rows = list_snet_io_comm(&pool, Some("c"), Some(0)).await.unwrap();
        let snapshot = &rows[0];
        assert_eq!(snapshot.window_millis, Some(10_000));
        assert_eq!(snapshot.modules.len(), 64);
        assert_eq!(snapshot.modules[0].state, IoCommState::Normal);
        assert_eq!(snapshot.modules[0].delta, Some([50; 4]));
        assert_eq!(snapshot.modules[3].state, IoCommState::Reset);
        assert_eq!(snapshot.modules[17].state, IoCommState::NoResponse);
        assert_eq!(snapshot.modules[20].state, IoCommState::Stalled);
        // A late older write does not replace the newer counters.
        persist_snet_io_comm(&pool, "c", "s", now, 15, &comm(0, 1), None)
            .await
            .unwrap();
        let rows = list_snet_io_comm(&pool, Some("c"), None).await.unwrap();
        assert_eq!(rows[0].modules[0].counters, [150; 4]);
        pool.close().await;
    }
}
