//! Diagnostics data: what one poll returns, what the page shows, and the pure rules that turn the
//! server's rows into module tiles, channel rows and summaries. The
//! rules are tested directly.

use crate::api::legacy::{
    ChannelVerify, ControllerSnapshot, IoChannelActivity, IoChannelSnapshot, IoCommSnapshot,
    IoCommState, IoDiagnostic, IoHistoryPoint, IoKind, IoModuleSnapshot, ModuleLabels,
    VerifyVerdict,
};
use crate::ClientError;
use chrono::{DateTime, Local, TimeZone, Utc};
use std::collections::{BTreeMap, BTreeSet};

/// Channel history shown in the mini chart: the last ten minutes (the server keeps one hour).
pub const HISTORY_WINDOW_SECONDS: u32 = 600;
/// Rows requested per poll. The server clamps to 10 000; 64 modules of 32 channels fit.
pub const CHANNEL_LIMIT: u32 = 10_000;

/// One failed read, in words, and whether the server refused the credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
    /// The server answered 401: a read token is needed (or the one given is wrong).
    pub unauthorized: bool,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unauthorized: false,
        }
    }
}

/// The result of one read: the rows, or the failure.
pub type Part<T> = Result<T, Failure>;

/// Turn a client result into a [`Part`].
pub fn part<T>(result: Result<T, ClientError>) -> Part<T> {
    result.map_err(|error| Failure {
        unauthorized: error.is_unauthorized(),
        message: error.to_string(),
    })
}

/// What the page is looking at: one connector, one module, and optionally one channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub connector_id: String,
    pub station: u8,
    pub module: u8,
    pub channel: Option<u8>,
}

/// Which reads one poll makes. Fields that are not due are `false`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollPlan {
    pub connector_id: Option<String>,
    pub selection: Option<Selection>,
    pub modules: bool,
    pub labels: bool,
    pub activity: bool,
    pub verify: bool,
}

/// Everything one poll returned. Optional parts were not asked for in this poll.
#[derive(Debug, Clone)]
pub struct PollData {
    pub connector_id: Option<String>,
    pub selection: Option<Selection>,
    pub controllers: Part<Vec<ControllerSnapshot>>,
    pub comm: Part<Vec<IoCommSnapshot>>,
    pub channels: Part<Vec<IoChannelSnapshot>>,
    pub modules: Option<Part<Vec<IoModuleSnapshot>>>,
    pub labels: Option<Part<Vec<ModuleLabels>>>,
    pub activity: Option<Part<Vec<IoChannelActivity>>>,
    pub verify: Option<Part<Vec<ChannelVerify>>>,
    pub history: Option<Part<Vec<IoHistoryPoint>>>,
}

/// Colour meaning of a status. The page maps it to theme colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
    Muted,
}

/// One module of the rack: the scan's view of it, the drawing's view, and its communication.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleTile {
    pub station: u8,
    pub module: u8,
    pub node_address: Option<u8>,
    pub board_type: u8,
    /// The scanned board name, or `空槽` / `类型 0xNN` when the scan has none.
    pub board: String,
    /// The vendor's online rule, from the module list (`None` until that list is loaded).
    pub online: Option<bool>,
    pub fresh: bool,
    pub last_seen: Option<DateTime<Utc>>,
    /// Channel samples in the scan (0 for an empty slot or an unknown board layout).
    pub channels: usize,
    /// Channels wired in the drawing (`None` when the module has no drawing).
    pub wired: Option<usize>,
    /// Watched channels (the wired ones with a drawing, else all) whose diagnostic is not normal.
    pub bad: usize,
    pub comm: Option<IoCommState>,
    pub comm_fresh: bool,
    /// The drawing's board model and the scanned board name disagree.
    pub model_mismatch: bool,
    /// Signal type from the drawing.
    pub signal: Option<String>,
}

impl ModuleTile {
    pub fn key(&self) -> (u8, u8) {
        (self.station, self.module)
    }

    /// No board in the slot: type 0 and no channels.
    pub fn is_empty_slot(&self) -> bool {
        self.board_type == 0 && self.channels == 0
    }
}

/// One channel of the selected module, with its drawing label, verdict and recent activity.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelRow {
    pub channel: u8,
    pub kind: IoKind,
    pub tag: Option<String>,
    /// The comment (注释) from the drawing.
    pub comment: Option<String>,
    /// Signal type: the scan's name, else the drawing's signal of a wired channel.
    pub signal: Option<String>,
    pub raw: Option<u32>,
    /// Usable engineering value (only when the diagnostic is normal).
    pub value: Option<f64>,
    /// Conversion kept for diagnosis, shown in a muted colour when `value` is missing.
    pub decoded: Option<f64>,
    pub unit: Option<String>,
    pub diagnostic: IoDiagnostic,
    pub status_raw: u16,
    pub fresh: bool,
    pub verify: Option<VerifyVerdict>,
    /// Changes inside the activity window (`None` when the activity was not read).
    pub changes: Option<u32>,
    pub last_change_millis: Option<i64>,
}

/// Summary of a channel's history for the mini chart.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryStats {
    pub min: f64,
    pub max: f64,
    pub last: f64,
    pub points: usize,
}

/// Connectors seen in any of the lists, sorted.
pub fn connectors(
    channels: &[IoChannelSnapshot],
    modules: &[IoModuleSnapshot],
    controllers: &[ControllerSnapshot],
) -> Vec<String> {
    let mut set = BTreeSet::new();
    set.extend(channels.iter().map(|row| row.connector_id.clone()));
    set.extend(modules.iter().map(|row| row.connector_id.clone()));
    set.extend(controllers.iter().map(|row| row.connector_id.clone()));
    set.into_iter().collect()
}

/// Keep the current connector while it exists; otherwise the first one.
pub fn choose_connector(current: Option<&str>, connectors: &[String]) -> Option<String> {
    match current {
        Some(current) if connectors.iter().any(|name| name == current) => Some(current.to_owned()),
        _ => connectors.first().cloned(),
    }
}

/// Keep the current module while it is on the rack; otherwise the first module with channels
/// (so the page opens on something that has data), else the first module.
pub fn choose_module(current: Option<(u8, u8)>, tiles: &[ModuleTile]) -> Option<(u8, u8)> {
    if let Some(key) = current {
        if tiles.iter().any(|tile| tile.key() == key) {
            return Some(key);
        }
    }
    tiles
        .iter()
        .find(|tile| tile.channels > 0)
        .or_else(|| tiles.first())
        .map(ModuleTile::key)
}

/// Build the rack for one connector from the channel rows, the module list, the drawing labels
/// and the communication counters. Every module that appears in any of them gets a tile.
pub fn build_tiles(
    connector: &str,
    channels: &[IoChannelSnapshot],
    modules: &[IoModuleSnapshot],
    labels: &[ModuleLabels],
    comm: &[IoCommSnapshot],
) -> Vec<ModuleTile> {
    let mut rows_by_key: BTreeMap<(u8, u8), Vec<&IoChannelSnapshot>> = BTreeMap::new();
    for row in channels.iter().filter(|row| row.connector_id == connector) {
        rows_by_key
            .entry((row.station, row.module_index))
            .or_default()
            .push(row);
    }
    let module_by_key: BTreeMap<(u8, u8), &IoModuleSnapshot> = modules
        .iter()
        .filter(|row| row.connector_id == connector)
        .map(|row| ((row.station, row.module.module_index), row))
        .collect();

    let keys: BTreeSet<(u8, u8)> = rows_by_key
        .keys()
        .chain(module_by_key.keys())
        .copied()
        .collect();

    keys.into_iter()
        .map(|(station, module)| {
            let rows: &[&IoChannelSnapshot] = rows_by_key
                .get(&(station, module))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let listed = module_by_key.get(&(station, module)).copied();
            let board_type = listed
                .map(|row| row.module.board_type)
                .or_else(|| rows.first().map(|row| row.board_type))
                .unwrap_or(0);
            let board = listed
                .and_then(|row| non_empty(row.module.board_name.as_deref()))
                .unwrap_or_else(|| board_text(board_type));
            let label = labels
                .iter()
                .find(|label| label.station == station && label.module == module);
            let wired_channels: BTreeSet<u8> = match label {
                Some(label) => rows
                    .iter()
                    .map(|row| row.sample.channel)
                    .filter(|channel| is_wired(label, *channel))
                    .collect(),
                None => BTreeSet::new(),
            };
            let bad = rows
                .iter()
                .filter(|row| label.is_none() || wired_channels.contains(&row.sample.channel))
                .filter(|row| row.sample.diagnostic != IoDiagnostic::Normal)
                .count();
            let module_comm = comm
                .iter()
                .filter(|row| row.connector_id == connector && row.station == station)
                .find_map(|row| {
                    row.modules
                        .iter()
                        .find(|entry| entry.module_index == module)
                        .map(|entry| (entry.state, row.fresh))
                });
            let model_mismatch = label
                .and_then(|label| non_empty(label.model.as_deref()))
                .is_some_and(|model| !model_matches(&model, &board));
            let rows_fresh = !rows.is_empty() && rows.iter().all(|row| row.fresh);
            let last_seen = rows
                .iter()
                .filter_map(|row| parse_time(&row.observed_at))
                .chain(listed.and_then(|row| parse_time(&row.observed_at)))
                .max();
            ModuleTile {
                station,
                module,
                node_address: listed
                    .map(|row| row.module.node_address)
                    .or_else(|| rows.first().map(|row| row.node_address)),
                board_type,
                board,
                online: listed.map(|row| row.module.online),
                fresh: if rows.is_empty() {
                    listed.is_some_and(|row| row.fresh)
                } else {
                    rows_fresh
                },
                last_seen,
                channels: rows.len(),
                wired: label.map(|_| wired_channels.len()),
                bad,
                comm: module_comm.map(|(state, _)| state),
                comm_fresh: module_comm.is_some_and(|(_, fresh)| fresh),
                model_mismatch,
                signal: label.and_then(|label| non_empty(label.signal.as_deref())),
            }
        })
        .collect()
}

/// The rows of one module for the channel table, in channel order.
pub fn channel_rows(
    connector: &str,
    station: u8,
    module: u8,
    channels: &[IoChannelSnapshot],
    label: Option<&ModuleLabels>,
    verify: &[ChannelVerify],
    activity: &[IoChannelActivity],
) -> Vec<ChannelRow> {
    let mut rows: Vec<ChannelRow> = channels
        .iter()
        .filter(|row| {
            row.connector_id == connector && row.station == station && row.module_index == module
        })
        .map(|row| {
            let sample = &row.sample;
            let entry = label.and_then(|label| label.channels.get(usize::from(sample.channel)));
            let tag = entry.and_then(|entry| non_empty(entry.tag.as_deref()));
            let comment = entry.and_then(|entry| non_empty(entry.name.as_deref()));
            let wired = tag.is_some() || comment.is_some();
            let verdict = verify
                .iter()
                .find(|v| v.station == station && v.module == module && v.channel == sample.channel)
                .map(|v| v.verdict);
            let activity = activity.iter().find(|a| {
                a.connector_id == connector
                    && a.station == station
                    && a.module_index == module
                    && a.channel == sample.channel
            });
            ChannelRow {
                channel: sample.channel,
                kind: sample.kind,
                tag,
                comment,
                signal: non_empty(sample.signal_name.as_deref()).or_else(|| {
                    if wired {
                        label.and_then(|label| non_empty(label.signal.as_deref()))
                    } else {
                        None
                    }
                }),
                raw: sample.raw_value,
                value: sample.value,
                decoded: sample.decoded_value,
                unit: non_empty(sample.unit.as_deref()),
                diagnostic: sample.diagnostic,
                status_raw: sample.status_raw,
                fresh: row.fresh,
                verify: verdict,
                changes: activity.map(|a| a.changes),
                last_change_millis: activity.and_then(|a| a.last_change_millis),
            }
        })
        .collect();
    rows.sort_by_key(|row| row.channel);
    rows
}

/// Summary line for the receiver: fresh modules out of the rack, or when the data was last seen.
pub fn receiver_summary(tiles: &[ModuleTile]) -> (String, Tone) {
    if tiles.is_empty() {
        return ("尚未收到物理 I/O 扫描".to_owned(), Tone::Muted);
    }
    let fresh = tiles.iter().filter(|tile| tile.fresh).count();
    if fresh > 0 {
        return (
            format!("接收中 · {fresh}/{} 模件新鲜", tiles.len()),
            Tone::Ok,
        );
    }
    match tiles.iter().filter_map(|tile| tile.last_seen).max() {
        Some(last) => (format!("无新数据 · 最后 {}", clock(last)), Tone::Warn),
        None => ("无新数据".to_owned(), Tone::Warn),
    }
}

/// `(time, value)` pairs of a history, oldest first. A point without a number is `None` (the
/// chart breaks there).
pub fn history_series(points: &[IoHistoryPoint]) -> Vec<(i64, Option<f64>)> {
    points
        .iter()
        .map(|point| {
            let value = point
                .decoded_value
                .or(point.value)
                .or_else(|| point.raw_value.map(f64::from))
                .filter(|value| value.is_finite());
            (point.observed_millis, value)
        })
        .collect()
}

/// Min, max and last value of a history (`None` when no point has a number).
pub fn history_stats(points: &[IoHistoryPoint]) -> Option<HistoryStats> {
    let series = history_series(points);
    let values: Vec<f64> = series.iter().filter_map(|(_, value)| *value).collect();
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let last = *values.last()?;
    Some(HistoryStats {
        min,
        max,
        last,
        points: points.len(),
    })
}

/// Text and colour of a channel diagnostic.
pub fn diagnostic_text(diagnostic: IoDiagnostic) -> (&'static str, Tone) {
    match diagnostic {
        IoDiagnostic::Normal => ("正常", Tone::Ok),
        IoDiagnostic::ChannelAbnormal => ("通道异常", Tone::Bad),
        IoDiagnostic::Overflow => ("上溢出", Tone::Warn),
        IoDiagnostic::Underflow => ("下溢出", Tone::Warn),
        IoDiagnostic::Jump => ("跳变", Tone::Warn),
        IoDiagnostic::Unknown => ("未知", Tone::Muted),
    }
}

/// Text and colour of a module's communication state.
pub fn comm_text(state: IoCommState) -> (&'static str, Tone) {
    match state {
        IoCommState::Normal => ("全部应答", Tone::Ok),
        IoCommState::Partial => ("部分应答", Tone::Warn),
        IoCommState::NoResponse => ("无应答", Tone::Bad),
        IoCommState::Stalled => ("计数停止", Tone::Warn),
        IoCommState::Reset => ("计数复位", Tone::Warn),
        IoCommState::Pending => ("统计中", Tone::Muted),
        IoCommState::Unknown => ("未知", Tone::Muted),
    }
}

/// Text and colour of a channel-to-point verdict.
pub fn verify_text(verdict: VerifyVerdict) -> (&'static str, Tone) {
    match verdict {
        VerifyVerdict::Ok => ("一致", Tone::Ok),
        VerifyVerdict::Mismatch => ("不一致", Tone::Bad),
        VerifyVerdict::Abnormal => ("通道异常", Tone::Warn),
        VerifyVerdict::Missing => ("无点值", Tone::Warn),
        VerifyVerdict::Unknown => ("未知", Tone::Muted),
    }
}

/// Short name of a channel kind.
pub fn kind_text(kind: IoKind) -> &'static str {
    match kind {
        IoKind::Ai => "AI",
        IoKind::Ao => "AO",
        IoKind::Di => "DI",
        IoKind::Do => "DO",
        IoKind::Unknown => "—",
    }
}

/// Whether the drawing's board model and the scanned board name name the same board. Case and
/// separators are ignored, and one name may contain the other (`UW5214` matches `UW5214-A`).
pub fn model_matches(model: &str, board: &str) -> bool {
    let normalize = |text: &str| {
        text.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_uppercase()
    };
    let (model, board) = (normalize(model), normalize(board));
    if model.is_empty() || board.is_empty() {
        return true;
    }
    model.contains(&board) || board.contains(&model)
}

/// A number for display: `——` when there is none (never a zero).
pub fn fmt_number(value: Option<f64>, decimals: usize) -> String {
    match value {
        Some(value) if value.is_finite() => format!("{value:.decimals$}"),
        _ => "——".to_owned(),
    }
}

/// A count or raw word for display: `——` when missing.
pub fn fmt_count<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "——".to_owned(), |value| value.to_string())
}

/// Local wall-clock time, `HH:MM:SS`.
pub fn clock(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%H:%M:%S").to_string()
}

/// `HH:MM:SS` of a millisecond timestamp (`——` when it is out of range).
pub fn clock_millis(millis: i64) -> String {
    match Utc.timestamp_millis_opt(millis).single() {
        Some(at) => clock(at),
        None => "——".to_owned(),
    }
}

/// How long ago a timestamp was, in words, relative to `now`.
pub fn ago(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - at).num_seconds();
    match seconds {
        i64::MIN..=4 => "刚刚".to_owned(),
        5..=59 => format!("{seconds} 秒前"),
        60..=3599 => format!("{} 分前", seconds / 60),
        _ => clock(at),
    }
}

/// Board text of a board type code, as the console shows it.
pub fn board_text(board_type: u8) -> String {
    if board_type == 0 {
        "空槽".to_owned()
    } else {
        format!("类型 0x{board_type:02X}")
    }
}

fn non_empty(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn is_wired(label: &ModuleLabels, channel: u8) -> bool {
    label
        .channels
        .get(usize::from(channel))
        .is_some_and(|entry| {
            non_empty(entry.tag.as_deref()).is_some() || non_empty(entry.name.as_deref()).is_some()
        })
}

fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::legacy::{
        ChannelLabel, ControllerStatus, IoCommModule, IoModuleInfo, IoSample,
    };
    use chrono::Duration;

    const CONNECTOR: &str = "rx-test";
    const STAMP: &str = "2026-11-19T08:00:00Z";

    fn sample(channel: u8, diagnostic: IoDiagnostic) -> IoSample {
        IoSample {
            channel,
            kind: IoKind::Ai,
            signal_type: 46,
            signal_name: None,
            raw_value: Some(9000),
            status_raw: u16::from(diagnostic != IoDiagnostic::Normal) * 16,
            diagnostic,
            decoded_value: Some(12.5),
            value: (diagnostic == IoDiagnostic::Normal).then_some(12.5),
            unit: Some("C".into()),
        }
    }

    fn channel_row(
        station: u8,
        module: u8,
        channel: u8,
        diagnostic: IoDiagnostic,
        fresh: bool,
    ) -> IoChannelSnapshot {
        IoChannelSnapshot {
            connector_id: CONNECTOR.into(),
            station,
            module_index: module,
            node_address: 40 + module,
            board_type: 6,
            sample: sample(channel, diagnostic),
            observed_at: STAMP.into(),
            sender: "192.0.2.10:46286".into(),
            fresh,
        }
    }

    fn module_row(
        station: u8,
        module: u8,
        board_name: Option<&str>,
        online: bool,
    ) -> IoModuleSnapshot {
        IoModuleSnapshot {
            connector_id: CONNECTOR.into(),
            station,
            module: IoModuleInfo {
                module_index: module,
                node_address: 40 + module,
                board_type: 6,
                board_name: board_name.map(str::to_owned),
                online,
            },
            observed_at: STAMP.into(),
            sender: "192.0.2.10:46286".into(),
            fresh: true,
        }
    }

    fn label(
        station: u8,
        module: u8,
        model: Option<&str>,
        channels: &[(Option<&str>, Option<&str>)],
    ) -> ModuleLabels {
        ModuleLabels {
            station,
            module,
            model: model.map(str::to_owned),
            signal: Some("AI Pt100".into()),
            channels: channels
                .iter()
                .map(|(tag, name)| ChannelLabel {
                    tag: tag.map(str::to_owned),
                    name: name.map(str::to_owned),
                })
                .collect(),
        }
    }

    fn comm_row(station: u8, state: IoCommState) -> IoCommSnapshot {
        let mut modules = vec![IoCommModule {
            module_index: 0,
            counters: [0; 4],
            delta: None,
            state: IoCommState::Pending,
        }];
        modules.push(IoCommModule {
            module_index: 3,
            counters: [4, 4, 4, 4],
            delta: Some([1, 1, 1, 1]),
            state,
        });
        IoCommSnapshot {
            connector_id: CONNECTOR.into(),
            station,
            sender: "192.0.2.10:46286".into(),
            observed_at: STAMP.into(),
            observed_millis: 1,
            fresh: true,
            window_millis: Some(10_000),
            modules,
        }
    }

    fn history_point(millis: i64, decoded: Option<f64>) -> IoHistoryPoint {
        IoHistoryPoint {
            observed_millis: millis,
            raw_value: decoded.map(|_| 9000),
            status_raw: 0,
            diagnostic: IoDiagnostic::Normal,
            decoded_value: decoded,
            value: decoded,
            changed: true,
        }
    }

    #[test]
    fn tiles_follow_the_scan_the_drawing_and_the_comm_counters() {
        let channels = vec![
            channel_row(1, 3, 0, IoDiagnostic::Normal, true),
            channel_row(1, 3, 1, IoDiagnostic::ChannelAbnormal, true),
            channel_row(1, 3, 2, IoDiagnostic::ChannelAbnormal, true),
            channel_row(1, 5, 0, IoDiagnostic::Normal, false),
        ];
        let modules = vec![
            module_row(1, 3, Some("UW5214"), true),
            module_row(1, 4, None, false),
        ];
        // Drawing: module 3 has channels 0 and 1 wired; channel 2 is not wired, so its abnormal
        // diagnostic is expected and not counted.
        let labels = vec![label(
            1,
            3,
            Some("UW5214-A"),
            &[
                (Some("TT0101"), None),
                (None, Some("spare comment")),
                (None, None),
            ],
        )];
        let comm = vec![comm_row(1, IoCommState::NoResponse)];

        let tiles = build_tiles(CONNECTOR, &channels, &modules, &labels, &comm);
        assert_eq!(
            tiles.iter().map(ModuleTile::key).collect::<Vec<_>>(),
            [(1, 3), (1, 4), (1, 5)]
        );

        let m3 = &tiles[0];
        assert_eq!(m3.board, "UW5214");
        assert_eq!(m3.channels, 3);
        assert_eq!(m3.wired, Some(2));
        assert_eq!(
            m3.bad, 1,
            "only the wired channel with a bad diagnostic counts"
        );
        assert_eq!(m3.comm, Some(IoCommState::NoResponse));
        assert!(m3.comm_fresh);
        assert!(
            !m3.model_mismatch,
            "UW5214 and UW5214-A name the same board"
        );
        assert_eq!(m3.signal.as_deref(), Some("AI Pt100"));
        assert_eq!(m3.online, Some(true));
        assert!(m3.fresh);

        // A module with no channel rows: its freshness comes from the module list, and it has
        // no drawing and no counters.
        let m4 = &tiles[1];
        assert_eq!(m4.channels, 0);
        assert_eq!(m4.wired, None);
        assert_eq!(
            m4.board, "类型 0x06",
            "no name from the scan: the type code"
        );
        assert!(m4.fresh);
        assert_eq!(m4.online, Some(false));
        assert_eq!(m4.comm, None);

        // A module with a stale channel row is not fresh, and has no drawing.
        let m5 = &tiles[2];
        assert!(!m5.fresh);
        assert_eq!(m5.bad, 0);
        assert_eq!(m5.online, None);
    }

    #[test]
    fn a_drawing_for_another_board_is_flagged() {
        let channels = vec![channel_row(1, 3, 0, IoDiagnostic::Normal, true)];
        let modules = vec![module_row(1, 3, Some("UW5214"), true)];
        let labels = vec![label(1, 3, Some("UW1234"), &[(Some("TT0101"), None)])];
        let tiles = build_tiles(CONNECTOR, &channels, &modules, &labels, &[]);
        assert!(tiles[0].model_mismatch);
    }

    #[test]
    fn an_empty_slot_is_type_zero_without_channels() {
        let modules = vec![IoModuleSnapshot {
            module: IoModuleInfo {
                module_index: 7,
                node_address: 0,
                board_type: 0,
                board_name: None,
                online: false,
            },
            ..module_row(1, 7, None, false)
        }];
        let tiles = build_tiles(CONNECTOR, &[], &modules, &[], &[]);
        assert!(tiles[0].is_empty_slot());
        assert_eq!(tiles[0].board, "空槽");
    }

    #[test]
    fn other_connectors_are_left_out() {
        let mut other = channel_row(1, 3, 0, IoDiagnostic::Normal, true);
        other.connector_id = "rx-other".into();
        let tiles = build_tiles(CONNECTOR, &[other], &[], &[], &[]);
        assert!(tiles.is_empty());
    }

    #[test]
    fn channel_rows_carry_labels_verdicts_and_activity_in_channel_order() {
        let channels = vec![
            channel_row(1, 3, 2, IoDiagnostic::Normal, true),
            channel_row(1, 3, 0, IoDiagnostic::ChannelAbnormal, true),
        ];
        let labels = label(
            1,
            3,
            None,
            &[(Some("TT0101"), Some("feed temperature")), (None, None)],
        );
        let verify = vec![ChannelVerify {
            station: 1,
            module: 3,
            channel: 0,
            packed_index: 17,
            tag: "TT0101".into(),
            low: 0.0,
            high: 100.0,
            invert: false,
            milli_amps: Some(12.0),
            diagnostic: Some("channelabnormal".into()),
            point_value: None,
            expected: Some(50.0),
            verdict: VerifyVerdict::Abnormal,
            opening_percent: Some(50.0),
        }];
        let activity = vec![IoChannelActivity {
            connector_id: CONNECTOR.into(),
            station: 1,
            module_index: 3,
            channel: 0,
            samples: 4,
            changes: 2,
            raw_min: None,
            raw_max: None,
            decoded_min: None,
            decoded_max: None,
            last_change_millis: Some(1_000),
        }];
        let rows = channel_rows(
            CONNECTOR,
            1,
            3,
            &channels,
            Some(&labels),
            &verify,
            &activity,
        );
        assert_eq!(rows.iter().map(|r| r.channel).collect::<Vec<_>>(), [0, 2]);
        let first = &rows[0];
        assert_eq!(first.tag.as_deref(), Some("TT0101"));
        assert_eq!(first.comment.as_deref(), Some("feed temperature"));
        assert_eq!(first.signal.as_deref(), Some("AI Pt100"));
        assert_eq!(first.verify, Some(VerifyVerdict::Abnormal));
        assert_eq!(first.changes, Some(2));
        assert_eq!(first.value, None, "abnormal channel has no usable value");
        assert_eq!(first.decoded, Some(12.5));
        let second = &rows[1];
        assert_eq!(second.tag, None);
        assert_eq!(
            second.signal, None,
            "unwired channel gets no drawing signal"
        );
        assert_eq!(second.verify, None);
        assert_eq!(second.changes, None);
    }

    #[test]
    fn selection_keeps_what_still_exists() {
        let connectors = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(
            choose_connector(Some("b"), &connectors).as_deref(),
            Some("b")
        );
        assert_eq!(
            choose_connector(Some("gone"), &connectors).as_deref(),
            Some("a")
        );
        assert_eq!(choose_connector(None, &[]), None);

        let channels = vec![channel_row(1, 3, 0, IoDiagnostic::Normal, true)];
        let tiles = build_tiles(
            CONNECTOR,
            &channels,
            &[module_row(1, 1, None, true)],
            &[],
            &[],
        );
        assert_eq!(choose_module(Some((1, 3)), &tiles), Some((1, 3)));
        assert_eq!(
            choose_module(Some((9, 9)), &tiles),
            Some((1, 3)),
            "the module with channels wins"
        );
        assert_eq!(choose_module(None, &[]), None);
    }

    #[test]
    fn receiver_summary_counts_fresh_modules_or_says_when_data_stopped() {
        assert_eq!(receiver_summary(&[]).0, "尚未收到物理 I/O 扫描");
        let channels = vec![
            channel_row(1, 3, 0, IoDiagnostic::Normal, true),
            channel_row(1, 4, 0, IoDiagnostic::Normal, false),
        ];
        let tiles = build_tiles(CONNECTOR, &channels, &[], &[], &[]);
        let (text, tone) = receiver_summary(&tiles);
        assert_eq!(text, "接收中 · 1/2 模件新鲜");
        assert_eq!(tone, Tone::Ok);

        let stale = vec![channel_row(1, 4, 0, IoDiagnostic::Normal, false)];
        let tiles = build_tiles(CONNECTOR, &stale, &[], &[], &[]);
        let (text, tone) = receiver_summary(&tiles);
        assert!(text.starts_with("无新数据 · 最后 "), "{text}");
        assert_eq!(tone, Tone::Warn);
    }

    #[test]
    fn history_stats_skip_points_without_numbers() {
        let points = vec![
            history_point(1_000, Some(10.0)),
            history_point(2_000, None),
            history_point(3_000, Some(14.0)),
            history_point(4_000, Some(12.0)),
        ];
        let stats = history_stats(&points).expect("numbers present");
        assert_eq!((stats.min, stats.max, stats.last), (10.0, 14.0, 12.0));
        assert_eq!(stats.points, 4);
        assert_eq!(history_series(&points)[1], (2_000, None));
        assert!(history_stats(&[history_point(1, None)]).is_none());
    }

    #[test]
    fn numbers_are_dashes_when_missing_never_zero() {
        assert_eq!(fmt_number(None, 2), "——");
        assert_eq!(fmt_number(Some(f64::NAN), 2), "——");
        assert_eq!(fmt_number(Some(12.5), 2), "12.50");
        assert_eq!(fmt_count::<u32>(None), "——");
        assert_eq!(fmt_count(Some(0u32)), "0");
    }

    #[test]
    fn ages_read_in_words() {
        let now = Utc::now();
        assert_eq!(ago(now - Duration::seconds(2), now), "刚刚");
        assert_eq!(ago(now - Duration::seconds(30), now), "30 秒前");
        assert_eq!(ago(now - Duration::seconds(150), now), "2 分前");
    }

    #[test]
    fn status_words_have_text_and_tone() {
        assert_eq!(
            diagnostic_text(IoDiagnostic::ChannelAbnormal),
            ("通道异常", Tone::Bad)
        );
        assert_eq!(comm_text(IoCommState::Normal), ("全部应答", Tone::Ok));
        assert_eq!(verify_text(VerifyVerdict::Mismatch), ("不一致", Tone::Bad));
        assert_eq!(kind_text(IoKind::Ao), "AO");
    }

    #[test]
    fn model_comparison_ignores_case_and_separators() {
        assert!(model_matches("uw-5214", "UW5214"));
        assert!(model_matches("UW5214", "UW5214A"));
        assert!(!model_matches("UW1234", "UW5214"));
        assert!(model_matches("", "UW5214"), "no model: nothing to compare");
    }

    #[test]
    fn controllers_and_connectors_are_collected_in_order() {
        let status = ControllerStatus {
            station: 1,
            snet_address: 40,
            hardware_code: 1,
            cnet_ok: [true, true],
            project_id: "0x0".into(),
            rdb_version: 1,
            apu_version: 1,
            program_version: 1,
            io_version: 1,
            run_flags: 0,
            main_run: true,
            system_time_seconds: None,
            cpu_usage_percent: 1,
            memory_total: 1,
            memory_free: 1,
            memory_usage_percent: Some(0),
            cnet_load_raw: [0, 0],
        };
        let controllers = vec![ControllerSnapshot {
            connector_id: "z".into(),
            station: 1,
            status,
            sender: "192.0.2.10:46286".into(),
            observed_at: STAMP.into(),
            observed_millis: 1,
            fresh: true,
        }];
        let channels = vec![channel_row(1, 3, 0, IoDiagnostic::Normal, true)];
        assert_eq!(connectors(&channels, &[], &controllers), ["rx-test", "z"]);
    }
}
