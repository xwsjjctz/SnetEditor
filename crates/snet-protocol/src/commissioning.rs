use super::{
    parse_io_frame, parse_rdb_frame, CaptureRecord, DatagramDeduplicator, Error, ParseOptions,
    ProjectCatalog, ProjectValueType, PureRustBlackBox, RdbBlock, SnetFrame, StatusKind,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommissioningVerdict {
    Pass,
    PassWithWarnings,
    Fail,
}

impl CommissioningVerdict {
    pub fn passed(self) -> bool {
        !matches!(self, Self::Fail)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::PassWithWarnings => "PASS WITH WARNINGS",
            Self::Fail => "FAIL",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommissioningCheckStatus {
    Pass,
    Warning,
    Fail,
    NotEvaluated,
}

impl CommissioningCheckStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warning => "WARN",
            Self::Fail => "FAIL",
            Self::NotEvaluated => "N/A",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CommissioningCheck {
    pub code: String,
    pub status: CommissioningCheckStatus,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommissioningBlockKind {
    Current,
    Quality,
    Alarm,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommissioningBlockReport {
    pub kind: CommissioningBlockKind,
    pub subtype: u8,
    pub group: u8,
    pub chunk: u8,
    pub observations: u64,
    pub first_observed_millis: i64,
    pub last_observed_millis: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommissioningPointGap {
    pub packed_index: u16,
    pub packed_index_hex: String,
    pub info_id: u32,
    pub info_id_hex: String,
    pub tag: String,
    pub module_address: Option<u8>,
    pub channel: Option<u8>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommissioningStationReport {
    pub station: u8,
    pub required: bool,
    pub project_name: Option<String>,
    pub project_fingerprint: Option<String>,
    pub expected_points: Option<usize>,
    pub expected_physical_points: Option<usize>,
    pub unknown_value_types: Option<usize>,
    pub observed_current_addresses: usize,
    pub observed_quality_addresses: usize,
    pub observed_alarm_addresses: usize,
    pub expected_current_seen: Option<usize>,
    pub expected_quality_seen: Option<usize>,
    pub expected_alarm_seen: Option<usize>,
    pub missing_current: Vec<CommissioningPointGap>,
    pub missing_quality: Vec<CommissioningPointGap>,
    pub missing_alarm: Vec<CommissioningPointGap>,
    pub current_blocks_below_minimum: Vec<CommissioningBlockReport>,
    pub blocks: Vec<CommissioningBlockReport>,
    pub senders: Vec<String>,
    pub project_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommissioningReport {
    pub verdict: CommissioningVerdict,
    pub observation_window_millis: u64,
    pub capture_span_millis: u64,
    pub first_observed_millis: Option<i64>,
    pub last_observed_millis: Option<i64>,
    pub datagrams_received: u64,
    pub duplicate_datagrams: u64,
    pub valid_frames: u64,
    pub invalid_frames: u64,
    pub invalid_frame_reasons: BTreeMap<String, u64>,
    pub non_rdb_frames: u64,
    /// Type-1 cells that could be physical I/O scans (subtype 3..=18 / 60..=75).
    pub io_scan_candidates: u64,
    /// Decoded physical I/O scan frames (two module records each).
    pub decoded_io_scans: u64,
    pub io_scan_modules: u64,
    pub io_scan_errors: u64,
    pub unsupported_rdb_subtypes: BTreeMap<u8, u64>,
    pub decoded_rdb_blocks: u64,
    pub rdb_decode_errors: u64,
    pub rdb_decode_error_reasons: BTreeMap<String, u64>,
    pub blackbox_wrapped_frames: u64,
    pub special_project_marker_frames: u64,
    pub project_ids: Vec<String>,
    pub senders: Vec<String>,
    pub stations: Vec<CommissioningStationReport>,
    pub checks: Vec<CommissioningCheck>,
}

#[derive(Clone, Debug)]
struct ExpectedPoint {
    packed_index: u16,
    info_id: u32,
    tag: String,
    module_address: Option<u8>,
    channel: Option<u8>,
    value_type: ProjectValueType,
}

impl ExpectedPoint {
    fn gap(&self) -> CommissioningPointGap {
        CommissioningPointGap {
            packed_index: self.packed_index,
            packed_index_hex: format!("0x{:04X}", self.packed_index),
            info_id: self.info_id,
            info_id_hex: format!("0x{:08X}", self.info_id),
            tag: self.tag.clone(),
            module_address: self.module_address,
            channel: self.channel,
        }
    }
}

#[derive(Clone, Debug)]
struct ExpectedStation {
    project_name: String,
    fingerprint: String,
    points: BTreeMap<u16, ExpectedPoint>,
}

#[derive(Clone, Debug)]
pub struct CommissioningCriteria {
    pub parse_options: ParseOptions,
    pub required_stations: BTreeSet<u8>,
    pub minimum_current_block_observations: u64,
    pub require_quality: bool,
    pub require_alarm: bool,
    pub dedup_window_millis: u64,
    expected_stations: BTreeMap<u8, ExpectedStation>,
}

impl CommissioningCriteria {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        catalogs: Vec<ProjectCatalog>,
        required_stations: impl IntoIterator<Item = u8>,
        minimum_current_block_observations: u64,
        require_quality: bool,
        require_alarm: bool,
        dedup_window_millis: u64,
        mut parse_options: ParseOptions,
    ) -> super::Result<Self> {
        if minimum_current_block_observations == 0 {
            return Err(Error::InvalidArgument(
                "minimum current block observations must be greater than zero".into(),
            ));
        }

        let mut expected_stations = BTreeMap::new();
        let mut catalog_project_id = None;
        for catalog in catalogs {
            if let Some(id) = &catalog.wire_project_id {
                let id = u64::from_str_radix(id.trim_start_matches("0x"), 16).map_err(|_| {
                    Error::InvalidArgument("invalid catalogue wire Project ID".into())
                })?;
                if catalog_project_id.is_some_and(|expected| expected != id) {
                    return Err(Error::InvalidArgument(
                        "engineering projects have different wire Project IDs".into(),
                    ));
                }
                catalog_project_id = Some(id);
            }
            let mut points = BTreeMap::new();
            for point in catalog.points {
                let expected = ExpectedPoint {
                    packed_index: point.packed_index,
                    info_id: point.info_id,
                    tag: point.tag,
                    module_address: point.module_address,
                    channel: point.channel,
                    value_type: point.value_type,
                };
                if points.insert(expected.packed_index, expected).is_some() {
                    return Err(Error::InvalidArgument(format!(
                        "project {} contains duplicate packed index 0x{:04X}",
                        catalog.project_name, point.packed_index
                    )));
                }
            }
            let station = catalog.station;
            if expected_stations
                .insert(
                    station,
                    ExpectedStation {
                        project_name: catalog.project_name,
                        fingerprint: catalog.fingerprint,
                        points,
                    },
                )
                .is_some()
            {
                return Err(Error::InvalidArgument(format!(
                    "more than one engineering project was supplied for station {station}"
                )));
            }
        }

        if let Some(id) = catalog_project_id {
            if parse_options
                .expected_project_id
                .is_some_and(|expected| expected != id)
            {
                return Err(Error::InvalidArgument(
                    "expected wire Project ID disagrees with engineering project".into(),
                ));
            }
            parse_options.expected_project_id = Some(id);
        }
        let mut required_stations = required_stations.into_iter().collect::<BTreeSet<_>>();
        required_stations.extend(expected_stations.keys().copied());
        Ok(Self {
            parse_options,
            required_stations,
            minimum_current_block_observations,
            require_quality,
            require_alarm,
            dedup_window_millis,
            expected_stations,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct BlockKey {
    kind: CommissioningBlockKind,
    group: u8,
    chunk: u8,
}

#[derive(Clone, Debug)]
struct BlockObservation {
    count: u64,
    first_observed_millis: i64,
    last_observed_millis: i64,
}

impl BlockObservation {
    fn observe(&mut self, observed_millis: i64) {
        self.count += 1;
        self.first_observed_millis = self.first_observed_millis.min(observed_millis);
        self.last_observed_millis = self.last_observed_millis.max(observed_millis);
    }
}

#[derive(Default)]
struct StationObservation {
    current_addresses: BTreeSet<u16>,
    quality_addresses: BTreeSet<u16>,
    alarm_addresses: BTreeSet<u16>,
    blocks: BTreeMap<BlockKey, BlockObservation>,
    senders: BTreeSet<String>,
    project_ids: BTreeSet<String>,
}

impl StationObservation {
    fn observe_block(
        &mut self,
        block: &RdbBlock,
        observed_millis: i64,
        sender: String,
        project_id: String,
    ) {
        self.senders.insert(sender);
        self.project_ids.insert(project_id);
        let key = match block {
            RdbBlock::Current(block) => {
                self.current_addresses.extend(
                    block
                        .samples
                        .iter()
                        .map(|sample| sample.address.packed_index),
                );
                BlockKey {
                    kind: CommissioningBlockKind::Current,
                    group: block.group,
                    chunk: block.chunk,
                }
            }
            RdbBlock::Status(block) => {
                let (kind, addresses) = match block.kind {
                    StatusKind::Quality => {
                        (CommissioningBlockKind::Quality, &mut self.quality_addresses)
                    }
                    StatusKind::Alarm => (CommissioningBlockKind::Alarm, &mut self.alarm_addresses),
                };
                addresses.extend(
                    block
                        .samples
                        .iter()
                        .map(|sample| sample.address.packed_index),
                );
                BlockKey {
                    kind,
                    group: block.group,
                    chunk: block.chunk,
                }
            }
        };
        self.blocks
            .entry(key)
            .and_modify(|observation| observation.observe(observed_millis))
            .or_insert(BlockObservation {
                count: 1,
                first_observed_millis: observed_millis,
                last_observed_millis: observed_millis,
            });
    }
}

struct CommissioningAnalyzer<'a> {
    criteria: &'a CommissioningCriteria,
    first_observed_millis: Option<i64>,
    last_observed_millis: Option<i64>,
    datagrams_received: u64,
    duplicate_datagrams: u64,
    valid_frames: u64,
    invalid_frames: u64,
    invalid_frame_reasons: BTreeMap<String, u64>,
    non_rdb_frames: u64,
    rdb_frames: u64,
    io_scan_candidates: u64,
    decoded_io_scans: u64,
    io_scan_modules: u64,
    io_scan_errors: u64,
    unsupported_rdb_subtypes: BTreeMap<u8, u64>,
    decoded_rdb_blocks: u64,
    rdb_decode_errors: u64,
    rdb_decode_error_reasons: BTreeMap<String, u64>,
    blackbox_wrapped_frames: u64,
    special_project_marker_frames: u64,
    project_ids: BTreeSet<String>,
    senders: BTreeSet<String>,
    stations: BTreeMap<u8, StationObservation>,
    dedup: DatagramDeduplicator,
}

impl<'a> CommissioningAnalyzer<'a> {
    fn new(criteria: &'a CommissioningCriteria) -> Self {
        Self {
            criteria,
            first_observed_millis: None,
            last_observed_millis: None,
            datagrams_received: 0,
            duplicate_datagrams: 0,
            valid_frames: 0,
            invalid_frames: 0,
            invalid_frame_reasons: BTreeMap::new(),
            non_rdb_frames: 0,
            rdb_frames: 0,
            io_scan_candidates: 0,
            decoded_io_scans: 0,
            io_scan_modules: 0,
            io_scan_errors: 0,
            unsupported_rdb_subtypes: BTreeMap::new(),
            decoded_rdb_blocks: 0,
            rdb_decode_errors: 0,
            rdb_decode_error_reasons: BTreeMap::new(),
            blackbox_wrapped_frames: 0,
            special_project_marker_frames: 0,
            project_ids: BTreeSet::new(),
            senders: BTreeSet::new(),
            stations: BTreeMap::new(),
            dedup: DatagramDeduplicator::new(Duration::from_millis(criteria.dedup_window_millis)),
        }
    }

    fn observe(&mut self, record: &CaptureRecord) {
        self.datagrams_received += 1;
        self.first_observed_millis = Some(
            self.first_observed_millis
                .map_or(record.observed_millis, |first| {
                    first.min(record.observed_millis)
                }),
        );
        self.last_observed_millis = Some(
            self.last_observed_millis
                .map_or(record.observed_millis, |last| {
                    last.max(record.observed_millis)
                }),
        );
        self.senders.insert(record.sender.to_string());

        let frame =
            match SnetFrame::parse_with_options(&record.datagram, self.criteria.parse_options) {
                Ok(frame) => frame,
                Err(error) => {
                    self.invalid_frames += 1;
                    increment(&mut self.invalid_frame_reasons, error_category(&error));
                    return;
                }
            };
        self.valid_frames += 1;
        if frame.header.is_blackbox_wrapped() {
            self.blackbox_wrapped_frames += 1;
        }
        if frame.uses_special_project_marker {
            self.special_project_marker_frames += 1;
        }
        let project_id = frame
            .project_id()
            .map(|value| format!("0x{value:016X}"))
            .unwrap_or_else(|| "UWin/Tech".to_owned());
        self.project_ids.insert(project_id.clone());

        let first = self.first_observed_millis.unwrap_or(record.observed_millis);
        let relative_millis =
            u64::try_from(record.observed_millis.saturating_sub(first)).unwrap_or_default();
        if !self.dedup.accept(&record.datagram, relative_millis) {
            self.duplicate_datagrams += 1;
            return;
        }

        if frame.header.message_type() != super::frame::RDB_TYPE {
            self.non_rdb_frames += 1;
            self.observe_io_scan(&frame);
            return;
        }
        self.rdb_frames += 1;
        let block = match parse_rdb_frame(&frame, Some(&PureRustBlackBox)) {
            Ok(block) => block,
            Err(Error::UnsupportedRdbSubtype(subtype)) => {
                *self.unsupported_rdb_subtypes.entry(subtype).or_default() += 1;
                return;
            }
            Err(error) => {
                self.rdb_decode_errors += 1;
                increment(&mut self.rdb_decode_error_reasons, error_category(&error));
                return;
            }
        };
        self.decoded_rdb_blocks += 1;
        self.stations
            .entry(block.station())
            .or_default()
            .observe_block(
                &block,
                record.observed_millis,
                record.sender.to_string(),
                project_id,
            );
    }

    /// Physical I/O scans keep flowing on firmware that no longer broadcasts
    /// point values (observed on CTLPROG 0x017E17AA), so they are the only
    /// live evidence a power-on check can still use there.
    fn observe_io_scan(&mut self, frame: &SnetFrame<'_>) {
        if super::io::is_scan_candidate(&frame.header) {
            self.io_scan_candidates += 1;
        }
        match parse_io_frame(frame, Some(&PureRustBlackBox)) {
            Ok(Some(block)) => {
                self.decoded_io_scans += 1;
                self.io_scan_modules += block.modules.len() as u64;
            }
            Ok(None) => {}
            Err(_) => self.io_scan_errors += 1,
        }
    }

    fn finish(self, observation_window_millis: u64) -> CommissioningReport {
        let capture_span_millis = self
            .first_observed_millis
            .zip(self.last_observed_millis)
            .map(|(first, last)| u64::try_from(last.saturating_sub(first)).unwrap_or_default())
            .unwrap_or_default();
        let mut station_ids = self.stations.keys().copied().collect::<BTreeSet<_>>();
        station_ids.extend(self.criteria.required_stations.iter().copied());
        station_ids.extend(self.criteria.expected_stations.keys().copied());

        let mut checks = Vec::new();
        checks.push(check(
            "traffic_received",
            if self.datagrams_received > 0 {
                CommissioningCheckStatus::Pass
            } else {
                CommissioningCheckStatus::Fail
            },
            format!("received {} UDP datagrams", self.datagrams_received),
        ));
        checks.push(check(
            "frame_integrity",
            if self.invalid_frames == 0 {
                CommissioningCheckStatus::Pass
            } else {
                CommissioningCheckStatus::Warning
            },
            format!(
                "{} valid frames and {} invalid frames",
                self.valid_frames, self.invalid_frames
            ),
        ));
        checks.push(check(
            "rdb_decoding",
            if self.decoded_rdb_blocks > 0 {
                CommissioningCheckStatus::Pass
            } else if self.rdb_frames == 0 {
                // Nothing to decode: this firmware class broadcasts I/O scans
                // only, so the absence of RDB frames is not a defect.
                CommissioningCheckStatus::NotEvaluated
            } else {
                CommissioningCheckStatus::Fail
            },
            format!(
                "decoded {} supported RDB blocks from {} RDB frames with {} decode errors",
                self.decoded_rdb_blocks, self.rdb_frames, self.rdb_decode_errors
            ),
        ));
        checks.push(check(
            "io_scan_decoding",
            if self.decoded_io_scans > 0 {
                CommissioningCheckStatus::Pass
            } else if self.io_scan_candidates == 0 {
                CommissioningCheckStatus::NotEvaluated
            } else {
                CommissioningCheckStatus::Warning
            },
            format!(
                "decoded {} I/O scan frames covering {} module records with {} decode errors",
                self.decoded_io_scans, self.io_scan_modules, self.io_scan_errors
            ),
        ));
        if self.rdb_decode_errors > 0 {
            checks.push(check(
                "rdb_decode_errors",
                CommissioningCheckStatus::Warning,
                format!("{} RDB frames could not be decoded", self.rdb_decode_errors),
            ));
        }

        let regular_project_ids = self
            .project_ids
            .iter()
            .filter(|id| id.as_str() != "UWin/Tech")
            .cloned()
            .collect::<Vec<_>>();
        let project_identity_status = if regular_project_ids.len() > 1 {
            CommissioningCheckStatus::Fail
        } else if let Some(expected) = self.criteria.parse_options.expected_project_id {
            let expected = format!("0x{expected:016X}");
            if regular_project_ids.iter().any(|actual| actual == &expected) {
                CommissioningCheckStatus::Pass
            } else if self.special_project_marker_frames > 0 {
                CommissioningCheckStatus::Warning
            } else {
                CommissioningCheckStatus::Fail
            }
        } else {
            CommissioningCheckStatus::NotEvaluated
        };
        checks.push(check(
            "project_identity",
            project_identity_status,
            if self.project_ids.is_empty() {
                "no valid project identifier was observed".to_owned()
            } else {
                format!(
                    "observed project identifiers: {}",
                    self.project_ids
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
        ));

        let mut stations = Vec::new();
        for station in station_ids {
            let empty = StationObservation::default();
            let observation = self.stations.get(&station).unwrap_or(&empty);
            let expected = self.criteria.expected_stations.get(&station);
            let required = self.criteria.required_stations.contains(&station);
            let report = build_station_report(
                station,
                required,
                expected,
                observation,
                self.criteria.minimum_current_block_observations,
            );
            append_station_checks(&mut checks, &report, self.criteria);
            stations.push(report);
        }

        if self.criteria.required_stations.is_empty() && self.criteria.expected_stations.is_empty()
        {
            let maximum_observations = self
                .stations
                .values()
                .flat_map(|station| station.blocks.iter())
                .filter(|(key, _)| key.kind == CommissioningBlockKind::Current)
                .map(|(_, observation)| observation.count)
                .max()
                .unwrap_or_default();
            checks.push(check(
                "current_block_repetition",
                if maximum_observations >= self.criteria.minimum_current_block_observations {
                    CommissioningCheckStatus::Pass
                } else if self.rdb_frames == 0 {
                    // No current blocks are broadcast at all; repetition cannot be
                    // judged on this firmware class.
                    CommissioningCheckStatus::NotEvaluated
                } else {
                    CommissioningCheckStatus::Fail
                },
                format!(
                    "highest repeated current block count is {maximum_observations}; minimum is {}",
                    self.criteria.minimum_current_block_observations
                ),
            ));
        }

        let verdict = if checks
            .iter()
            .any(|check| check.status == CommissioningCheckStatus::Fail)
        {
            CommissioningVerdict::Fail
        } else if checks
            .iter()
            .any(|check| check.status == CommissioningCheckStatus::Warning)
        {
            CommissioningVerdict::PassWithWarnings
        } else {
            CommissioningVerdict::Pass
        };
        CommissioningReport {
            verdict,
            observation_window_millis,
            capture_span_millis,
            first_observed_millis: self.first_observed_millis,
            last_observed_millis: self.last_observed_millis,
            datagrams_received: self.datagrams_received,
            duplicate_datagrams: self.duplicate_datagrams,
            valid_frames: self.valid_frames,
            invalid_frames: self.invalid_frames,
            invalid_frame_reasons: self.invalid_frame_reasons,
            non_rdb_frames: self.non_rdb_frames,
            io_scan_candidates: self.io_scan_candidates,
            decoded_io_scans: self.decoded_io_scans,
            io_scan_modules: self.io_scan_modules,
            io_scan_errors: self.io_scan_errors,
            unsupported_rdb_subtypes: self.unsupported_rdb_subtypes,
            decoded_rdb_blocks: self.decoded_rdb_blocks,
            rdb_decode_errors: self.rdb_decode_errors,
            rdb_decode_error_reasons: self.rdb_decode_error_reasons,
            blackbox_wrapped_frames: self.blackbox_wrapped_frames,
            special_project_marker_frames: self.special_project_marker_frames,
            project_ids: self.project_ids.into_iter().collect(),
            senders: self.senders.into_iter().collect(),
            stations,
            checks,
        }
    }
}

pub fn analyze_commissioning_capture(
    records: &[CaptureRecord],
    criteria: &CommissioningCriteria,
    observation_window_millis: u64,
) -> CommissioningReport {
    let mut analyzer = CommissioningAnalyzer::new(criteria);
    for record in records {
        analyzer.observe(record);
    }
    analyzer.finish(observation_window_millis)
}

pub fn render_commissioning_report(report: &CommissioningReport) -> String {
    use crate::table;
    let mut output = String::new();
    let _ = writeln!(output, "SNet 上电核对：{}", report.verdict.label());
    let _ = writeln!(output, "{}", "─".repeat(72));
    let summary: Vec<(&str, String)> = vec![
        (
            "观察窗口",
            format!(
                "{} ms（抓包跨度 {} ms）",
                report.observation_window_millis, report.capture_span_millis
            ),
        ),
        (
            "报文",
            format!(
                "{} 个（重复 {}）",
                report.datagrams_received, report.duplicate_datagrams
            ),
        ),
        (
            "帧",
            format!(
                "有效 {} · 无效 {} · RDB {} · 解码错误 {} · BlackBox {}",
                report.valid_frames,
                report.invalid_frames,
                report.decoded_rdb_blocks,
                report.rdb_decode_errors,
                report.blackbox_wrapped_frames
            ),
        ),
        (
            "I/O 扫描",
            format!(
                "{} 帧 · {} 个模件记录 · 错误 {}",
                report.decoded_io_scans, report.io_scan_modules, report.io_scan_errors
            ),
        ),
    ];
    for (label, value) in summary {
        let _ = writeln!(output, "{}{}", table::pad_right(label, 12), value);
    }
    if !report.project_ids.is_empty() {
        let _ = writeln!(
            output,
            "{}{}",
            table::pad_right("工程 ID", 12),
            report.project_ids.join(", ")
        );
    }
    if !report.senders.is_empty() {
        let _ = writeln!(
            output,
            "{}{}",
            table::pad_right("来源", 12),
            report.senders.join(", ")
        );
    }

    for station in &report.stations {
        let expected = station
            .expected_points
            .map(|value| value.to_string())
            .unwrap_or_else(|| "未提供".to_owned());
        let _ = writeln!(
            output,
            "
站 {}{}",
            station.station,
            if station.required { "（必需）" } else { "" }
        );
        let current_blocks = station
            .blocks
            .iter()
            .filter(|block| block.kind == CommissioningBlockKind::Current)
            .count();
        let quality_blocks = station
            .blocks
            .iter()
            .filter(|block| block.kind == CommissioningBlockKind::Quality)
            .count();
        let alarm_blocks = station
            .blocks
            .iter()
            .filter(|block| block.kind == CommissioningBlockKind::Alarm)
            .count();
        let rows: Vec<(&str, String)> = vec![
            ("期望点数", expected),
            (
                "观测点数",
                format!(
                    "current {} · quality {} · alarm {}",
                    station.observed_current_addresses,
                    station.observed_quality_addresses,
                    station.observed_alarm_addresses
                ),
            ),
            (
                "映射点数",
                match station.expected_points {
                    Some(total) => format!(
                        "{}/{}/{} / {}",
                        station.expected_current_seen.unwrap_or_default(),
                        station.expected_quality_seen.unwrap_or_default(),
                        station.expected_alarm_seen.unwrap_or_default(),
                        total
                    ),
                    None => "—".into(),
                },
            ),
            (
                "数据块",
                format!(
                    "current {current_blocks} · quality {quality_blocks} · alarm {alarm_blocks}"
                ),
            ),
            ("来源", station.senders.join(", ")),
        ];
        for (label, value) in rows {
            let _ = writeln!(output, "  {}{}", table::pad_right(label, 10), value);
        }
        render_gaps(&mut output, "  缺失 current", &station.missing_current);
        if !station.missing_quality.is_empty() {
            render_gaps(&mut output, "  缺失 quality", &station.missing_quality);
        }
        if !station.missing_alarm.is_empty() {
            render_gaps(&mut output, "  缺失 alarm", &station.missing_alarm);
        }
    }

    let passed = report
        .checks
        .iter()
        .filter(|check| check.status.label() == "PASS")
        .count();
    let failed = report
        .checks
        .iter()
        .filter(|check| check.status.label() == "FAIL")
        .count();
    let other = report.checks.len().saturating_sub(passed + failed);

    let _ = writeln!(
        output,
        "
检查项"
    );
    let rows: Vec<Vec<String>> = report
        .checks
        .iter()
        .map(|check| {
            vec![
                check.status.label().to_string(),
                check.code.clone(),
                check.message.clone(),
            ]
        })
        .collect();
    output.push_str(&table::render(
        &["结果", "检查项", "说明"],
        &rows,
        &[false, false, false],
    ));
    let _ = writeln!(
        output,
        "
合计 {} 项：PASS {} · FAIL {} · 其它 {}",
        report.checks.len(),
        passed,
        failed,
        other
    );
    output
}

fn build_station_report(
    station: u8,
    required: bool,
    expected: Option<&ExpectedStation>,
    observation: &StationObservation,
    minimum_current_block_observations: u64,
) -> CommissioningStationReport {
    let expected_points = expected.map(|expected| expected.points.len());
    let expected_physical_points = expected.map(|expected| {
        expected
            .points
            .values()
            .filter(|point| point.module_address.is_some() && point.channel.is_some())
            .count()
    });
    let unknown_value_types = expected.map(|expected| {
        expected
            .points
            .values()
            .filter(|point| point.value_type == ProjectValueType::Unknown)
            .count()
    });
    let missing = |addresses: &BTreeSet<u16>| {
        expected
            .into_iter()
            .flat_map(|expected| expected.points.values())
            .filter(|point| !addresses.contains(&point.packed_index))
            .map(ExpectedPoint::gap)
            .collect::<Vec<_>>()
    };
    let seen = |addresses: &BTreeSet<u16>| {
        expected.map(|expected| {
            expected
                .points
                .keys()
                .filter(|index| addresses.contains(index))
                .count()
        })
    };
    let blocks = observation
        .blocks
        .iter()
        .map(|(key, observation)| block_report(*key, observation))
        .collect::<Vec<_>>();
    let expected_current_blocks = expected
        .map(|expected| {
            expected
                .points
                .keys()
                .map(|index| BlockKey {
                    kind: CommissioningBlockKind::Current,
                    group: (index >> 12) as u8,
                    chunk: ((index >> 8) & 0x0F) as u8,
                })
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let current_blocks_below_minimum = expected_current_blocks
        .into_iter()
        .filter_map(|key| {
            let observation = observation.blocks.get(&key);
            let count = observation.map(|value| value.count).unwrap_or_default();
            (count < minimum_current_block_observations).then(|| {
                observation.map_or(
                    CommissioningBlockReport {
                        kind: key.kind,
                        subtype: subtype(key.kind),
                        group: key.group,
                        chunk: key.chunk,
                        observations: 0,
                        first_observed_millis: 0,
                        last_observed_millis: 0,
                    },
                    |observation| block_report(key, observation),
                )
            })
        })
        .collect();
    CommissioningStationReport {
        station,
        required,
        project_name: expected.map(|value| value.project_name.clone()),
        project_fingerprint: expected.map(|value| value.fingerprint.clone()),
        expected_points,
        expected_physical_points,
        unknown_value_types,
        observed_current_addresses: observation.current_addresses.len(),
        observed_quality_addresses: observation.quality_addresses.len(),
        observed_alarm_addresses: observation.alarm_addresses.len(),
        expected_current_seen: seen(&observation.current_addresses),
        expected_quality_seen: seen(&observation.quality_addresses),
        expected_alarm_seen: seen(&observation.alarm_addresses),
        missing_current: missing(&observation.current_addresses),
        missing_quality: missing(&observation.quality_addresses),
        missing_alarm: missing(&observation.alarm_addresses),
        current_blocks_below_minimum,
        blocks,
        senders: observation.senders.iter().cloned().collect(),
        project_ids: observation.project_ids.iter().cloned().collect(),
    }
}

fn append_station_checks(
    checks: &mut Vec<CommissioningCheck>,
    report: &CommissioningStationReport,
    criteria: &CommissioningCriteria,
) {
    let station = report.station;
    if report.required {
        let has_current = report
            .blocks
            .iter()
            .any(|block| block.kind == CommissioningBlockKind::Current);
        checks.push(check(
            format!("station_{station}_current_present"),
            if has_current {
                CommissioningCheckStatus::Pass
            } else {
                CommissioningCheckStatus::Fail
            },
            if has_current {
                format!("station {station} emitted supported current-value blocks")
            } else {
                format!("station {station} emitted no supported current-value block")
            },
        ));
    }
    if let Some(expected) = report.expected_points {
        checks.push(check(
            format!("station_{station}_current_coverage"),
            if report.missing_current.is_empty() {
                CommissioningCheckStatus::Pass
            } else {
                CommissioningCheckStatus::Fail
            },
            format!(
                "covered {} of {expected} engineering points; {} missing",
                report.expected_current_seen.unwrap_or_default(),
                report.missing_current.len()
            ),
        ));
        checks.push(check(
            format!("station_{station}_current_repetition"),
            if report.current_blocks_below_minimum.is_empty() {
                CommissioningCheckStatus::Pass
            } else {
                CommissioningCheckStatus::Fail
            },
            format!(
                "{} expected current blocks are below the minimum of {} observations",
                report.current_blocks_below_minimum.len(),
                criteria.minimum_current_block_observations
            ),
        ));
        checks.push(check(
            format!("station_{station}_quality_coverage"),
            if criteria.require_quality {
                if report.missing_quality.is_empty() {
                    CommissioningCheckStatus::Pass
                } else {
                    CommissioningCheckStatus::Fail
                }
            } else {
                CommissioningCheckStatus::NotEvaluated
            },
            format!(
                "covered {} of {expected} engineering points; {} missing; required={}",
                report.expected_quality_seen.unwrap_or_default(),
                report.missing_quality.len(),
                criteria.require_quality
            ),
        ));
        checks.push(check(
            format!("station_{station}_alarm_coverage"),
            if criteria.require_alarm {
                if report.missing_alarm.is_empty() {
                    CommissioningCheckStatus::Pass
                } else {
                    CommissioningCheckStatus::Fail
                }
            } else {
                CommissioningCheckStatus::NotEvaluated
            },
            format!(
                "covered {} of {expected} engineering points; {} missing; required={}",
                report.expected_alarm_seen.unwrap_or_default(),
                report.missing_alarm.len(),
                criteria.require_alarm
            ),
        ));
        if report.unknown_value_types.unwrap_or_default() > 0 {
            checks.push(check(
                format!("station_{station}_value_types"),
                CommissioningCheckStatus::Warning,
                format!(
                    "{} engineering points have an unknown decoded value type",
                    report.unknown_value_types.unwrap_or_default()
                ),
            ));
        }
    } else if report.required {
        let maximum_observations = report
            .blocks
            .iter()
            .filter(|block| block.kind == CommissioningBlockKind::Current)
            .map(|block| block.observations)
            .max()
            .unwrap_or_default();
        checks.push(check(
            format!("station_{station}_current_repetition"),
            if maximum_observations >= criteria.minimum_current_block_observations {
                CommissioningCheckStatus::Pass
            } else {
                CommissioningCheckStatus::Fail
            },
            format!(
                "highest repeated current block count is {maximum_observations}; minimum is {}",
                criteria.minimum_current_block_observations
            ),
        ));
    }
}

fn block_report(key: BlockKey, observation: &BlockObservation) -> CommissioningBlockReport {
    CommissioningBlockReport {
        kind: key.kind,
        subtype: subtype(key.kind),
        group: key.group,
        chunk: key.chunk,
        observations: observation.count,
        first_observed_millis: observation.first_observed_millis,
        last_observed_millis: observation.last_observed_millis,
    }
}

fn subtype(kind: CommissioningBlockKind) -> u8 {
    match kind {
        CommissioningBlockKind::Current => super::rdb::SUBTYPE_CURRENT_VALUE,
        CommissioningBlockKind::Quality => super::rdb::SUBTYPE_QUALITY_STATUS,
        CommissioningBlockKind::Alarm => super::rdb::SUBTYPE_ALARM_STATUS,
    }
}

fn check(
    code: impl Into<String>,
    status: CommissioningCheckStatus,
    message: impl Into<String>,
) -> CommissioningCheck {
    CommissioningCheck {
        code: code.into(),
        status,
        message: message.into(),
    }
}

fn increment(map: &mut BTreeMap<String, u64>, key: &'static str) {
    *map.entry(key.to_owned()).or_default() += 1;
}

fn error_category(error: &Error) -> &'static str {
    match error {
        Error::DatagramTooShort { .. } => "datagram_too_short",
        Error::LengthOverflow => "length_overflow",
        Error::LengthMismatch { .. } => "length_mismatch",
        Error::UnsupportedVersion { .. } => "unsupported_version",
        Error::ProjectIdMismatch { .. } => "project_id_mismatch",
        Error::SpecialProjectMarkerRejected => "special_project_marker_rejected",
        Error::CrcMismatch { .. } => "crc_mismatch",
        Error::NotRdbType(_) => "not_rdb_type",
        Error::UnsupportedRdbSubtype(_) => "unsupported_rdb_subtype",
        Error::RdbPayloadLength { .. } => "rdb_payload_length",
        Error::BlackBoxRequired => "blackbox_required",
        Error::BlackBox(_) => "blackbox",
        Error::Io(_) => "io",
        Error::InvalidArgument(_) => "invalid_argument",
    }
}

fn render_gaps(output: &mut String, label: &str, gaps: &[CommissioningPointGap]) {
    if gaps.is_empty() {
        return;
    }
    let preview = gaps
        .iter()
        .take(20)
        .map(|gap| format!("{}({})", gap.tag, gap.packed_index_hex))
        .collect::<Vec<_>>()
        .join(", ");
    let suffix = if gaps.len() > 20 {
        format!(" ... and {} more", gaps.len() - 20)
    } else {
        String::new()
    };
    let _ = writeln!(output, "  {label}={} [{preview}{suffix}]", gaps.len());
}

#[cfg(test)]
mod tests {
    use super::super::{build_rdb_datagram, rdb::RDB_BLOCK_LEN, ProjectPoint};
    use super::*;
    use std::net::SocketAddrV4;

    fn catalog(points: &[u16]) -> ProjectCatalog {
        ProjectCatalog {
            project_name: "PowerOn".into(),
            wire_project_id: None,
            station: 2,
            station_name: "CS2".into(),
            fingerprint: "fingerprint-2".into(),
            parser_version: 1,
            data_directory: "Data01".into(),
            points: points
                .iter()
                .copied()
                .map(|packed_index| ProjectPoint {
                    station: 2,
                    packed_index,
                    info_id: 0x0120_0000 | u32::from(packed_index),
                    tag: format!("PT{packed_index:04X}"),
                    comment: None,
                    unit_id: None,
                    unit: None,
                    engineering_low: None,
                    engineering_high: None,
                    value_type: ProjectValueType::Float32,
                    value_type_code: 0,
                    module_address: Some(3),
                    channel: Some(1),
                    base_flags: 0,
                    mapping_confidence: "binary_verified",
                    raw_base: Vec::new(),
                    raw_info: None,
                    raw_dev: None,
                })
                .collect(),
        }
    }

    #[test]
    fn catalogue_identity_is_enforced_and_conflicting_ids_are_rejected() {
        let mut project = catalog(&[0]);
        project.wire_project_id = Some("0x0000000000001234".into());
        let criteria = CommissioningCriteria::new(
            vec![project.clone()],
            [],
            2,
            false,
            false,
            250,
            ParseOptions::default(),
        )
        .unwrap();
        assert_eq!(criteria.parse_options.expected_project_id, Some(0x1234));
        let options = ParseOptions {
            expected_project_id: Some(0x5678),
            ..ParseOptions::default()
        };
        assert!(CommissioningCriteria::new(
            vec![project.clone()],
            [],
            2,
            false,
            false,
            250,
            options
        )
        .is_err());
        let mut other = project.clone();
        other.station = 3;
        other.wire_project_id = Some("0x5678".into());
        assert!(CommissioningCriteria::new(
            vec![project.clone(), other],
            [],
            2,
            false,
            false,
            250,
            ParseOptions::default()
        )
        .is_err());
        project.wire_project_id = Some("invalid".into());
        assert!(CommissioningCriteria::new(
            vec![project],
            [],
            2,
            false,
            false,
            250,
            ParseOptions::default()
        )
        .is_err());
    }

    fn record(millis: i64, sender: &str, subtype: u8, packed_index: u16) -> CaptureRecord {
        let subtype2 = if subtype == super::super::rdb::SUBTYPE_CURRENT_VALUE {
            (packed_index >> 8) as u8
        } else {
            (packed_index >> 9) as u8
        };
        CaptureRecord {
            observed_millis: millis,
            sender: sender.parse::<SocketAddrV4>().unwrap(),
            datagram: build_rdb_datagram(
                super::super::frame::RDB_TYPE,
                subtype,
                subtype2,
                2,
                &vec![0; RDB_BLOCK_LEN],
            ),
        }
    }

    fn criteria(require_status: bool) -> CommissioningCriteria {
        CommissioningCriteria::new(
            vec![catalog(&[0x0123, 0x01A0])],
            [],
            2,
            require_status,
            require_status,
            250,
            ParseOptions::default(),
        )
        .unwrap()
    }

    #[test]
    fn passes_complete_repeated_current_and_required_status_coverage() {
        let records = vec![
            record(
                1_000,
                "192.0.2.10:46286",
                super::super::rdb::SUBTYPE_CURRENT_VALUE,
                0x0123,
            ),
            record(
                2_000,
                "192.0.2.10:46286",
                super::super::rdb::SUBTYPE_CURRENT_VALUE,
                0x0123,
            ),
            record(
                2_100,
                "192.0.2.10:46286",
                super::super::rdb::SUBTYPE_QUALITY_STATUS,
                0x0123,
            ),
            record(
                2_200,
                "192.0.2.10:46286",
                super::super::rdb::SUBTYPE_ALARM_STATUS,
                0x0123,
            ),
        ];
        let report = analyze_commissioning_capture(&records, &criteria(true), 5_000);
        assert_eq!(report.verdict, CommissioningVerdict::Pass);
        assert_eq!(report.stations[0].expected_current_seen, Some(2));
        assert_eq!(report.stations[0].expected_quality_seen, Some(2));
        assert_eq!(report.stations[0].expected_alarm_seen, Some(2));
        assert!(report.stations[0].missing_current.is_empty());
    }

    #[test]
    fn fails_when_an_engineering_current_block_is_missing() {
        let records = vec![
            record(
                1_000,
                "192.0.2.10:46286",
                super::super::rdb::SUBTYPE_CURRENT_VALUE,
                0x0123,
            ),
            record(
                2_000,
                "192.0.2.10:46286",
                super::super::rdb::SUBTYPE_CURRENT_VALUE,
                0x0123,
            ),
        ];
        let criteria = CommissioningCriteria::new(
            vec![catalog(&[0x0123, 0x2301])],
            [],
            2,
            false,
            false,
            250,
            ParseOptions::default(),
        )
        .unwrap();
        let report = analyze_commissioning_capture(&records, &criteria, 5_000);
        assert_eq!(report.verdict, CommissioningVerdict::Fail);
        assert_eq!(report.stations[0].missing_current.len(), 1);
        assert_eq!(report.stations[0].missing_current[0].packed_index, 0x2301);
    }

    #[test]
    fn exact_ab_duplicate_does_not_satisfy_repetition() {
        let first = record(
            1_000,
            "192.0.2.10:46286",
            super::super::rdb::SUBTYPE_CURRENT_VALUE,
            0x0123,
        );
        let mut duplicate = first.clone();
        duplicate.observed_millis = 1_010;
        duplicate.sender = "192.0.2.11:46286".parse().unwrap();
        let report = analyze_commissioning_capture(&[first, duplicate], &criteria(false), 5_000);
        assert_eq!(report.duplicate_datagrams, 1);
        assert_eq!(report.verdict, CommissioningVerdict::Fail);
        assert_eq!(report.stations[0].blocks[0].observations, 1);
    }

    #[test]
    fn invalid_crc_is_reported_as_a_warning_when_coverage_still_passes() {
        let mut invalid = record(
            500,
            "192.0.2.12:46286",
            super::super::rdb::SUBTYPE_CURRENT_VALUE,
            0x0123,
        );
        invalid.datagram[24] ^= 0x01;
        let records = vec![
            invalid,
            record(
                1_000,
                "192.0.2.10:46286",
                super::super::rdb::SUBTYPE_CURRENT_VALUE,
                0x0123,
            ),
            record(
                2_000,
                "192.0.2.10:46286",
                super::super::rdb::SUBTYPE_CURRENT_VALUE,
                0x0123,
            ),
        ];
        let report = analyze_commissioning_capture(&records, &criteria(false), 5_000);
        assert_eq!(report.verdict, CommissioningVerdict::PassWithWarnings);
        assert_eq!(report.invalid_frame_reasons.get("crc_mismatch"), Some(&1));
    }

    #[test]
    fn no_traffic_is_a_failure() {
        let report = analyze_commissioning_capture(&[], &criteria(false), 5_000);
        assert_eq!(report.verdict, CommissioningVerdict::Fail);
        assert_eq!(report.datagrams_received, 0);
    }
}
