//! `snet doctor`: one-shot diagnosis of the receive path.
//!
//! `snet web` can only show "no new data". This command answers the three
//! questions that actually decide whether data can arrive:
//!
//! 1. is the configured `interface_address` really on a local NIC (or is it the
//!    10049 / `WSAEADDRNOTAVAIL` case — a stale address or an unplugged cable)?
//! 2. is the multicast port free and do the groups join?
//! 3. do SNet frames actually show up on the wire?
//!
//! Everything here is receive-only: the probe binds the port, joins the groups
//! and listens. It never sends a datagram to a DCS.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use snet_protocol::SnetFrame;
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    net::{Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket},
    time::Duration,
};
use tokio::net::UdpSocket;

use crate::{args::DoctorArgs, output::print_json};

/// The four groups every cabinet broadcasts to; used when nothing is configured.
pub const DEFAULT_GROUPS: [&str; 4] = ["225.10.10.0", "225.10.10.1", "225.10.11.0", "225.10.11.1"];

const MAX_UDP_DATAGRAM_LEN: usize = 70_000;

/// One receive path to check: the same fields a `[[snet_connectors]]` block has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub bind: SocketAddr,
    pub interface: Ipv4Addr,
    pub groups: Vec<Ipv4Addr>,
    pub allowed_senders: Vec<Ipv4Addr>,
}

impl Target {
    fn groups_text(&self) -> String {
        self.groups
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn default_groups() -> Vec<Ipv4Addr> {
    DEFAULT_GROUPS
        .iter()
        .map(|group| group.parse().expect("literal multicast group"))
        .collect()
}

fn parse_bind(value: &str) -> Result<SocketAddr> {
    value
        .parse()
        .with_context(|| format!("invalid --bind socket address: {value}"))
}

/// Turn the command line into the list of paths to probe.
///
/// `--connector` contributes one target per receiver spec; without it,
/// `--interface-address` builds a single target with the default groups.
/// `--interface-address`, `--group` and `--allowed-sender` override the
/// corresponding fields on every target.
pub fn build_targets(args: &DoctorArgs) -> Result<Vec<Target>> {
    let mut targets = if !args.connector_specs.is_empty() {
        let connectors = snet_collect::parse_connector_specs(&args.connector_specs)?;
        connectors
            .iter()
            .filter(|connector| connector.enabled)
            .map(target_from_connector)
            .collect::<Result<Vec<Target>>>()?
    } else {
        let Some(interface) = args.interface_address else {
            bail!(
                "给 --interface-address <本机 DCS 网卡地址> 直接探测，\
                 或用 --connector \"interface=<IP>;groups=...;bind=...\" 指定接收路径"
            );
        };
        vec![Target {
            id: "cli".into(),
            name: "命令行".into(),
            bind: parse_bind(&args.bind)?,
            interface,
            groups: Vec::new(),
            allowed_senders: Vec::new(),
        }]
    };
    if !args.connector_specs.is_empty() && targets.is_empty() {
        bail!("没有启用的 --connector；没有接收路径就采不到数据");
    }

    let allowed_senders = args.allowed_senders.clone();
    for target in &mut targets {
        if let Some(interface) = args.interface_address {
            target.interface = interface;
        }
        if !args.groups.is_empty() {
            target.groups = args.groups.clone();
        }
        if target.groups.is_empty() {
            target.groups = default_groups();
        }
        if args.connector_specs.is_empty() {
            target.bind = parse_bind(&args.bind)?;
        }
        if !allowed_senders.is_empty() {
            target.allowed_senders = allowed_senders.clone();
        }
    }
    Ok(targets)
}

fn target_from_connector(connector: &snet_collect::SnetConnectorConfig) -> Result<Target> {
    Ok(Target {
        id: connector.id.clone(),
        name: connector.name.clone(),
        bind: connector.bind_address().with_context(|| {
            format!(
                "连接器 {} 的 bind_address 无效（{}）",
                connector.id, connector.bind_address
            )
        })?,
        interface: connector.interface_address()?,
        groups: connector.multicast_groups()?,
        allowed_senders: connector.allowed_senders()?,
    })
}

/// Why a receive path does not work, most specific first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Ok,
    /// The configured address is not on any local NIC (10049 / WSAEADDRNOTAVAIL).
    AddressMissing,
    /// The multicast port is already taken (usually another snet console).
    BindFailed,
    /// Every group failed to join.
    JoinFailed,
    /// Address and joins are fine, but nothing arrived on the wire.
    NoTraffic,
    /// Datagrams arrived, all of them from sources `allowed_senders` rejects.
    FilteredOut,
    /// Datagrams arrived but none was a valid SNet frame.
    Undecodable,
}

impl Verdict {
    pub fn is_ok(self) -> bool {
        matches!(self, Verdict::Ok)
    }

    pub fn label(self) -> &'static str {
        match self {
            Verdict::Ok => "正常",
            Verdict::AddressMissing => "地址无效",
            Verdict::BindFailed => "端口被占用",
            Verdict::JoinFailed => "组播加入失败",
            Verdict::NoTraffic => "链路无流量",
            Verdict::FilteredOut => "报文被过滤",
            Verdict::Undecodable => "报文无法解析",
        }
    }

    /// What the operator should do next, in the order worth trying.
    pub fn hints(self) -> &'static [&'static str] {
        match self {
            Verdict::Ok => &[
                "接收链路正常：启动 snet web --project <工程目录> --interface-address <IP> 即可通过 API 查询数据。",
                "只读探针本身不写库，数据仍由 snet web 落库。",
            ],
            Verdict::AddressMissing => &[
                "运行 ipconfig（Linux 用 ip addr）核对本机网卡地址。",
                "把 --interface-address（或 --connector 里的 interface=）改成这块 DCS 网卡上真实存在的地址。",
                "网线没插时 Windows 也会报 10049 —— 先插好线，确认链路灯亮。",
            ],
            Verdict::BindFailed => &[
                "先停掉另一个 snet web / snet scan / snet check：它们都绑 0.0.0.0:46286。",
                "netstat -ano | findstr 46286 可以看是谁占着端口。",
                "同一 UDP 端口不能同时开两个 snet web；多接收器用 --connector 给各自不同的 bind=。",
            ],
            Verdict::JoinFailed => &[
                "确认 interface-address 是本机 DCS 网卡地址，不是 0.0.0.0，也不是别的机器的地址。",
                "VPN / 虚拟网卡抢路由时，给这块网卡调低接口跃点数（InterfaceMetric）。",
            ],
            Verdict::NoTraffic => &[
                "换网线、换交换机口，确认口灯在闪。",
                "确认控制器上电并在运行：UWin 在跑时才有 500 ms 组播。",
                "用 dumpcap / Wireshark 抓这个网口，看链路层到底有没有帧。",
                "网卡接收计数在涨而这里仍是 0：收进来的是坏帧，先换线换口。",
            ],
            Verdict::FilteredOut => &[
                "来源过滤（--allowed-sender 或 --connector 的 senders=）不含这些来源 IP：核对后加进去或清空。",
                "多个机柜共用组播组时必须靠来源过滤分开，别直接清空。",
            ],
            Verdict::Undecodable => &[
                "端口上有 UDP 报文但都不是合法 SNet 帧。",
                "确认没有别的程序往 46286 发包；必要时用 dumpcap 看这些报文的内容。",
            ],
        }
    }
}

/// The facts a verdict is decided from. Kept separate so the decision can be
/// unit-tested without opening a socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub address_ok: bool,
    pub bind_ok: bool,
    pub joined_any: bool,
    pub datagrams: u64,
    pub accepted: u64,
    pub filtered: u64,
}

pub fn decide(evidence: &Evidence) -> Verdict {
    if !evidence.address_ok {
        Verdict::AddressMissing
    } else if !evidence.bind_ok {
        Verdict::BindFailed
    } else if !evidence.joined_any {
        Verdict::JoinFailed
    } else if evidence.datagrams == 0 {
        Verdict::NoTraffic
    } else if evidence.accepted > 0 {
        Verdict::Ok
    } else if evidence.filtered > 0 {
        Verdict::FilteredOut
    } else {
        Verdict::Undecodable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Skip,
}

impl CheckStatus {
    fn mark(self) -> &'static str {
        match self {
            CheckStatus::Pass => "✔",
            CheckStatus::Warn => "!",
            CheckStatus::Fail => "✘",
            CheckStatus::Skip => "·",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
}

impl Check {
    fn new(name: &str, status: CheckStatus, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status,
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NicCounters {
    pub rx_bytes: u64,
    pub rx_unicast: u64,
    pub rx_multicast: u64,
    pub rx_broadcast: u64,
    pub rx_errors: u64,
    pub rx_discarded: u64,
}

impl NicCounters {
    pub fn rx_packets(self) -> u64 {
        self.rx_unicast + self.rx_multicast + self.rx_broadcast
    }

    fn since(self, before: Self) -> Self {
        Self {
            rx_bytes: self.rx_bytes.saturating_sub(before.rx_bytes),
            rx_unicast: self.rx_unicast.saturating_sub(before.rx_unicast),
            rx_multicast: self.rx_multicast.saturating_sub(before.rx_multicast),
            rx_broadcast: self.rx_broadcast.saturating_sub(before.rx_broadcast),
            rx_errors: self.rx_errors.saturating_sub(before.rx_errors),
            rx_discarded: self.rx_discarded.saturating_sub(before.rx_discarded),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct NicSnapshot {
    pub if_index: i64,
    pub status: String,
    pub link_speed: String,
    pub counters: NicCounters,
}

#[derive(Clone, Debug, Serialize)]
pub struct NicReport {
    pub if_index: i64,
    pub status: String,
    pub link_speed: String,
    pub delta: NicCounters,
}

impl NicReport {
    fn new(before: &NicSnapshot, after: &NicSnapshot) -> Self {
        Self {
            if_index: after.if_index,
            status: after.status.clone(),
            link_speed: after.link_speed.clone(),
            delta: after.counters.since(before.counters),
        }
    }
}

/// Best-effort per-NIC counters. `None` means "this platform cannot report
/// them", which is never an error for the doctor.
#[cfg(windows)]
mod nic {
    use super::NicCounters;
    use super::NicSnapshot;
    use std::net::Ipv4Addr;
    use std::process::Command;

    /// One PowerShell round trip: resolve the address to an adapter, then read
    /// that adapter's link state and receive counters. The JSON keeps ASCII
    /// field values only (`Status` is a .NET enum name, `LinkSpeed` is
    /// "100 Mbps"), so a GBK console code page cannot corrupt it.
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$ip = Get-NetIPAddress -IPAddress ADDRESS -AddressFamily IPv4 -ErrorAction Stop |
    Select-Object -First 1
$adapter = Get-NetAdapter -InterfaceIndex $ip.InterfaceIndex -ErrorAction Stop
$stats = Get-NetAdapterStatistics -Name $adapter.Name -ErrorAction Stop
[pscustomobject]@{
  ifIndex = [int]$adapter.ifIndex
  status = [string]$adapter.Status
  linkSpeed = [string]$adapter.LinkSpeed
  rxBytes = [uint64]$stats.ReceivedBytes
  rxUnicast = [uint64]$stats.ReceivedUnicastPackets
  rxMulticast = [uint64]$stats.ReceivedMulticastPackets
  rxBroadcast = [uint64]$stats.ReceivedBroadcastPackets
  rxErrors = [uint64]$stats.ReceivedPacketErrors
  rxDiscarded = [uint64]$stats.ReceivedDiscardedPackets
} | ConvertTo-Json -Compress
"#;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RawNic {
        if_index: i64,
        status: String,
        link_speed: String,
        rx_bytes: u64,
        rx_unicast: u64,
        rx_multicast: u64,
        rx_broadcast: u64,
        rx_errors: u64,
        rx_discarded: u64,
    }

    pub fn read(address: Ipv4Addr) -> Option<NicSnapshot> {
        let mut command = Command::new("powershell");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &SCRIPT.replace("ADDRESS", &address.to_string()),
        ]);
        // PowerShell may print a BOM or use the console code page; the payload is
        // ASCII, so a lossy decode plus trimming is enough.
        let output = command.output().ok()?;
        if !output.status.success() {
            return None;
        }
        parse(&String::from_utf8_lossy(&output.stdout))
    }

    fn parse(text: &str) -> Option<NicSnapshot> {
        let trimmed = text.trim_start_matches('\u{feff}').trim();
        let raw: RawNic = serde_json::from_str(trimmed).ok()?;
        Some(NicSnapshot {
            if_index: raw.if_index,
            status: raw.status,
            link_speed: raw.link_speed,
            counters: NicCounters {
                rx_bytes: raw.rx_bytes,
                rx_unicast: raw.rx_unicast,
                rx_multicast: raw.rx_multicast,
                rx_broadcast: raw.rx_broadcast,
                rx_errors: raw.rx_errors,
                rx_discarded: raw.rx_discarded,
            },
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_the_powershell_json_payload() {
            let snapshot = parse(
                "\u{feff} {\"ifIndex\":5,\"status\":\"Up\",\"linkSpeed\":\"100 Mbps\",\
                 \"rxBytes\":1407,\"rxUnicast\":5,\"rxMulticast\":6,\"rxBroadcast\":3,\
                 \"rxErrors\":0,\"rxDiscarded\":2}\n",
            )
            .expect("payload parses");
            assert_eq!(snapshot.if_index, 5);
            assert_eq!(snapshot.status, "Up");
            assert_eq!(snapshot.link_speed, "100 Mbps");
            assert_eq!(snapshot.counters.rx_packets(), 14);
            assert_eq!(snapshot.counters.rx_discarded, 2);
        }

        #[test]
        fn garbage_payload_is_ignored_instead_of_failing() {
            assert!(parse("").is_none());
            assert!(parse("Get-NetAdapter : Access is denied").is_none());
        }
    }
}

#[cfg(not(windows))]
mod nic {
    use super::NicSnapshot;
    use std::net::Ipv4Addr;

    /// NIC counters are a Windows convenience today. Linux/macOS get the same
    /// verdict from the socket probe alone; the report says so explicitly.
    pub fn read(_address: Ipv4Addr) -> Option<NicSnapshot> {
        None
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SenderReport {
    pub sender: String,
    pub datagrams: u64,
    pub valid: u64,
    pub invalid: u64,
    pub accepted: u64,
    pub project_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TargetReport {
    pub id: String,
    pub name: String,
    pub interface_address: String,
    pub bind: String,
    pub groups: Vec<String>,
    pub allowed_senders: Vec<String>,
    pub seconds: u64,
    pub verdict: Verdict,
    pub verdict_label: &'static str,
    pub checks: Vec<Check>,
    pub datagrams: u64,
    pub valid_frames: u64,
    pub invalid_frames: u64,
    pub accepted_frames: u64,
    pub filtered_frames: u64,
    pub senders: Vec<SenderReport>,
    pub nic: Option<NicReport>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DoctorReport {
    pub source: String,
    pub verdict: Verdict,
    pub verdict_label: &'static str,
    pub seconds: u64,
    pub targets: Vec<TargetReport>,
}

#[derive(Default)]
struct SenderTally {
    datagrams: u64,
    valid: u64,
    invalid: u64,
    accepted: u64,
    project_id: Option<u64>,
}

#[derive(Default)]
struct Probe {
    bind_error: Option<String>,
    recv_error: Option<String>,
    joined: usize,
    join_failures: Vec<(Ipv4Addr, String)>,
    datagrams: u64,
    valid: u64,
    invalid: u64,
    accepted: u64,
    filtered: u64,
    senders: BTreeMap<Ipv4Addr, SenderTally>,
}

/// Bind the multicast port, join the groups and count what arrives.
async fn probe(target: &Target, seconds: u64) -> Probe {
    let mut probe = Probe::default();
    let socket = match UdpSocket::bind(target.bind).await {
        Ok(socket) => socket,
        Err(error) => {
            probe.bind_error = Some(error.to_string());
            return probe;
        }
    };
    for group in &target.groups {
        match socket.join_multicast_v4(*group, target.interface) {
            Ok(()) => probe.joined += 1,
            Err(error) => probe.join_failures.push((*group, error.to_string())),
        }
    }
    if probe.joined == 0 {
        return probe;
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds.max(1));
    let mut buffer = vec![0u8; MAX_UDP_DATAGRAM_LEN];
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Ok(received) = tokio::time::timeout(remaining, socket.recv_from(&mut buffer)).await
        else {
            break;
        };
        let (length, peer) = match received {
            Ok(received) => received,
            Err(error) => {
                probe.recv_error = Some(error.to_string());
                break;
            }
        };
        let SocketAddr::V4(sender) = peer else {
            continue;
        };
        let sender = *sender.ip();
        let allowed = target.allowed_senders.is_empty() || target.allowed_senders.contains(&sender);
        probe.datagrams += 1;
        let tally = probe.senders.entry(sender).or_default();
        tally.datagrams += 1;
        match SnetFrame::parse(&buffer[..length]) {
            Ok(frame) => {
                probe.valid += 1;
                tally.valid += 1;
                if tally.project_id.is_none() {
                    tally.project_id = frame.project_id();
                }
                if allowed {
                    probe.accepted += 1;
                    tally.accepted += 1;
                } else {
                    probe.filtered += 1;
                }
            }
            Err(_) => {
                probe.invalid += 1;
                tally.invalid += 1;
            }
        }
    }
    probe
}

fn check_address(target: &Target) -> Check {
    if target.interface.is_unspecified() {
        return Check::new(
            "本机地址",
            CheckStatus::Warn,
            "interface_address = 0.0.0.0：未指定 DCS 网卡，多网卡时可能加入错误的接口",
        );
    }
    match StdUdpSocket::bind((target.interface, 0)) {
        Ok(_) => Check::new(
            "本机地址",
            CheckStatus::Pass,
            format!("{} 真实存在于本机网卡（绑定探测通过）", target.interface),
        ),
        Err(error) => {
            // 10049 / EADDRNOTAVAIL: either the address is not ours, or the NIC
            // holding it has no link — both look the same to the socket layer.
            let link = if error.kind() == std::io::ErrorKind::AddrNotAvailable {
                "（网线没插/网卡断开时 Windows 也这样报：先插线，再看地址）"
            } else {
                ""
            };
            Check::new(
                "本机地址",
                CheckStatus::Fail,
                format!("{} 不在本机任何网卡上{link}：{error}", target.interface),
            )
        }
    }
}

fn check_join(target: &Target, probe: &Probe) -> Check {
    let total = target.groups.len();
    if probe.bind_error.is_some() {
        return Check::new("组播加入", CheckStatus::Skip, "端口未绑定，未尝试加入");
    }
    if probe.join_failures.is_empty() {
        return Check::new(
            "组播加入",
            CheckStatus::Pass,
            format!("{total}/{total} 加入成功（{}）", target.groups_text()),
        );
    }
    let failures = probe
        .join_failures
        .iter()
        .map(|(group, error)| format!("{group}: {error}"))
        .collect::<Vec<_>>()
        .join("; ");
    let status = if probe.joined == 0 {
        CheckStatus::Fail
    } else {
        CheckStatus::Warn
    };
    Check::new(
        "组播加入",
        status,
        format!("{}/{total} 成功 —— {failures}", probe.joined),
    )
}

fn check_traffic(probe: &Probe, seconds: u64) -> Check {
    if probe.bind_error.is_some() {
        return Check::new("实时报文", CheckStatus::Skip, "端口未绑定，未监听");
    }
    if probe.joined == 0 {
        return Check::new("实时报文", CheckStatus::Skip, "组播未加入，未监听");
    }
    let detail = format!(
        "{seconds} 秒内 {} 个报文（合法 {} / 无法解析 {}；接收 {} / 过滤 {}）",
        probe.datagrams, probe.valid, probe.invalid, probe.accepted, probe.filtered
    );
    let status = if probe.datagrams == 0 {
        CheckStatus::Fail
    } else if probe.accepted == 0 {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    Check::new("实时报文", status, detail)
}

/// The NIC line, plus the one inference the counters allow: frames reaching the
/// adapter while the socket sees none means the wire is carrying junk, not SNet.
fn check_nic(
    address: Ipv4Addr,
    before: Option<&NicSnapshot>,
    after: Option<&NicSnapshot>,
    datagrams: u64,
    listening: bool,
) -> (Check, Option<NicReport>) {
    let (Some(before), Some(after)) = (before, after) else {
        return (
            Check::new(
                "网卡计数",
                CheckStatus::Skip,
                format!("此平台未提供网卡计数（Linux 可用 ip -s link 查看 {address} 所在网口）"),
            ),
            None,
        );
    };
    let report = NicReport::new(before, after);
    let delta = report.delta;
    let detail = format!(
        "ifIndex {} · {} · {} · 探测期间 RX +{} 帧 / {} B（单播 {} 组播 {} 广播 {}，错误 {}，丢弃 {}）",
        report.if_index,
        report.status,
        report.link_speed,
        delta.rx_packets(),
        delta.rx_bytes,
        delta.rx_unicast,
        delta.rx_multicast,
        delta.rx_broadcast,
        delta.rx_errors,
        delta.rx_discarded
    );
    // The inference only holds while the socket was actually listening: frames
    // reaching the adapter with nothing in the socket means junk on the wire.
    let status = if !listening {
        (
            CheckStatus::Skip,
            format!("{detail}；探针没在监听，仅作参考"),
        )
    } else if (delta.rx_packets() > 0 && datagrams == 0)
        || delta.rx_errors > 0
        || delta.rx_discarded > 0
    {
        (CheckStatus::Warn, detail)
    } else {
        (CheckStatus::Pass, detail)
    };
    (Check::new("网卡计数", status.0, status.1), Some(report))
}

fn sender_reports(probe: &Probe) -> Vec<SenderReport> {
    probe
        .senders
        .iter()
        .map(|(sender, tally)| SenderReport {
            sender: sender.to_string(),
            datagrams: tally.datagrams,
            valid: tally.valid,
            invalid: tally.invalid,
            accepted: tally.accepted,
            project_id: tally.project_id.map(|value| format!("0x{value:016X}")),
        })
        .collect()
}

async fn diagnose(target: &Target, seconds: u64, nic_stats: bool) -> TargetReport {
    let address_check = check_address(target);
    let address_ok = address_check.status != CheckStatus::Fail;
    let snapshot_before = if nic_stats && address_ok {
        nic::read(target.interface)
    } else {
        None
    };
    let probe = probe(target, seconds).await;
    let snapshot_after = if nic_stats && address_ok {
        nic::read(target.interface)
    } else {
        None
    };

    let bind_check = match &probe.bind_error {
        None => Check::new(
            "端口绑定",
            CheckStatus::Pass,
            format!("{} 绑定成功", target.bind),
        ),
        Some(error) => Check::new(
            "端口绑定",
            CheckStatus::Fail,
            format!("{} 绑定失败：{error}", target.bind),
        ),
    };
    let join_check = check_join(target, &probe);
    let traffic_check = check_traffic(&probe, seconds);
    let (nic_check, nic_report) = if nic_stats {
        check_nic(
            target.interface,
            snapshot_before.as_ref(),
            snapshot_after.as_ref(),
            probe.datagrams,
            probe.bind_error.is_none() && probe.joined > 0,
        )
    } else {
        (
            Check::new("网卡计数", CheckStatus::Skip, "--no-nic-stats"),
            None,
        )
    };

    let verdict = decide(&Evidence {
        address_ok,
        bind_ok: probe.bind_error.is_none(),
        joined_any: probe.joined > 0,
        datagrams: probe.datagrams,
        accepted: probe.accepted,
        filtered: probe.filtered,
    });

    let mut checks = vec![
        address_check,
        bind_check,
        join_check,
        traffic_check,
        nic_check,
    ];
    if let Some(error) = &probe.recv_error {
        checks.push(Check::new(
            "接收错误",
            CheckStatus::Warn,
            format!("监听期间发生接收错误：{error}"),
        ));
    }

    TargetReport {
        id: target.id.clone(),
        name: target.name.clone(),
        interface_address: target.interface.to_string(),
        bind: target.bind.to_string(),
        groups: target
            .groups
            .iter()
            .map(std::string::ToString::to_string)
            .collect(),
        allowed_senders: target
            .allowed_senders
            .iter()
            .map(std::string::ToString::to_string)
            .collect(),
        seconds,
        verdict,
        verdict_label: verdict.label(),
        checks,
        datagrams: probe.datagrams,
        valid_frames: probe.valid,
        invalid_frames: probe.invalid,
        accepted_frames: probe.accepted,
        filtered_frames: probe.filtered,
        senders: sender_reports(&probe),
        nic: nic_report,
    }
}

pub fn overall(reports: &[TargetReport]) -> Verdict {
    reports
        .iter()
        .map(|report| report.verdict)
        .find(|verdict| !verdict.is_ok())
        .unwrap_or(Verdict::Ok)
}

fn render_target(out: &mut String, report: &TargetReport) {
    let _ = writeln!(out, "== {} · {} ==", report.id, report.name);
    let _ = writeln!(
        out,
        "   interface_address = {}    bind = {}",
        report.interface_address, report.bind
    );
    let _ = writeln!(out, "   groups = {}", report.groups.join(" "));
    if !report.allowed_senders.is_empty() {
        let _ = writeln!(
            out,
            "   allowed_senders = {}",
            report.allowed_senders.join(" ")
        );
    }
    for check in &report.checks {
        let _ = writeln!(
            out,
            "   {} {}：{}",
            check.status.mark(),
            check.name,
            check.detail
        );
    }
    if report.senders.is_empty() {
        let _ = writeln!(out, "   发送方：—");
    } else {
        let _ = writeln!(
            out,
            "   发送方：{}",
            report
                .senders
                .iter()
                .map(|sender| {
                    let project = sender
                        .project_id
                        .as_deref()
                        .map(|id| format!(" pid={id}"))
                        .unwrap_or_default();
                    format!(
                        "{}（{} 个，合法 {}，接收 {}{project}）",
                        sender.sender, sender.datagrams, sender.valid, sender.accepted
                    )
                })
                .collect::<Vec<_>>()
                .join("；")
        );
    }
    let _ = writeln!(out, "   结论：{}", report.verdict_label);
    let _ = writeln!(out, "   下一步：");
    for hint in report.verdict.hints() {
        let _ = writeln!(out, "     - {hint}");
    }
}

pub fn render_text(report: &DoctorReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "snet doctor · {} · 每个接收路径监听 {} 秒（只接收，不发送）\n",
        report.source, report.seconds
    );
    for target in &report.targets {
        render_target(&mut out, target);
        out.push('\n');
    }
    let _ = writeln!(out, "总结论：{}", report.verdict_label);
    out
}

/// Entry point behind `snet doctor`.
pub async fn run(args: DoctorArgs) -> Result<()> {
    let source = "命令行".to_string();
    let targets = build_targets(&args)?;
    let seconds = args.seconds.max(1);
    let mut reports = Vec::new();
    for target in &targets {
        eprintln!(
            "snet doctor: 检查 {}（{} / {}），监听 {seconds} 秒 …",
            target.id, target.interface, target.bind
        );
        reports.push(diagnose(target, seconds, !args.no_nic_stats).await);
    }
    let verdict = overall(&reports);
    let report = DoctorReport {
        source,
        verdict,
        verdict_label: verdict.label(),
        seconds,
        targets: reports,
    };
    if args.json {
        print_json(&report)?;
    } else {
        print!("{}", render_text(&report));
    }
    if !report.verdict.is_ok() {
        bail!("接收链路不可用：{}", report.verdict_label);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    const CONNECTOR: &str = "id=snet-front;name=CS1 UWin SNet;bind=0.0.0.0:46286;\
         groups=225.10.10.0,225.10.10.1;interface=192.0.2.239;senders=198.51.100.4";

    fn args(argv: &[&str]) -> DoctorArgs {
        let cli =
            crate::args::Cli::try_parse_from(std::iter::once("snet").chain(argv.iter().copied()))
                .expect("doctor arguments parse");
        match cli.command {
            crate::args::SnetCommand::Doctor(args) => args,
            _ => panic!("expected doctor"),
        }
    }

    #[test]
    fn connector_specs_become_one_target_per_connector() {
        let args = args(&["doctor", "--connector", CONNECTOR]);
        let targets = build_targets(&args).expect("targets");
        assert_eq!(targets.len(), 1);
        let target = &targets[0];
        assert_eq!(target.id, "snet-front");
        assert_eq!(target.interface, Ipv4Addr::new(192, 0, 2, 239));
        assert_eq!(
            target.groups,
            vec![Ipv4Addr::new(225, 10, 10, 0), Ipv4Addr::new(225, 10, 10, 1)]
        );
        assert_eq!(target.allowed_senders, vec![Ipv4Addr::new(198, 51, 100, 4)]);
        assert_eq!(target.bind.port(), 46286);
    }

    #[test]
    fn two_connectors_are_both_probed_and_flags_override_fields() {
        let both = args(&[
            "doctor",
            "--connector",
            CONNECTOR,
            "--connector",
            "id=backup;interface=192.0.2.240;groups=225.10.11.0;bind=0.0.0.0:46287",
        ]);
        let targets = build_targets(&both).expect("targets");
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[1].id, "backup");
        assert_eq!(targets[1].bind.port(), 46287);

        let overridden = build_targets(&args(&[
            "doctor",
            "--connector",
            CONNECTOR,
            "--interface-address",
            "10.0.0.9",
            "--allowed-sender",
            "203.0.113.9",
        ]))
        .expect("targets");
        assert_eq!(overridden[0].interface, Ipv4Addr::new(10, 0, 0, 9));
        assert_eq!(
            overridden[0].allowed_senders,
            vec![Ipv4Addr::new(203, 0, 113, 9)]
        );
    }

    #[test]
    fn command_line_only_probe_uses_the_four_default_groups() {
        let args = args(&["doctor", "--interface-address", "127.0.0.1"]);
        let targets = build_targets(&args).expect("targets");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].groups.len(), DEFAULT_GROUPS.len());
        assert_eq!(targets[0].bind.to_string(), "0.0.0.0:46286");
    }

    #[test]
    fn without_interface_or_connector_the_hint_explains_both_forms() {
        let args = args(&["doctor"]);
        let error = build_targets(&args).expect_err("must fail");
        let text = error.to_string();
        assert!(text.contains("--connector"));
        assert!(text.contains("--interface-address"));
    }

    #[test]
    fn invalid_connector_specs_are_rejected() {
        let args = args(&[
            "doctor",
            "--connector",
            "interface=192.0.2.239;groups=10.0.0.1",
        ]);
        let error = build_targets(&args).expect_err("must fail");
        assert!(error.to_string().contains("multicast"));
    }

    #[test]
    fn verdicts_follow_the_evidence_in_order() {
        let base = Evidence {
            address_ok: true,
            bind_ok: true,
            joined_any: true,
            datagrams: 0,
            accepted: 0,
            filtered: 0,
        };
        assert_eq!(
            decide(&Evidence {
                address_ok: false,
                ..base
            }),
            Verdict::AddressMissing
        );
        assert_eq!(
            decide(&Evidence {
                bind_ok: false,
                ..base
            }),
            Verdict::BindFailed
        );
        assert_eq!(
            decide(&Evidence {
                joined_any: false,
                ..base
            }),
            Verdict::JoinFailed
        );
        assert_eq!(decide(&base), Verdict::NoTraffic);
        assert_eq!(
            decide(&Evidence {
                datagrams: 3,
                accepted: 3,
                ..base
            }),
            Verdict::Ok
        );
        assert_eq!(
            decide(&Evidence {
                datagrams: 3,
                filtered: 3,
                ..base
            }),
            Verdict::FilteredOut
        );
        assert_eq!(
            decide(&Evidence {
                datagrams: 3,
                ..base
            }),
            Verdict::Undecodable
        );
    }

    #[test]
    fn loopback_exists_while_a_test_net_address_does_not() {
        let loopback = Target {
            id: "t".into(),
            name: "t".into(),
            bind: "0.0.0.0:0".parse().unwrap(),
            interface: Ipv4Addr::LOCALHOST,
            groups: Vec::new(),
            allowed_senders: Vec::new(),
        };
        assert_eq!(check_address(&loopback).status, CheckStatus::Pass);

        let missing = Target {
            interface: Ipv4Addr::new(192, 0, 2, 77),
            ..loopback.clone()
        };
        let check = check_address(&missing);
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.detail.contains("192.0.2.77"));
    }

    #[test]
    fn unspecified_interface_is_a_warning_not_a_failure() {
        let target = Target {
            id: "t".into(),
            name: "t".into(),
            bind: "0.0.0.0:0".parse().unwrap(),
            interface: Ipv4Addr::UNSPECIFIED,
            groups: Vec::new(),
            allowed_senders: Vec::new(),
        };
        assert_eq!(check_address(&target).status, CheckStatus::Warn);
    }

    #[test]
    fn nic_deltas_never_go_negative() {
        let before = NicCounters {
            rx_bytes: 10,
            rx_unicast: 1,
            ..NicCounters::default()
        };
        let after = NicCounters {
            rx_bytes: 30,
            rx_unicast: 4,
            rx_multicast: 2,
            ..NicCounters::default()
        };
        let delta = after.since(before);
        assert_eq!(delta.rx_bytes, 20);
        assert_eq!(delta.rx_packets(), 5);
        // A counter reset (adapter re-plugged) yields zero, not a wrapped value.
        assert_eq!(before.since(after).rx_bytes, 0);
    }

    #[test]
    fn text_report_lists_checks_senders_and_hints() {
        let report = DoctorReport {
            source: "命令行".into(),
            verdict: Verdict::NoTraffic,
            verdict_label: Verdict::NoTraffic.label(),
            seconds: 5,
            targets: vec![TargetReport {
                id: "snet-front".into(),
                name: "CS1 UWin SNet".into(),
                interface_address: "192.0.2.239".into(),
                bind: "0.0.0.0:46286".into(),
                groups: vec!["225.10.10.0".into()],
                allowed_senders: vec!["198.51.100.4".into()],
                seconds: 5,
                verdict: Verdict::NoTraffic,
                verdict_label: Verdict::NoTraffic.label(),
                checks: vec![Check::new("本机地址", CheckStatus::Pass, "ok")],
                datagrams: 0,
                valid_frames: 0,
                invalid_frames: 0,
                accepted_frames: 0,
                filtered_frames: 0,
                senders: Vec::new(),
                nic: None,
            }],
        };
        let text = render_text(&report);
        assert!(text.contains("命令行"));
        assert!(text.contains("snet-front"));
        assert!(text.contains("链路无流量"));
        assert!(text.contains("换网线"));
        assert!(text.contains("发送方：—"));
    }
}
