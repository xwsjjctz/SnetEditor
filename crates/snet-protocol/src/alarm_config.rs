//! Per-point alarm configuration: `DataNN/rdb/alarm.db` (UWin 1.07a), read-only.
//!
//! The file is a plain (not BlackBox-encrypted) table with a CRC32 side file `alarm_c.db`:
//!
//! ```text
//! 0x00  72-byte header
//!         +0x00 u32 station index (0-based, the `DataNN` it belongs to)
//!         +0x04 u32 number of point records
//!         +0x08 u16 number of system-property records (appended after the point records)
//!         +0x0A u16 0
//!         +0x0C u64 project ID (low u32 first)
//!         +0x14 u8  1
//!         rest zero
//! 0x48  records of 40 bytes, one per point whose alarm is enabled (no record = alarm off):
//!         +0x00 u16 packed point index (`group << 12 | slot`), system records: item number
//!         +0x02 u16 0 (loaded into the runtime table, never read back by the alarm code)
//!         +0x04 u16 alarm mask
//!                     analog points: bit0 deviation, bit1 low (L), bit2 low-low (LL),
//!                                    bit3 high (H), bit4 high-high (HH)
//!                     switch points: bits 5..6 = 1 on (0x20), 2 off (0x40), 3 change (0x60)
//!         +0x06 u16 level: low two bits 0 一般, 1 较重, 2 严重, 3 紧急
//!         +0x08 u16 0 (loaded, never read by the alarm code)
//!         +0x0A u16 0 (not loaded)
//!         +0x0C f32 HH limit   +0x10 f32 H limit   +0x14 f32 L limit   +0x18 f32 LL limit
//!         +0x1C f32 deviation (变差) limit   +0x20 f32 deadband (死区)
//!         +0x24 u32 0 (not loaded)
//! ```
//!
//! Evidence (see local notes): the field map comes from comparing the records in
//! saved projects with the runtime point table they load into, and the bit meaning of the mask
//! and the limit order from the alarm evaluation behaviour seen in recorded messages.
//! Every record in the local projects belongs to a switch point (mask 0x20 数开 or 0x60 数变, level
//! 一般) and carries the tool's default limits (90/80/20/10, deviation 1, deadband 0), so analog
//! alarms have never been seen on disk: their bit meaning rests on the evaluation rules only.

use super::project::ProjectValueType;
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ALARM_DB_HEADER: usize = 72;
pub const ALARM_DB_RECORD: usize = 40;

pub const MASK_DEVIATION: u16 = 0x01;
pub const MASK_LOW: u16 = 0x02;
pub const MASK_LOW_LOW: u16 = 0x04;
pub const MASK_HIGH: u16 = 0x08;
pub const MASK_HIGH_HIGH: u16 = 0x10;
/// Bits 5..6: switch alarm type.
pub const MASK_SWITCH_SHIFT: u32 = 5;
pub const MASK_SWITCH: u16 = 0x60;

/// The tool's defaults for a new alarm record (`HH, H, L, LL, deviation, deadband`).
pub const DEFAULT_LIMITS: [f32; 6] = [90.0, 80.0, 20.0, 10.0, 1.0, 0.0];

/// 报警等级. Display order in the alarm list is emergency first.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize)]
pub enum AlarmLevel {
    /// 一般报警
    General = 0,
    /// 较重报警
    Important = 1,
    /// 严重报警
    Severe = 2,
    /// 紧急报警
    Emergency = 3,
}

impl AlarmLevel {
    pub fn from_code(code: u8) -> Self {
        match code & 3 {
            0 => Self::General,
            1 => Self::Important,
            2 => Self::Severe,
            _ => Self::Emergency,
        }
    }

    pub fn name_zh(self) -> &'static str {
        match self {
            Self::General => "一般",
            Self::Important => "较重",
            Self::Severe => "严重",
            Self::Emergency => "紧急",
        }
    }
}

/// 开关量报警类型 (mask bits 5..6).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
pub enum SwitchAlarmType {
    /// 数开报警: alarm while the value is 1.
    On,
    /// 数关报警: alarm while the value is 0.
    Off,
    /// 数变报警: alarm on every 0->1 / 1->0 change, recovers immediately.
    Change,
}

impl SwitchAlarmType {
    pub fn name_zh(self) -> &'static str {
        match self {
            Self::On => "数开",
            Self::Off => "数关",
            Self::Change => "数变",
        }
    }
}

/// Analog alarm settings. A limit is `Some` only when its enable bit is set.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AnalogAlarm {
    pub high_high: Option<f32>,
    pub high: Option<f32>,
    pub low: Option<f32>,
    pub low_low: Option<f32>,
    /// 变差限值: alarm when twice the change between two 500 ms scans exceeds it.
    pub deviation: Option<f32>,
    /// 死区限值, applied to the four level limits.
    pub deadband: f32,
}

impl AnalogAlarm {
    /// The help text requires `LL < L < H < HH` for the enabled limits.
    pub fn limits_ordered(&self) -> bool {
        let enabled: Vec<f32> = [self.low_low, self.low, self.high, self.high_high]
            .into_iter()
            .flatten()
            .collect();
        enabled.windows(2).all(|pair| pair[0] < pair[1])
    }

    pub fn enabled_count(&self) -> usize {
        [
            self.high_high,
            self.high,
            self.low,
            self.low_low,
            self.deviation,
        ]
        .iter()
        .filter(|limit| limit.is_some())
        .count()
    }
}

/// What the mask means once the point's value type is known.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub enum AlarmSettings {
    Analog(AnalogAlarm),
    /// `None` = no switch alarm type chosen (mask bits 5..6 are 0).
    Switch(Option<SwitchAlarmType>),
    /// String points carry no alarm semantics in the evaluation code.
    Other,
}

/// One 40-byte record of `alarm.db`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AlarmRecord {
    /// Packed point index, or the item number for a system-property record.
    pub index: u16,
    /// A record from the system-property part of the file (after the point records).
    pub system: bool,
    /// `+0x02`.
    pub reserved_02: u16,
    pub mask: u16,
    /// `+0x06`; only the low two bits are read ([`AlarmRecord::level`]).
    pub level_word: u16,
    /// `+0x08`.
    pub reserved_08: u16,
    /// `+0x0A`.
    pub reserved_0a: u16,
    pub high_high: f32,
    pub high: f32,
    pub low: f32,
    pub low_low: f32,
    pub deviation: f32,
    pub deadband: f32,
    /// `+0x24`.
    pub reserved_24: u32,
}

impl AlarmRecord {
    pub fn parse(chunk: &[u8; ALARM_DB_RECORD], system: bool) -> Self {
        let u16_at = |o: usize| u16::from_le_bytes([chunk[o], chunk[o + 1]]);
        let f32_at = |o: usize| f32::from_le_bytes(chunk[o..o + 4].try_into().expect("4 bytes"));
        Self {
            index: u16_at(0),
            system,
            reserved_02: u16_at(2),
            mask: u16_at(4),
            level_word: u16_at(6),
            reserved_08: u16_at(8),
            reserved_0a: u16_at(10),
            high_high: f32_at(12),
            high: f32_at(16),
            low: f32_at(20),
            low_low: f32_at(24),
            deviation: f32_at(28),
            deadband: f32_at(32),
            reserved_24: u32::from_le_bytes(chunk[36..40].try_into().expect("4 bytes")),
        }
    }

    pub fn to_bytes(&self) -> [u8; ALARM_DB_RECORD] {
        let mut out = [0u8; ALARM_DB_RECORD];
        out[0..2].copy_from_slice(&self.index.to_le_bytes());
        out[2..4].copy_from_slice(&self.reserved_02.to_le_bytes());
        out[4..6].copy_from_slice(&self.mask.to_le_bytes());
        out[6..8].copy_from_slice(&self.level_word.to_le_bytes());
        out[8..10].copy_from_slice(&self.reserved_08.to_le_bytes());
        out[10..12].copy_from_slice(&self.reserved_0a.to_le_bytes());
        for (at, value) in [
            (12, self.high_high),
            (16, self.high),
            (20, self.low),
            (24, self.low_low),
            (28, self.deviation),
            (32, self.deadband),
        ] {
            out[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        out[36..40].copy_from_slice(&self.reserved_24.to_le_bytes());
        out
    }

    pub fn level(&self) -> AlarmLevel {
        AlarmLevel::from_code(self.level_word as u8)
    }

    /// Mask bits 5..6; `None` when no switch alarm type is selected.
    pub fn switch_type(&self) -> Option<SwitchAlarmType> {
        match (self.mask & MASK_SWITCH) >> MASK_SWITCH_SHIFT {
            1 => Some(SwitchAlarmType::On),
            2 => Some(SwitchAlarmType::Off),
            3 => Some(SwitchAlarmType::Change),
            _ => None,
        }
    }

    pub fn analog(&self) -> AnalogAlarm {
        let pick = |bit: u16, value: f32| (self.mask & bit != 0).then_some(value);
        AnalogAlarm {
            high_high: pick(MASK_HIGH_HIGH, self.high_high),
            high: pick(MASK_HIGH, self.high),
            low: pick(MASK_LOW, self.low),
            low_low: pick(MASK_LOW_LOW, self.low_low),
            deviation: pick(MASK_DEVIATION, self.deviation),
            deadband: self.deadband,
        }
    }

    /// Interpret the mask for a point of the given value type.
    pub fn settings(&self, value_type: ProjectValueType) -> AlarmSettings {
        match value_type {
            ProjectValueType::Float32 => AlarmSettings::Analog(self.analog()),
            ProjectValueType::Int32 => AlarmSettings::Switch(self.switch_type()),
            _ => AlarmSettings::Other,
        }
    }

    /// Whether this record is exactly what the tool writes for a freshly enabled alarm
    /// (default limits, no limit enable bit for analog points, level 一般).
    pub fn is_tool_default(&self) -> bool {
        let limits = [
            self.high_high,
            self.high,
            self.low,
            self.low_low,
            self.deviation,
            self.deadband,
        ];
        limits == DEFAULT_LIMITS
            && self.mask & (MASK_DEVIATION | MASK_LOW | MASK_LOW_LOW | MASK_HIGH | MASK_HIGH_HIGH)
                == 0
            && self.level_word == 0
    }
}

/// The 72-byte header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct AlarmDbHeader {
    /// 0-based station (`DataNN` is `NN = station + 1`).
    pub station: u32,
    pub point_records: u32,
    pub system_records: u16,
    pub project_id: u64,
    /// `+0x14`, 1 in every sample.
    pub flag_14: u8,
}

/// A parsed `alarm.db`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AlarmDb {
    pub header: AlarmDbHeader,
    pub records: Vec<AlarmRecord>,
}

impl AlarmDb {
    /// Point records keyed by packed index (system records are skipped).
    pub fn by_index(&self) -> BTreeMap<u16, &AlarmRecord> {
        self.records
            .iter()
            .filter(|record| !record.system)
            .map(|record| (record.index, record))
            .collect()
    }
}

/// Parse a plain `alarm.db`. The file must be exactly header + records.
pub fn parse_alarm_db(bytes: &[u8]) -> Result<AlarmDb> {
    ensure!(
        bytes.len() >= ALARM_DB_HEADER,
        "alarm.db shorter than its {ALARM_DB_HEADER}-byte header"
    );
    let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().expect("4 bytes"));
    let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
    let header = AlarmDbHeader {
        station: u32_at(0),
        point_records: u32_at(4),
        system_records: u16_at(8),
        project_id: u64::from(u32_at(0x0C)) | (u64::from(u32_at(0x10)) << 32),
        flag_14: bytes[0x14],
    };
    let body = &bytes[ALARM_DB_HEADER..];
    if body.len() % ALARM_DB_RECORD != 0 {
        bail!(
            "alarm.db body of {} bytes is not a multiple of {ALARM_DB_RECORD}",
            body.len()
        );
    }
    let total = body.len() / ALARM_DB_RECORD;
    let declared = header.point_records as usize + usize::from(header.system_records);
    ensure!(
        total == declared,
        "alarm.db declares {declared} records ({} point + {} system) but holds {total}",
        header.point_records,
        header.system_records
    );
    let records = body
        .as_chunks::<ALARM_DB_RECORD>()
        .0
        .iter()
        .enumerate()
        .map(|(at, chunk)| AlarmRecord::parse(chunk, at >= header.point_records as usize))
        .collect();
    Ok(AlarmDb { header, records })
}

/// Read and parse `<project>/<DataNN>/rdb/alarm.db`. Read-only.
pub fn read_alarm_db(path: &std::path::Path) -> Result<AlarmDb> {
    use anyhow::Context;
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    parse_alarm_db(&bytes).with_context(|| format!("parsing {}", path.display()))
}

/// Build a plain `alarm.db` (header + records). Test and tooling helper; the CRC32 side file is
/// the caller's business.
pub fn build_alarm_db(header: &AlarmDbHeader, records: &[AlarmRecord]) -> Vec<u8> {
    let mut out = vec![0u8; ALARM_DB_HEADER];
    out[0..4].copy_from_slice(&header.station.to_le_bytes());
    out[4..8].copy_from_slice(&header.point_records.to_le_bytes());
    out[8..10].copy_from_slice(&header.system_records.to_le_bytes());
    out[0x0C..0x10].copy_from_slice(&(header.project_id as u32).to_le_bytes());
    out[0x10..0x14].copy_from_slice(&((header.project_id >> 32) as u32).to_le_bytes());
    out[0x14] = header.flag_14;
    for record in records {
        out.extend_from_slice(&record.to_bytes());
    }
    out
}

/// Value type of a `base.db` record from its flags word (`+2`): bits 6..7 of the low byte.
pub fn value_type_from_base_flags(flags: u16) -> ProjectValueType {
    match (flags as u8) >> 6 {
        0 => ProjectValueType::Float32,
        1 => ProjectValueType::Int32,
        _ => ProjectValueType::Unknown,
    }
}

// ---------------------------------------------------------------------------------------
// Editing: what the point dialog's alarm page writes
// ---------------------------------------------------------------------------------------

/// Alarm level in an edit request: `0..3`, or `general|important|severe|emergency`, or
/// 一般 / 较重 / 严重 / 紧急.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum LevelEdit {
    Code(u8),
    Name(String),
}

impl LevelEdit {
    pub fn parse(&self) -> Result<AlarmLevel> {
        match self {
            LevelEdit::Code(code) => {
                ensure!(*code <= 3, "alarm level {code}: use 0..3");
                Ok(AlarmLevel::from_code(*code))
            }
            LevelEdit::Name(name) => match name.trim().to_ascii_lowercase().as_str() {
                "general" | "一般" | "0" => Ok(AlarmLevel::General),
                "important" | "较重" | "1" => Ok(AlarmLevel::Important),
                "severe" | "严重" | "2" => Ok(AlarmLevel::Severe),
                "emergency" | "紧急" | "3" => Ok(AlarmLevel::Emergency),
                other => bail!("alarm level {other:?}: use general|important|severe|emergency (一般/较重/严重/紧急)"),
            },
        }
    }
}

/// One limit of an analog alarm in an edit request: a number switches the limit on at that
/// value; `false` switches it off (the stored number stays, like the dialog's greyed field).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum LimitEdit {
    Value(f32),
    Enabled(bool),
}

fn default_true() -> bool {
    true
}

/// A request to change one point's alarm. Mirrors the "报警信息" page of the point dialog
/// (as seen in saved projects; the field map is reconstructed from samples):
///
/// * `enabled: false` removes the alarm (no record in `alarm.db`).
/// * analog (float) points: `level`, `high_high` / `high` / `low` / `low_low` / `deviation`
///   (each a number = on at that value, `false` = off), `deadband`.
/// * switch (int) points: `level`, `switch` = `on` (数开) / `off` (数关) / `change` (数变).
///
/// Anything left out keeps its current value (a new record starts from the tool defaults
/// 90 / 80 / 20 / 10, deviation 1, deadband 0, no limit on).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AlarmEdit {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub level: Option<LevelEdit>,
    #[serde(default)]
    pub switch: Option<String>,
    #[serde(default)]
    pub high_high: Option<LimitEdit>,
    #[serde(default)]
    pub high: Option<LimitEdit>,
    #[serde(default)]
    pub low: Option<LimitEdit>,
    #[serde(default)]
    pub low_low: Option<LimitEdit>,
    #[serde(default)]
    pub deviation: Option<LimitEdit>,
    #[serde(default)]
    pub deadband: Option<f32>,
}

impl Default for AlarmEdit {
    fn default() -> Self {
        Self {
            enabled: true,
            level: None,
            switch: None,
            high_high: None,
            high: None,
            low: None,
            low_low: None,
            deviation: None,
            deadband: None,
        }
    }
}

fn parse_switch(text: &str) -> Result<SwitchAlarmType> {
    match text.trim().to_ascii_lowercase().as_str() {
        "on" | "数开" => Ok(SwitchAlarmType::On),
        "off" | "数关" => Ok(SwitchAlarmType::Off),
        "change" | "数变" => Ok(SwitchAlarmType::Change),
        other => bail!("switch alarm type {other:?}: use on|off|change (数开/数关/数变)"),
    }
}

fn switch_bits(kind: SwitchAlarmType) -> u16 {
    match kind {
        SwitchAlarmType::On => 0x20,
        SwitchAlarmType::Off => 0x40,
        SwitchAlarmType::Change => 0x60,
    }
}

/// The record the tool writes for a freshly enabled alarm: default limits, nothing switched on,
/// level 一般. (A new switch point gets the switch type the tool preselects, 数变 = 0x60.)
pub fn default_alarm_record(index: u16, value_type: ProjectValueType) -> AlarmRecord {
    AlarmRecord {
        index,
        system: false,
        reserved_02: 0,
        mask: if value_type == ProjectValueType::Int32 {
            0x60
        } else {
            0
        },
        level_word: 0,
        reserved_08: 0,
        reserved_0a: 0,
        high_high: DEFAULT_LIMITS[0],
        high: DEFAULT_LIMITS[1],
        low: DEFAULT_LIMITS[2],
        low_low: DEFAULT_LIMITS[3],
        deviation: DEFAULT_LIMITS[4],
        deadband: DEFAULT_LIMITS[5],
        reserved_24: 0,
    }
}

/// The checks the dialog makes before it accepts an analog alarm: the
/// limits that are on must satisfy HH > H > L > LL and an enabled deviation must be positive.
pub fn check_analog_alarm(record: &AlarmRecord) -> Result<()> {
    let analog = record.analog();
    for (name, value) in [
        ("high_high", record.high_high),
        ("high", record.high),
        ("low", record.low),
        ("low_low", record.low_low),
        ("deviation", record.deviation),
        ("deadband", record.deadband),
    ] {
        ensure!(value.is_finite(), "alarm {name} is not a finite number");
    }
    ensure!(
        analog.deviation.is_none_or(|v| v > 0.0),
        "alarm deviation limit must be positive"
    );
    ensure!(
        analog.deadband >= 0.0,
        "alarm deadband must not be negative"
    );
    ensure!(
        analog.limits_ordered(),
        "alarm limits must satisfy HH > H > L > LL for the ones that are on"
    );
    Ok(())
}

/// Apply `edit` to a point's alarm. `old` is its current record (`None` = alarm off). Returns
/// the record to store, or `None` when the alarm ends up off. Strings carry no alarm.
pub fn apply_alarm_edit(
    index: u16,
    value_type: ProjectValueType,
    old: Option<&AlarmRecord>,
    edit: &AlarmEdit,
) -> Result<Option<AlarmRecord>> {
    ensure!(
        matches!(
            value_type,
            ProjectValueType::Float32 | ProjectValueType::Int32
        ),
        "only analog (float) and switch (int) points carry an alarm"
    );
    let limits = [
        edit.high_high,
        edit.high,
        edit.low,
        edit.low_low,
        edit.deviation,
    ];
    if !edit.enabled {
        ensure!(
            edit.level.is_none()
                && edit.switch.is_none()
                && edit.deadband.is_none()
                && limits.iter().all(Option::is_none),
            "enabled: false removes the alarm; do not combine it with other alarm settings"
        );
        return Ok(None);
    }
    let mut record = match old {
        Some(old) => *old,
        None => default_alarm_record(index, value_type),
    };
    record.index = index;
    record.system = false;
    if let Some(level) = &edit.level {
        record.level_word = (record.level_word & !3) | level.parse()? as u16;
    }
    match value_type {
        ProjectValueType::Float32 => {
            ensure!(
                edit.switch.is_none(),
                "switch alarm types belong to switch (int) points"
            );
            for (limit, bit, slot) in [
                (edit.high_high, MASK_HIGH_HIGH, &mut record.high_high),
                (edit.high, MASK_HIGH, &mut record.high),
                (edit.low, MASK_LOW, &mut record.low),
                (edit.low_low, MASK_LOW_LOW, &mut record.low_low),
                (edit.deviation, MASK_DEVIATION, &mut record.deviation),
            ] {
                match limit {
                    None => {}
                    Some(LimitEdit::Value(value)) => {
                        *slot = value;
                        record.mask |= bit;
                    }
                    Some(LimitEdit::Enabled(false)) => record.mask &= !bit,
                    Some(LimitEdit::Enabled(true)) => {
                        bail!("give the limit a value (a number) to switch it on")
                    }
                }
            }
            if let Some(deadband) = edit.deadband {
                record.deadband = deadband;
            }
            // Bits 5..6 mean something else on switch points; analog records never carry them.
            record.mask &= !MASK_SWITCH;
            check_analog_alarm(&record)?;
        }
        ProjectValueType::Int32 => {
            ensure!(
                limits.iter().all(Option::is_none) && edit.deadband.is_none(),
                "limits and deadband belong to analog (float) points; switch points take `switch`"
            );
            if let Some(text) = &edit.switch {
                record.mask = switch_bits(parse_switch(text)?);
            }
        }
        _ => unreachable!("checked above"),
    }
    Ok(Some(record))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(index: u16, mask: u16, level: u16, limits: [f32; 6]) -> AlarmRecord {
        AlarmRecord {
            index,
            system: false,
            reserved_02: 0,
            mask,
            level_word: level,
            reserved_08: 0,
            reserved_0a: 0,
            high_high: limits[0],
            high: limits[1],
            low: limits[2],
            low_low: limits[3],
            deviation: limits[4],
            deadband: limits[5],
            reserved_24: 0,
        }
    }

    fn header(points: u32, system: u16) -> AlarmDbHeader {
        AlarmDbHeader {
            station: 0,
            point_records: points,
            system_records: system,
            project_id: 0x0123_4567_89AB_CDEF,
            flag_14: 1,
        }
    }

    #[test]
    fn roundtrips_a_synthetic_file() {
        let records = vec![
            record(0x0010, 0x20, 0, DEFAULT_LIMITS),
            record(0x1005, 0x1A, 2, [95.0, 85.0, 15.0, 5.0, 2.5, 1.0]),
        ];
        let bytes = build_alarm_db(&header(2, 0), &records);
        assert_eq!(bytes.len(), ALARM_DB_HEADER + 2 * ALARM_DB_RECORD);
        let parsed = parse_alarm_db(&bytes).unwrap();
        assert_eq!(parsed.header, header(2, 0));
        assert_eq!(parsed.records, records);
        assert_eq!(parsed.by_index().len(), 2);
    }

    #[test]
    fn analog_mask_enables_individual_limits() {
        // HH + L + LL on, H + deviation off.
        let r = record(1, 0x10 | 0x02 | 0x04, 3, [90.0, 80.0, 20.0, 10.0, 1.0, 0.5]);
        let analog = r.analog();
        assert_eq!(analog.high_high, Some(90.0));
        assert_eq!(analog.high, None);
        assert_eq!(analog.low, Some(20.0));
        assert_eq!(analog.low_low, Some(10.0));
        assert_eq!(analog.deviation, None);
        assert_eq!(analog.deadband, 0.5);
        assert_eq!(analog.enabled_count(), 3);
        assert!(analog.limits_ordered());
        assert_eq!(r.level(), AlarmLevel::Emergency);
    }

    #[test]
    fn unordered_limits_are_flagged() {
        let r = record(1, 0x08 | 0x10, 0, [50.0, 80.0, 20.0, 10.0, 1.0, 0.0]);
        assert!(!r.analog().limits_ordered());
    }

    #[test]
    fn switch_type_lives_in_mask_bits_5_and_6() {
        let kinds: Vec<_> = [0x00u16, 0x20, 0x40, 0x60]
            .into_iter()
            .map(|mask| record(1, mask, 1, DEFAULT_LIMITS).switch_type())
            .collect();
        assert_eq!(
            kinds,
            vec![
                None,
                Some(SwitchAlarmType::On),
                Some(SwitchAlarmType::Off),
                Some(SwitchAlarmType::Change)
            ]
        );
        assert_eq!(
            record(1, 0x40, 1, DEFAULT_LIMITS).settings(ProjectValueType::Int32),
            AlarmSettings::Switch(Some(SwitchAlarmType::Off))
        );
        assert!(matches!(
            record(1, 0x20, 1, DEFAULT_LIMITS).settings(ProjectValueType::Float32),
            AlarmSettings::Analog(_)
        ));
        assert_eq!(
            record(1, 0x20, 1, DEFAULT_LIMITS).settings(ProjectValueType::Unknown),
            AlarmSettings::Other
        );
    }

    #[test]
    fn tool_default_record_has_no_limit_enabled() {
        let default = record(7, 0x20, 0, DEFAULT_LIMITS);
        assert!(default.is_tool_default());
        assert_eq!(default.analog().enabled_count(), 0);
        assert!(!record(7, 0x28, 0, DEFAULT_LIMITS).is_tool_default());
        assert!(!record(7, 0x20, 1, DEFAULT_LIMITS).is_tool_default());
    }

    #[test]
    fn level_uses_only_the_low_two_bits() {
        assert_eq!(AlarmLevel::from_code(0), AlarmLevel::General);
        assert_eq!(AlarmLevel::from_code(1), AlarmLevel::Important);
        assert_eq!(AlarmLevel::from_code(2), AlarmLevel::Severe);
        assert_eq!(AlarmLevel::from_code(7), AlarmLevel::Emergency);
        assert!(AlarmLevel::Emergency > AlarmLevel::General);
    }

    #[test]
    fn system_records_follow_the_point_records() {
        let mut sys = record(3, 0x20, 0, DEFAULT_LIMITS);
        sys.system = true;
        let records = vec![record(0x0010, 0x20, 0, DEFAULT_LIMITS), sys];
        let bytes = build_alarm_db(&header(1, 1), &records);
        let parsed = parse_alarm_db(&bytes).unwrap();
        assert!(!parsed.records[0].system);
        assert!(parsed.records[1].system);
        assert_eq!(parsed.by_index().len(), 1);
    }

    #[test]
    fn rejects_malformed_files() {
        assert!(parse_alarm_db(&[0u8; 10]).is_err());
        let mut bytes = build_alarm_db(&header(1, 0), &[record(1, 0, 0, DEFAULT_LIMITS)]);
        bytes.push(0);
        assert!(parse_alarm_db(&bytes).is_err());
        // Header declares two records, body holds one.
        let bytes = build_alarm_db(&header(2, 0), &[record(1, 0, 0, DEFAULT_LIMITS)]);
        assert!(parse_alarm_db(&bytes).is_err());
    }

    #[test]
    fn base_flags_give_the_value_type() {
        assert_eq!(
            value_type_from_base_flags(0x0120),
            ProjectValueType::Float32
        );
        assert_eq!(value_type_from_base_flags(0x0160), ProjectValueType::Int32);
        assert_eq!(
            value_type_from_base_flags(0x01A0),
            ProjectValueType::Unknown
        );
    }

    fn edit_json(text: &str) -> AlarmEdit {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn analog_edit_builds_the_record_the_dialog_would() {
        // The reference save asked of the vendor tool: HH 95, H 85, L 15, LL 5, deadband 2, 严重.
        let edit = edit_json(
            r#"{"level":"严重","high_high":95,"high":85,"low":15,"low_low":5,"deadband":2}"#,
        );
        let record = apply_alarm_edit(9, ProjectValueType::Float32, None, &edit)
            .unwrap()
            .unwrap();
        assert_eq!(record.index, 9);
        assert_eq!(record.mask, 0x1E);
        assert_eq!(record.level_word, 2);
        assert_eq!(
            [record.high_high, record.high, record.low, record.low_low],
            [95.0, 85.0, 15.0, 5.0]
        );
        assert_eq!((record.deviation, record.deadband), (1.0, 2.0));
        assert_eq!(
            &record.to_bytes()[2..4],
            &[0, 0],
            "reserved words stay zero"
        );
    }

    #[test]
    fn analog_edit_keeps_what_is_not_mentioned_and_can_switch_limits_off() {
        let old = record(4, 0x1E, 2, [95.0, 85.0, 15.0, 5.0, 3.0, 2.0]);
        let edit = edit_json(r#"{"high": false, "deviation": 4.5}"#);
        let new = apply_alarm_edit(4, ProjectValueType::Float32, Some(&old), &edit)
            .unwrap()
            .unwrap();
        assert_eq!(new.mask, 0x1E & !MASK_HIGH | MASK_DEVIATION);
        assert_eq!(new.high, 85.0, "the stored number stays");
        assert_eq!(new.deviation, 4.5);
        assert_eq!(new.level_word, 2);
        // Level change touches only the low two bits.
        let mut old = old;
        old.level_word = 0x0104;
        let new = apply_alarm_edit(
            4,
            ProjectValueType::Float32,
            Some(&old),
            &edit_json(r#"{"level":3}"#),
        )
        .unwrap()
        .unwrap();
        assert_eq!(new.level_word, 0x0107);
    }

    #[test]
    fn switch_edit_and_removal() {
        let on = apply_alarm_edit(
            1,
            ProjectValueType::Int32,
            None,
            &edit_json(r#"{"switch":"off"}"#),
        )
        .unwrap()
        .unwrap();
        assert_eq!(on.mask, 0x40);
        let default = apply_alarm_edit(1, ProjectValueType::Int32, None, &AlarmEdit::default())
            .unwrap()
            .unwrap();
        assert_eq!(default.mask, 0x60, "the tool's preselected type");
        assert!(default.is_tool_default() || default.mask == 0x60);
        let removed = apply_alarm_edit(
            1,
            ProjectValueType::Int32,
            Some(&default),
            &edit_json(r#"{"enabled":false}"#),
        )
        .unwrap();
        assert!(removed.is_none());
    }

    #[test]
    fn invalid_alarm_edits_are_refused() {
        let float =
            |text: &str| apply_alarm_edit(1, ProjectValueType::Float32, None, &edit_json(text));
        let int = |text: &str| apply_alarm_edit(1, ProjectValueType::Int32, None, &edit_json(text));
        assert!(
            float(r#"{"high":10,"high_high":5}"#).is_err(),
            "HH must exceed H"
        );
        assert!(
            float(r#"{"low":10,"low_low":10}"#).is_err(),
            "strictly ordered"
        );
        assert!(
            float(r#"{"deviation":0}"#).is_err(),
            "deviation must be positive"
        );
        assert!(float(r#"{"high":true}"#).is_err(), "a limit needs a value");
        assert!(float(r#"{"switch":"on"}"#).is_err());
        assert!(float(r#"{"enabled":false,"level":1}"#).is_err());
        assert!(int(r#"{"high":1}"#).is_err());
        assert!(int(r#"{"deadband":1}"#).is_err());
        assert!(int(r#"{"switch":"sometimes"}"#).is_err());
        assert!(float(r#"{"level":"loud"}"#).is_err());
        assert!(float(r#"{"level":4}"#).is_err());
        assert!(
            apply_alarm_edit(1, ProjectValueType::Unknown, None, &AlarmEdit::default()).is_err()
        );
        // Limits that are off do not take part in the ordering check.
        assert!(
            serde_json::from_str::<AlarmEdit>(r#"{"high":10,"high_low":0}"#).is_err(),
            "unknown field"
        );
        assert!(float(r#"{"high_high":50,"low":60,"low_low":10}"#).is_err());
        assert!(float(r#"{"high_high":50,"low":10,"low_low":5}"#).is_ok());
    }
}
