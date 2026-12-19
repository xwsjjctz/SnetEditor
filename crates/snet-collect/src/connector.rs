//! The read-only multicast receiver and its persistence worker.

use crate::config::SnetConnectorConfig;
use crate::event::SnetEvent;
use anyhow::{Context, Result};
use snet_protocol::{
    parse_data_frame, DatagramDeduplicator, Error as SnetError, ParseOptions, PointAddress,
    PureRustBlackBox, RdbBlock, SnetDataBlock, SnetFrame, StatusKind, StatusSample,
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, sync::mpsc};
use tracing::{debug, info, warn};

use crate::MAX_UDP_DATAGRAM_LEN;

const IO_HISTORY_PURGE_INTERVAL: Duration = Duration::from_secs(60);

/// Read-only SNet multicast adapter. It never sends data to SNet nodes.
pub struct SnetConnector {
    config: SnetConnectorConfig,
    bind_address: SocketAddr,
    multicast_groups: Vec<std::net::Ipv4Addr>,
    interface_address: std::net::Ipv4Addr,
    parse_options: ParseOptions,
    snapshot_sender: Option<mpsc::Sender<SnetSnapshotBatch>>,
}

/// One decoded datagram handed to the persistence worker (and, via [`SnapshotTap`], to live
/// consumers such as the HMI backend).
#[derive(Clone, Debug)]
pub struct SnetSnapshotBatch {
    pub connector_id: String,
    pub sender: String,
    pub received_at: chrono::DateTime<chrono::Utc>,
    pub stale_after_seconds: u32,
    pub history_interval_seconds: u32,
    pub block: SnetDataBlock,
}

/// Fan-out of every decoded batch after it was persisted. Subscribers that lag lose the
/// oldest batches (broadcast semantics); persistence is never held up by them.
pub type SnapshotTap = tokio::sync::broadcast::Sender<std::sync::Arc<SnetSnapshotBatch>>;

/// A tap with room for `capacity` batches per subscriber.
pub fn snapshot_tap(capacity: usize) -> SnapshotTap {
    tokio::sync::broadcast::channel(capacity.max(1)).0
}

impl SnetConnector {
    /// Receive, decode and persist, without producing transition events.
    pub fn new(
        config: SnetConnectorConfig,
        snapshot_sender: mpsc::Sender<SnetSnapshotBatch>,
    ) -> Result<Self> {
        Self::with_optional_snapshot_sender(config, Some(snapshot_sender))
    }

    /// Compatibility constructor for callers that also attach an event sink.
    pub fn with_snapshot_sender(
        config: SnetConnectorConfig,
        snapshot_sender: mpsc::Sender<SnetSnapshotBatch>,
    ) -> Result<Self> {
        Self::with_optional_snapshot_sender(config, Some(snapshot_sender))
    }

    fn with_optional_snapshot_sender(
        config: SnetConnectorConfig,
        snapshot_sender: Option<mpsc::Sender<SnetSnapshotBatch>>,
    ) -> Result<Self> {
        config.validate()?;
        let bind_address = config.bind_address()?;
        let multicast_groups = config.multicast_groups()?;
        let interface_address = config.interface_address()?;
        let parse_options = ParseOptions {
            expected_project_id: config.expected_project_id()?,
            allow_special_project_marker: config.allow_special_project_marker,
            ..ParseOptions::default()
        };
        Ok(Self {
            config,
            bind_address,
            multicast_groups,
            interface_address,
            parse_options,
            snapshot_sender,
        })
    }

    pub fn source_id(&self) -> &str {
        &self.config.id
    }

    pub fn source_name(&self) -> &str {
        &self.config.name
    }

    /// Bind, join the multicast groups and receive until the socket fails.
    ///
    /// Every decoded datagram is forwarded to the snapshot worker; AS/QS
    /// transitions are additionally sent to `events`. The first observation of a
    /// point only establishes the baseline, so a fresh receiver never replays a
    /// startup storm of unchanged statuses.
    pub async fn listen(&self, events: mpsc::Sender<SnetEvent>) -> Result<()> {
        let socket = UdpSocket::bind(self.bind_address)
            .await
            .with_context(|| format!("failed to bind SNet socket at {}", self.bind_address))?;
        for group in &self.multicast_groups {
            socket
                .join_multicast_v4(*group, self.interface_address)
                .with_context(|| {
                    // 10049 = WSAEADDRNOTAVAIL：最常见的原因是
                    // --interface-address / --connector 的 interface 不是本机网卡上真实存在的地址
                    // （网卡换过 IP、或参数是从别的机柜抄过来的）。
                    format!(
                        "failed to join SNet multicast group {group} on interface {} \
                         (该地址必须在本机网卡上真实存在，否则会报 10049；\
                         用 ipconfig / ip addr 核对，或改 --interface-address / connector 的 interface=)",
                        self.interface_address
                    )
                })?;
        }
        info!(
            connector_id = %self.config.id,
            bind_address = %self.bind_address,
            groups = ?self.multicast_groups,
            interface = %self.interface_address,
            "SNet multicast listener ready"
        );

        let mut buffer = vec![0u8; MAX_UDP_DATAGRAM_LEN];
        let mut states = StatusStateTracker::new(&self.config);
        let dedup_clock = Instant::now();
        let mut ab_dedup = DatagramDeduplicator::new(Duration::from_millis(250));
        loop {
            let (length, peer) = socket.recv_from(&mut buffer).await?;
            let datagram = &buffer[..length];
            let frame = match SnetFrame::parse_with_options(datagram, self.parse_options) {
                Ok(frame) => frame,
                Err(error) => {
                    debug!(connector_id = %self.config.id, %peer, %error, "discarding invalid SNet datagram");
                    continue;
                }
            };
            let block = match parse_data_frame(&frame, Some(&PureRustBlackBox)) {
                Ok(Some(block)) => block,
                Ok(None) => continue,
                Err(SnetError::UnsupportedRdbSubtype(subtype)) => {
                    debug!(connector_id = %self.config.id, %peer, subtype, "ignoring unsupported SNet RDB subtype");
                    continue;
                }
                Err(error) => {
                    warn!(connector_id = %self.config.id, %peer, %error, "discarding undecodable SNet RDB datagram");
                    continue;
                }
            };
            let elapsed = u64::try_from(dedup_clock.elapsed().as_millis()).unwrap_or(u64::MAX);
            if !ab_dedup.accept(datagram, elapsed) {
                debug!(connector_id = %self.config.id, %peer, "discarding duplicate SNet A/B datagram");
                continue;
            }
            if let Some(snapshot_sender) = &self.snapshot_sender {
                if let Err(error) = snapshot_sender.try_send(SnetSnapshotBatch {
                    connector_id: self.config.id.clone(),
                    sender: peer.to_string(),
                    received_at: chrono::Utc::now(),
                    stale_after_seconds: self.config.stale_after_seconds,
                    history_interval_seconds: self.config.history_interval_seconds,
                    block: block.clone(),
                }) {
                    warn!(connector_id = %self.config.id, %peer, %error, "SNet snapshot queue unavailable; dropping decoded block");
                }
            }
            let SnetDataBlock::Rdb(block) = block else {
                continue;
            };
            for event in states.observe(block, peer) {
                events
                    .send(event)
                    .await
                    .context("SNet event sink stopped")?;
            }
        }
    }
}

async fn purge_expired_io_history(pool: &sqlx::SqlitePool) {
    let cutoff = chrono::Utc::now()
        - chrono::Duration::seconds(i64::from(snet_store::SNET_IO_HISTORY_RETENTION_SECONDS));
    match snet_store::purge_snet_io_history(pool, cutoff).await {
        Ok(0) => {}
        Ok(removed) => debug!(removed, "purged expired SNet I/O history"),
        Err(error) => warn!(%error, "failed to purge expired SNet I/O history"),
    }
}

/// Persists decoded blocks and keeps the physical I/O history to its rolling
/// window. Expired rows are purged at start-up and then every minute.
pub async fn run_snet_snapshot_worker(
    pool: sqlx::SqlitePool,
    receiver: mpsc::Receiver<SnetSnapshotBatch>,
) {
    run_snet_snapshot_worker_with_tap(pool, receiver, None).await;
}

/// [`run_snet_snapshot_worker`] that also forwards every batch to `tap` (after persisting).
pub async fn run_snet_snapshot_worker_with_tap(
    pool: sqlx::SqlitePool,
    mut receiver: mpsc::Receiver<SnetSnapshotBatch>,
    tap: Option<SnapshotTap>,
) {
    purge_expired_io_history(&pool).await;
    let mut purge = tokio::time::interval_at(
        tokio::time::Instant::now() + IO_HISTORY_PURGE_INTERVAL,
        IO_HISTORY_PURGE_INTERVAL,
    );
    purge.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut history = snet_store::SnetIoHistoryRecorder::default();
    let mut comm = snet_store::SnetIoCommRecorder::default();
    loop {
        let batch = tokio::select! {
            batch = receiver.recv() => match batch {
                Some(batch) => batch,
                None => break,
            },
            _ = purge.tick() => {
                purge_expired_io_history(&pool).await;
                continue;
            }
        };
        let result = match &batch.block {
            SnetDataBlock::Rdb(block) => {
                snet_store::persist_snet_block(
                    &pool,
                    &batch.connector_id,
                    &batch.sender,
                    batch.received_at,
                    batch.stale_after_seconds,
                    batch.history_interval_seconds,
                    block,
                )
                .await
            }
            SnetDataBlock::Io(block) => {
                let rows = history.select(&batch.connector_id, batch.received_at, block);
                let mut result = snet_store::persist_snet_io_block(
                    &pool,
                    &batch.connector_id,
                    &batch.sender,
                    batch.received_at,
                    batch.stale_after_seconds,
                    batch.history_interval_seconds,
                    block,
                )
                .await;
                if result.is_ok() {
                    result = snet_store::persist_snet_io_history(&pool, &batch.connector_id, &rows)
                        .await;
                }
                if result.is_err() {
                    history.reset();
                }
                result
            }
            SnetDataBlock::Controller(status) => {
                snet_store::persist_snet_controller_status(
                    &pool,
                    &batch.connector_id,
                    &batch.sender,
                    batch.received_at,
                    batch.stale_after_seconds,
                    status,
                )
                .await
            }
            SnetDataBlock::IoComm(block) => {
                let baseline = comm.baseline(&batch.connector_id, batch.received_at, block);
                snet_store::persist_snet_io_comm(
                    &pool,
                    &batch.connector_id,
                    &batch.sender,
                    batch.received_at,
                    batch.stale_after_seconds,
                    block,
                    baseline.as_ref(),
                )
                .await
            }
        };
        if let Err(error) = result {
            warn!(connector_id = %batch.connector_id, %error, "failed to persist SNet point snapshot block");
        }
        if let Some(tap) = &tap {
            // No subscriber is not an error: the HMI may not be enabled.
            let _ = tap.send(std::sync::Arc::new(batch));
        }
    }
}

struct StatusStateTracker {
    connector_id: String,
    connector_name: String,
    previous: HashMap<(PointAddress, StatusKind), u16>,
}

impl StatusStateTracker {
    fn new(config: &SnetConnectorConfig) -> Self {
        Self {
            connector_id: config.id.clone(),
            connector_name: config.name.clone(),
            previous: HashMap::new(),
        }
    }

    /// The first observation of every point establishes a baseline. Only later
    /// transitions become events, preventing a startup event storm.
    fn observe(&mut self, block: RdbBlock, peer: SocketAddr) -> Vec<SnetEvent> {
        let RdbBlock::Status(block) = block else {
            return Vec::new();
        };
        block
            .samples
            .into_iter()
            .filter_map(|sample| self.observe_status(block.kind, sample, peer))
            .collect()
    }

    fn observe_status(
        &mut self,
        kind: StatusKind,
        sample: StatusSample,
        peer: SocketAddr,
    ) -> Option<SnetEvent> {
        let key = (sample.address, kind);
        let previous = self.previous.insert(key, sample.raw)?;
        if previous == sample.raw {
            return None;
        }
        Some(SnetEvent::status_changed(
            &self.connector_id,
            &self.connector_name,
            kind,
            sample.address,
            previous,
            sample.raw,
            &peer.to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::{StatusBlock, StatusSample};

    fn config() -> SnetConnectorConfig {
        SnetConnectorConfig {
            id: "snet-main".into(),
            name: "Main SNet".into(),
            enabled: true,
            bind_address: "0.0.0.0:46286".into(),
            multicast_groups: vec!["225.10.10.0".into()],
            interface_address: "0.0.0.0".into(),
            expected_project_id: None,
            allow_special_project_marker: true,
            allowed_senders: Vec::new(),
            stale_after_seconds: 15,
            history_interval_seconds: 60,
        }
    }

    fn status(raw: u16) -> RdbBlock {
        RdbBlock::Status(StatusBlock {
            station: 9,
            group: 2,
            chunk: 3,
            kind: StatusKind::Alarm,
            samples: vec![StatusSample {
                address: PointAddress {
                    station: 9,
                    packed_index: 0x2600,
                },
                raw,
            }],
        })
    }

    #[test]
    fn first_status_is_baseline_and_only_changes_emit() {
        let mut tracker = StatusStateTracker::new(&config());
        let peer = "192.0.2.10:46286".parse().unwrap();
        assert!(tracker.observe(status(0), peer).is_empty());
        assert!(tracker.observe(status(0), peer).is_empty());
        let events = tracker.observe(status(4), peer);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source_id, "snet-main:station-9:point-2600");
        assert_eq!(events[0].payload["old_raw"], 0);
        assert_eq!(events[0].payload["new_raw"], 4);
        assert_eq!(events[0].payload["status_kind"], "alarm");
        assert_eq!(events[0].event_type, "control.rdb.alarm_status.changed");
    }

    async fn memory_pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        snet_store::migrate(&pool).await.unwrap();
        pool
    }

    /// One scan frame carrying two synthetic AO boards (32 AO channels).
    fn fixture_block() -> SnetDataBlock {
        let ao = &snet_protocol::synthetic::demo_modules()[2];
        let bytes = snet_protocol::synthetic::io_scan_datagram(0, 3, ao, ao);
        parse_data_frame(&SnetFrame::parse(&bytes).unwrap(), Some(&PureRustBlackBox))
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn snapshot_worker_persists_physical_scan_batches_without_network() {
        let pool = memory_pool().await;
        let (sender, receiver) = mpsc::channel(1);
        sender
            .send(SnetSnapshotBatch {
                connector_id: "io-worker".into(),
                sender: "recorded".into(),
                received_at: chrono::Utc::now(),
                stale_after_seconds: 15,
                history_interval_seconds: 60,
                block: fixture_block(),
            })
            .await
            .unwrap();
        drop(sender);
        run_snet_snapshot_worker(pool.clone(), receiver).await;
        let rows = snet_store::list_snet_io_snapshots(
            &pool,
            &snet_store::SnetIoQuery {
                connector_id: Some("io-worker".into()),
                limit: 100,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(rows.len(), 32);
        assert!(rows
            .iter()
            .all(|row| row.sample.kind == snet_protocol::IoKind::Ao));
        let history = snet_store::list_snet_io_activity(&pool, Some("io-worker"), 60)
            .await
            .unwrap();
        assert_eq!(history.len(), 32);
        assert!(history
            .iter()
            .all(|row| row.samples == 1 && row.changes == 0));
        pool.close().await;
    }

    #[tokio::test]
    async fn snapshot_worker_purges_expired_history_on_start() {
        let pool = memory_pool().await;
        let expired = chrono::Utc::now().timestamp_millis() - 3_601_000;
        sqlx::query("insert into snet_io_channel_history (connector_id, station, module_index, channel, observed_millis, raw_value, status_raw, diagnostic, changed) values ('io', 0, 0, 0, ?1, 1, 0, 'normal', 0), ('io', 0, 0, 1, ?2, 1, 0, 'normal', 0)")
            .bind(expired)
            .bind(expired + 60_000)
            .execute(&pool)
            .await
            .unwrap();
        let (sender, receiver) = mpsc::channel(1);
        drop(sender);
        run_snet_snapshot_worker(pool.clone(), receiver).await;
        let left: i64 = sqlx::query_scalar("select count(*) from snet_io_channel_history")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 1);
        pool.close().await;
    }
}
