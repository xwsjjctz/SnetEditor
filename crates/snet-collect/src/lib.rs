//! Read-only UWin SNet multicast collection.
//!
//! This crate owns the only socket in the workspace: it binds a UDP port, joins
//! IPv4 multicast groups, decodes each datagram with [`snet_protocol`], drops
//! A/B duplicates, forwards decoded blocks to [`snet_store`] and — when a sink is
//! attached — turns AS/QS transitions into [`SnetEvent`] values.
//!
//! There is deliberately no `send`/`send_to` call anywhere in this crate: the
//! tool observes the DCS network, it never speaks on it.

pub mod config;
pub mod connector;
pub mod event;
pub mod sink;

pub use config::{parse_connector_specs, SnetConnectorConfig};
pub use connector::{
    run_snet_snapshot_worker, run_snet_snapshot_worker_with_tap, snapshot_tap, SnapshotTap,
    SnetConnector, SnetSnapshotBatch,
};
pub use event::{SnetEvent, SnetEventLevel};
pub use sink::{run_stdout_sink, StdoutSink};

/// Largest UDP datagram an SNet frame can arrive in.
pub const MAX_UDP_DATAGRAM_LEN: usize = 65_535;
