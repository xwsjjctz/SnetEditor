//! Standalone, read-only SNet power-on verification adapter.
//!
//! The socket path only binds, joins IPv4 multicast groups, and receives UDP
//! datagrams. It has no `send`/`send_to` call and never opens a database, so it
//! can run next to a live DCS before any project has been imported.

use anyhow::{bail, Context, Result};
use clap::Args as ClapArgs;
use snet_protocol::{
    analyze_commissioning_capture, parse_project_directory, read_capture, write_capture,
    CaptureRecord, CommissioningCriteria, CommissioningReport, ParseOptions,
};
use std::{
    fs,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    time::Duration,
};
use tokio::{net::UdpSocket, time::Instant};

const MAX_UDP_DATAGRAM_LEN: usize = 65_535;

#[derive(Clone, Debug, ClapArgs)]
pub struct SnetPowerOnCheckArgs {
    /// Re-analyze an existing .snetcap file instead of opening a live socket.
    #[arg(long, value_name = "PATH")]
    pub input: Option<PathBuf>,

    /// Local UDP address used for live capture.
    #[arg(long, default_value = "0.0.0.0:46286", value_name = "IP:PORT")]
    pub bind_address: SocketAddr,

    /// Explicit local IPv4 interface used to join multicast during live capture.
    #[arg(long, value_name = "IP")]
    pub interface_address: Option<Ipv4Addr>,

    /// Multicast group to join. Repeat for multiple groups; commissioning should
    /// normally run SNet A and B separately so evidence remains attributable.
    #[arg(
        long = "multicast-group",
        value_name = "IP",
        default_values = ["225.10.10.0", "225.10.10.1", "225.10.11.0", "225.10.11.1"]
    )]
    pub multicast_groups: Vec<Ipv4Addr>,

    /// Live observation duration.
    #[arg(long, default_value_t = 60, value_name = "SECONDS")]
    pub duration_seconds: u64,

    /// UWin engineering project root. Repeat once per control station.
    #[arg(long = "project", value_name = "DIRECTORY")]
    pub project_directories: Vec<PathBuf>,

    /// UWin System/unit_0.ut or an explicit ID-to-name unit.ini shared by projects.
    #[arg(long, value_name = "PATH")]
    pub unit_catalog: Option<PathBuf>,

    /// Station that must emit supported current-value RDB blocks. Repeatable.
    #[arg(long = "require-station", value_name = "STATION")]
    pub required_stations: Vec<u8>,

    /// Decimal or 0x-prefixed regular wire Project ID.
    #[arg(long, value_name = "ID")]
    pub expected_project_id: Option<String>,

    /// Reject the UWin/Tech marker that bypasses regular Project-ID matching.
    #[arg(long)]
    pub reject_special_project_marker: bool,

    /// Minimum independent observations required for every expected Current block.
    #[arg(long, default_value_t = 2, value_name = "COUNT")]
    pub minimum_current_block_observations: u64,

    /// Make 100% QS coverage a hard gate. Otherwise QS remains reported only.
    #[arg(long)]
    pub require_quality: bool,

    /// Make 100% AS coverage a hard gate. Otherwise AS remains reported only.
    #[arg(long)]
    pub require_alarm: bool,

    /// Exact-datagram A/B candidate deduplication window.
    #[arg(long, default_value_t = 250, value_name = "MILLISECONDS")]
    pub ab_dedup_window_milliseconds: u64,

    /// Save every received live UDP datagram, including invalid ones, as .snetcap.
    #[arg(long, value_name = "PATH")]
    pub capture: Option<PathBuf>,

    /// Also write the complete machine-readable report as pretty JSON.
    #[arg(long, value_name = "PATH")]
    pub report: Option<PathBuf>,
}

pub async fn run_snet_power_on_check(args: &SnetPowerOnCheckArgs) -> Result<CommissioningReport> {
    if args.duration_seconds == 0 {
        bail!("duration-seconds must be greater than zero");
    }
    if args.minimum_current_block_observations == 0 {
        bail!("minimum-current-block-observations must be greater than zero");
    }
    if args.input.is_some() && args.capture.is_some() {
        bail!("--capture is only valid for live capture and cannot be combined with --input");
    }

    let catalogs = args
        .project_directories
        .iter()
        .map(|directory| {
            parse_project_directory(directory, args.unit_catalog.as_deref()).with_context(|| {
                format!(
                    "failed to parse UWin engineering project {}",
                    directory.display()
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let parse_options = ParseOptions {
        expected_project_id: args
            .expected_project_id
            .as_deref()
            .map(parse_project_id)
            .transpose()?,
        allow_special_project_marker: !args.reject_special_project_marker,
        ..ParseOptions::default()
    };
    let criteria = CommissioningCriteria::new(
        catalogs,
        args.required_stations.iter().copied(),
        args.minimum_current_block_observations,
        args.require_quality,
        args.require_alarm,
        args.ab_dedup_window_milliseconds,
        parse_options,
    )?;

    let (records, observation_window_millis) = if let Some(input) = &args.input {
        let records = read_capture(input)
            .with_context(|| format!("failed to read SNet capture {}", input.display()))?;
        let span = capture_span_millis(&records);
        (records, span)
    } else {
        let interface = args
            .interface_address
            .ok_or_else(|| anyhow::anyhow!("--interface-address is required for live capture"))?;
        if !args.bind_address.is_ipv4() {
            bail!("bind-address must be IPv4 for SNet multicast verification");
        }
        if args.multicast_groups.is_empty() {
            bail!("at least one multicast-group is required for live capture");
        }
        let records = capture_live(
            args.bind_address,
            interface,
            &args.multicast_groups,
            Duration::from_secs(args.duration_seconds),
        )
        .await?;
        if let Some(path) = &args.capture {
            write_capture(path, &records)
                .with_context(|| format!("failed to write SNet capture {}", path.display()))?;
        }
        (records, args.duration_seconds.saturating_mul(1_000))
    };

    let report = analyze_commissioning_capture(&records, &criteria, observation_window_millis);
    if let Some(path) = &args.report {
        let bytes = serde_json::to_vec_pretty(&report)?;
        fs::write(path, bytes)
            .with_context(|| format!("failed to write commissioning report {}", path.display()))?;
    }
    Ok(report)
}

async fn capture_live(
    bind_address: SocketAddr,
    interface_address: Ipv4Addr,
    multicast_groups: &[Ipv4Addr],
    duration: Duration,
) -> Result<Vec<CaptureRecord>> {
    let socket = UdpSocket::bind(bind_address)
        .await
        .with_context(|| format!("failed to bind SNet verification socket at {bind_address}"))?;
    for group in multicast_groups {
        socket
            .join_multicast_v4(*group, interface_address)
            .with_context(|| {
                format!(
                    "failed to join SNet multicast group {group} on interface {interface_address}"
                )
            })?;
    }

    let deadline = Instant::now() + duration;
    let mut buffer = vec![0u8; MAX_UDP_DATAGRAM_LEN];
    let mut records = Vec::new();
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let received = tokio::time::timeout(remaining, socket.recv_from(&mut buffer)).await;
        let (length, peer) = match received {
            Ok(result) => result.context("failed to receive an SNet UDP datagram")?,
            Err(_) => break,
        };
        let SocketAddr::V4(sender) = peer else {
            continue;
        };
        records.push(CaptureRecord {
            observed_millis: chrono::Utc::now().timestamp_millis(),
            sender,
            datagram: buffer[..length].to_vec(),
        });
    }
    Ok(records)
}

fn capture_span_millis(records: &[CaptureRecord]) -> u64 {
    let first = records.iter().map(|record| record.observed_millis).min();
    let last = records.iter().map(|record| record.observed_millis).max();
    first
        .zip(last)
        .map(|(first, last)| u64::try_from(last.saturating_sub(first)).unwrap_or_default())
        .unwrap_or_default()
}

fn parse_project_id(value: &str) -> Result<u64> {
    let value = value.trim();
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).with_context(|| format!("invalid SNet Project ID: {value}"))
    } else {
        value
            .parse()
            .with_context(|| format!("invalid SNet Project ID: {value}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        args: SnetPowerOnCheckArgs,
    }

    #[test]
    fn parses_live_and_offline_power_on_arguments() {
        let live = TestCli::try_parse_from([
            "check",
            "--interface-address",
            "192.0.2.20",
            "--multicast-group",
            "225.10.10.0",
            "--project",
            "CS01",
            "--require-station",
            "1",
            "--capture",
            "snet-a.snetcap",
        ])
        .unwrap();
        assert_eq!(
            live.args.interface_address,
            Some("192.0.2.20".parse().unwrap())
        );
        assert_eq!(
            live.args.multicast_groups,
            vec!["225.10.10.0".parse::<Ipv4Addr>().unwrap()]
        );
        assert_eq!(live.args.required_stations, vec![1]);

        let offline = TestCli::try_parse_from([
            "check",
            "--input",
            "snet-a.snetcap",
            "--expected-project-id",
            "0x1234",
        ])
        .unwrap();
        assert_eq!(offline.args.input, Some(PathBuf::from("snet-a.snetcap")));
    }

    #[test]
    fn parses_decimal_and_hex_project_ids() {
        assert_eq!(parse_project_id("42").unwrap(), 42);
        assert_eq!(parse_project_id("0x2A").unwrap(), 42);
        assert!(parse_project_id("0xGG").is_err());
    }

    #[test]
    fn default_groups_include_legacy_data_multicast() {
        let parsed = TestCli::try_parse_from(["check", "--input", "capture.snetcap"]).unwrap();
        assert_eq!(
            parsed.args.multicast_groups,
            ["225.10.10.0", "225.10.10.1", "225.10.11.0", "225.10.11.1",]
                .map(|group| group.parse::<Ipv4Addr>().unwrap())
        );
    }
}
