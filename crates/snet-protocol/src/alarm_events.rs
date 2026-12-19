//! Alarm / event wire and file formats of the UWin 1.07a operator station.
//!
//! Everything here is **file-format and message analysis** of the UWin 1.07a operator station
//! (local notes) checked against the
//! one local `AM_0.dat`. No controller or station was spoken to, so the SNet frames below have
//! never been seen on the wire: treat the *offsets* as read from the saved files and the *semantics*
//! of fields marked "tentative" as hypotheses.
//!
//! ```text
//! SNet message type 2, subtype 35     per-point alarm status words (AS)       -> crate::rdb
//! SNet message type 8, subtype 1      one 74-byte alarm event between operator stations
//! SNet message type 8, subtype 3      current-alarm snapshot entries (156 bytes each)
//! SNet message type 0x14, subtype 1/2 controller alarm / system-event ring buffers
//! SNet message type 7, subtype 0..16  SOE snapshot (160-byte head + 16 x 1 KiB), 17 datagrams
//! Event/3/AM_<n>.dat                  alarm history, container of `events::EventFile`, 128 B
//! Event/<n>/SE_<n>.dat                SOE history, 64 B records (only partly decoded)
//! ```

use super::events::EventFile;
use super::picture_project::decode_gbk;
use anyhow::{ensure, Result};
use serde::Serialize;

/// SNet message type of operator-station to operator-station alarm events.
pub const PEER_EVENT_TYPE: u8 = 8;
/// Subtype 1 payload: one [`AlarmEvent`].
pub const PEER_EVENT_SUBTYPE: u8 = 1;
/// Subtype 3 payload: `n * 156` bytes of [`CurAlarmEntry`].
pub const PEER_SNAPSHOT_SUBTYPE: u8 = 3;
/// SNet message type of controller-originated alarm / system events.
pub const CTL_EVENT_TYPE: u8 = 0x14;
/// SNet message type of the SOE snapshot.
pub const SOE_TYPE: u8 = 7;

pub const ALARM_EVENT_LEN: usize = 0x4A;
pub const CUR_ALARM_ENTRY_LEN: usize = 0x9C;
pub const CTL_RECORD_LEN: usize = 0x18;
pub const CTL_HEADER_LEN: usize = 0x20;
pub const AM_RECORD_LEN: usize = 0x80;
pub const SE_RECORD_LEN: usize = 0x40;

// ---------------------------------------------------------------------------------------
// Alarm kind and the status word
// ---------------------------------------------------------------------------------------

/// 报警类型. The numbers are the vendor's alarm kind codes; they also pick the icon of help
/// table 7-4.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
pub enum AlarmKind {
    /// 变差报警
    Deviation,
    /// 低低报警
    LowLow,
    /// 低限报警
    Low,
    /// 高限报警
    High,
    /// 高高报警
    HighHigh,
    /// 数开报警
    SwitchOn,
    /// 数关报警
    SwitchOff,
    /// 数变报警
    SwitchChange,
    /// 超下限报警 (quality: input below its range)
    BelowRange,
    /// 超上限报警
    AboveRange,
    /// 超限报警
    OutOfRange,
}

impl AlarmKind {
    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Self::Deviation,
            2 => Self::LowLow,
            3 => Self::Low,
            4 => Self::High,
            5 => Self::HighHigh,
            6 => Self::SwitchOn,
            7 => Self::SwitchOff,
            8 => Self::SwitchChange,
            9 => Self::BelowRange,
            10 => Self::AboveRange,
            11 => Self::OutOfRange,
            _ => return None,
        })
    }

    pub fn code(self) -> u8 {
        match self {
            Self::Deviation => 1,
            Self::LowLow => 2,
            Self::Low => 3,
            Self::High => 4,
            Self::HighHigh => 5,
            Self::SwitchOn => 6,
            Self::SwitchOff => 7,
            Self::SwitchChange => 8,
            Self::BelowRange => 9,
            Self::AboveRange => 10,
            Self::OutOfRange => 11,
        }
    }

    pub fn name_zh(self) -> &'static str {
        match self {
            Self::Deviation => "变差报警",
            Self::LowLow => "低低报警",
            Self::Low => "低限报警",
            Self::High => "高限报警",
            Self::HighHigh => "高高报警",
            Self::SwitchOn => "数开报警",
            Self::SwitchOff => "数关报警",
            Self::SwitchChange => "数变报警",
            Self::BelowRange => "超下限报警",
            Self::AboveRange => "超上限报警",
            Self::OutOfRange => "超限报警",
        }
    }
}

/// The per-point alarm status word ("AS", SNet type 2 subtype 35, block offset 0x6000).
///
/// Only the low byte is used; both the controller path and the operator
/// station's own limit check produce:
///
/// ```text
/// 0x01 deviation   0x02 LL   0x04 L   0x08 H   0x10 HH      (analog points)
/// 0x20 switch on   0x40 switch off    0x60 switch change     (switch points, both bits = change)
/// ```
///
/// The high byte is zero in every observed operator-side record; whether the controller ever
/// sets it is unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
pub struct AlarmStatus(pub u16);

impl AlarmStatus {
    pub fn is_alarming(self) -> bool {
        self.0 & 0xFF != 0
    }

    /// Alarm kinds currently active in this word, in the order of the kind codes.
    pub fn active_kinds(self) -> Vec<AlarmKind> {
        let low = self.0 as u8;
        let mut kinds = Vec::new();
        for (bit, kind) in [
            (0x01, AlarmKind::Deviation),
            (0x02, AlarmKind::LowLow),
            (0x04, AlarmKind::Low),
            (0x08, AlarmKind::High),
            (0x10, AlarmKind::HighHigh),
        ] {
            if low & bit != 0 {
                kinds.push(kind);
            }
        }
        match low & 0x60 {
            0x20 => kinds.push(AlarmKind::SwitchOn),
            0x40 => kinds.push(AlarmKind::SwitchOff),
            0x60 => kinds.push(AlarmKind::SwitchChange),
            _ => {}
        }
        kinds
    }

    /// Bits outside the documented low byte.
    pub fn unknown_bits(self) -> u16 {
        self.0 & 0xFF00
    }
}

// ---------------------------------------------------------------------------------------
// The 74-byte event record
// ---------------------------------------------------------------------------------------

/// What the 74-byte record at `+0x24` says happened. Codes are the values seen in recorded
/// events; the "peer" variants are what a receiving station maps the sender's code to
/// (6->7, 0xC->0xD, 0x10->0x11, 0x13->0x14).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
pub enum AlarmAction {
    /// 1 alarm occurred.
    Occur,
    /// 3 alarm of one kind returned (recovered).
    Return,
    /// 4 every alarm of the point returned (also: controller/station offline).
    ReturnAll,
    /// 5 return reported by the controller ring buffer.
    ControllerReturn,
    /// 6 acknowledge one alarm (确认).
    Acknowledge,
    /// 7 the same, as received from another station.
    AcknowledgePeer,
    /// 8 acknowledge every alarm of the point.
    AcknowledgeAll,
    /// 9 returned because the point's information was deleted.
    ReturnDeletedInfo,
    /// 0xA acknowledge several points at once (批量确认).
    AcknowledgeMulti,
    /// 0xB returned because the station was deleted.
    ReturnDeletedStation,
    /// 0xC reset / archive one alarm (复位/归档).
    Reset,
    /// 0xD the same, from another station.
    ResetPeer,
    /// 0xE reset every alarm of the point.
    ResetAll,
    /// 0xF reset several points at once.
    ResetMulti,
    /// 0x10 shelve one alarm (搁置).
    Shelve,
    /// 0x11 the same, from another station.
    ShelvePeer,
    /// 0x12 shelve every alarm of the point.
    ShelveAll,
    /// 0x13 cancel a shelve.
    ShelveRecover,
    /// 0x14 the same, from another station.
    ShelveRecoverPeer,
    /// 0x15 cancel the shelve of every alarm of the point.
    ShelveRecoverAll,
    /// 0x16 alarm cutoff (报警切除, `dsupr.db`).
    Suppress,
    /// 0x17 cutoff restored.
    SuppressRecover,
    /// 0x18 out of service (`oosrv.db`).
    OutOfService,
    /// 0x19 back in service.
    OutOfServiceRecover,
    /// 0x1A a lower alarm hidden because a higher one of the same point is active
    /// (H hidden by HH, L by LL). Local only.
    Hide,
    /// 0x1B hidden alarm shown again. Local only.
    HideRecover,
}

impl AlarmAction {
    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Self::Occur,
            3 => Self::Return,
            4 => Self::ReturnAll,
            5 => Self::ControllerReturn,
            6 => Self::Acknowledge,
            7 => Self::AcknowledgePeer,
            8 => Self::AcknowledgeAll,
            9 => Self::ReturnDeletedInfo,
            0xA => Self::AcknowledgeMulti,
            0xB => Self::ReturnDeletedStation,
            0xC => Self::Reset,
            0xD => Self::ResetPeer,
            0xE => Self::ResetAll,
            0xF => Self::ResetMulti,
            0x10 => Self::Shelve,
            0x11 => Self::ShelvePeer,
            0x12 => Self::ShelveAll,
            0x13 => Self::ShelveRecover,
            0x14 => Self::ShelveRecoverPeer,
            0x15 => Self::ShelveRecoverAll,
            0x16 => Self::Suppress,
            0x17 => Self::SuppressRecover,
            0x18 => Self::OutOfService,
            0x19 => Self::OutOfServiceRecover,
            0x1A => Self::Hide,
            0x1B => Self::HideRecover,
            _ => return None,
        })
    }

    /// Whether this model treats the action as shared between operator stations.
    /// Occurrence and return follow the status data. Hide is local.
    pub fn sent_to_peers(self) -> bool {
        matches!(
            self,
            Self::Acknowledge
                | Self::AcknowledgeAll
                | Self::AcknowledgeMulti
                | Self::Reset
                | Self::ResetAll
                | Self::ResetMulti
                | Self::Shelve
                | Self::ShelveAll
                | Self::ShelveRecover
                | Self::ShelveRecoverAll
                | Self::Suppress
                | Self::SuppressRecover
                | Self::OutOfService
                | Self::OutOfServiceRecover
        )
    }
}

/// Item ID as the alarm code carries it: `kind << 22 | station << 16 | packed_index`
/// (from comparing sample records). Kind 0 is a record point.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
pub struct ItemId(pub u32);

impl ItemId {
    pub const NONE: Self = Self(0xFFFF_FFFF);

    pub fn from_point(station: u8, packed_index: u16) -> Self {
        Self((u32::from(station & 0x3F) << 16) | u32::from(packed_index))
    }

    pub fn kind(self) -> u8 {
        ((self.0 >> 22) & 0x3F) as u8
    }

    pub fn station(self) -> u8 {
        ((self.0 >> 16) & 0x3F) as u8
    }

    pub fn packed_index(self) -> u16 {
        self.0 as u16
    }

    pub fn is_none(self) -> bool {
        self == Self::NONE
    }
}

/// The 74-byte (0x4A) alarm event: the unit the station queues and multicasts between
/// operator stations (type 8, subtype 1, BlackBox-wrapped like every payload frame).
///
/// Fields marked "tentative" are inferred from which record fields vary and how, not from a
/// fully captured sample.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AlarmEvent {
    pub item: ItemId,
    /// Point tag, GBK, zero padded to 32 bytes.
    pub tag: String,
    /// `+0x24`; see [`AlarmAction::from_code`]. Raw code kept for unknown values.
    pub action_code: u8,
    /// `+0x25`; alarm kind code, 0xFF when the action covers every kind.
    pub kind_code: u8,
    /// `+0x26`; SNet address of the originating station (`third << 8 | fourth`), 0xFFFF unset.
    pub source_node: u16,
    /// `+0x28` / `+0x29`, zero in every observed record.
    pub byte_28: u8,
    pub byte_29: u8,
    /// `+0x2A`; milliseconds of the event time.
    pub millis: u16,
    /// `+0x2C`; shelve parameter (tentative).
    pub word_2c: u16,
    /// `+0x2E`; alarm level 0..3.
    pub level: u8,
    /// `+0x2F`; high byte of the point's `base.db` flags (record class).
    pub class: u8,
    /// `+0x30`; user number for acknowledge / reset / shelve (tentative).
    pub user: u8,
    pub byte_31: u8,
    /// `+0x32`; Unix seconds.
    pub time: u32,
    /// `+0x36`; shelve parameter (tentative).
    pub dword_36: u32,
    /// `+0x3A`; the limit that was crossed (f32 bits).
    pub limit_bits: u32,
    /// `+0x3E`; the value at the event (f32 bits for analog points).
    pub value_bits: u32,
    /// `+0x42` / `+0x46`; 64-bit feature (特征量 / safety zone) mask of the point, used to
    /// decide which operators may see or act on the alarm.
    pub zone: u64,
}

impl AlarmEvent {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == ALARM_EVENT_LEN,
            "alarm event must be {ALARM_EVENT_LEN} bytes, got {}",
            bytes.len()
        );
        let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().expect("4 bytes"));
        let tag_end = bytes[4..0x24].iter().position(|&b| b == 0).unwrap_or(32);
        Ok(Self {
            item: ItemId(u32_at(0)),
            tag: decode_gbk(&bytes[4..4 + tag_end]),
            action_code: bytes[0x24],
            kind_code: bytes[0x25],
            source_node: u16_at(0x26),
            byte_28: bytes[0x28],
            byte_29: bytes[0x29],
            millis: u16_at(0x2A),
            word_2c: u16_at(0x2C),
            level: bytes[0x2E],
            class: bytes[0x2F],
            user: bytes[0x30],
            byte_31: bytes[0x31],
            time: u32_at(0x32),
            dword_36: u32_at(0x36),
            limit_bits: u32_at(0x3A),
            value_bits: u32_at(0x3E),
            zone: u64::from(u32_at(0x42)) | (u64::from(u32_at(0x46)) << 32),
        })
    }

    pub fn action(&self) -> Option<AlarmAction> {
        AlarmAction::from_code(self.action_code)
    }

    pub fn kind(&self) -> Option<AlarmKind> {
        AlarmKind::from_code(self.kind_code)
    }

    pub fn limit(&self) -> f32 {
        f32::from_bits(self.limit_bits)
    }

    pub fn value(&self) -> f32 {
        f32::from_bits(self.value_bits)
    }

    /// Encode a tag of at most 32 GBK bytes; used by tests and by tools that need to build the
    /// frame. Fails when the tag does not fit.
    pub fn to_bytes(&self) -> Result<[u8; ALARM_EVENT_LEN]> {
        let (tag, _, _) = encoding_rs::GBK.encode(&self.tag);
        ensure!(tag.len() <= 32, "tag {:?} longer than 32 bytes", self.tag);
        let mut out = [0u8; ALARM_EVENT_LEN];
        out[0..4].copy_from_slice(&self.item.0.to_le_bytes());
        out[4..4 + tag.len()].copy_from_slice(&tag);
        out[0x24] = self.action_code;
        out[0x25] = self.kind_code;
        out[0x26..0x28].copy_from_slice(&self.source_node.to_le_bytes());
        out[0x28] = self.byte_28;
        out[0x29] = self.byte_29;
        out[0x2A..0x2C].copy_from_slice(&self.millis.to_le_bytes());
        out[0x2C..0x2E].copy_from_slice(&self.word_2c.to_le_bytes());
        out[0x2E] = self.level;
        out[0x2F] = self.class;
        out[0x30] = self.user;
        out[0x31] = self.byte_31;
        out[0x32..0x36].copy_from_slice(&self.time.to_le_bytes());
        out[0x36..0x3A].copy_from_slice(&self.dword_36.to_le_bytes());
        out[0x3A..0x3E].copy_from_slice(&self.limit_bits.to_le_bytes());
        out[0x3E..0x42].copy_from_slice(&self.value_bits.to_le_bytes());
        out[0x42..0x46].copy_from_slice(&(self.zone as u32).to_le_bytes());
        out[0x46..0x4A].copy_from_slice(&((self.zone >> 32) as u32).to_le_bytes());
        Ok(out)
    }
}

/// One entry of a type 8 subtype 3 snapshot (156 bytes): the current-alarm table row
/// of one point, sent to a station that asked with subtype 4.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CurAlarmEntry {
    /// Table group (tentative: the 4096-point group / station group).
    pub group: u16,
    /// Row inside the group.
    pub slot: u16,
    /// The 152-byte row, layout not decoded.
    pub row: Vec<u8>,
}

pub fn parse_cur_alarm_snapshot(payload: &[u8]) -> Result<Vec<CurAlarmEntry>> {
    ensure!(
        payload.len() % CUR_ALARM_ENTRY_LEN == 0,
        "snapshot payload of {} bytes is not a multiple of {CUR_ALARM_ENTRY_LEN}",
        payload.len()
    );
    Ok(payload
        .chunks_exact(CUR_ALARM_ENTRY_LEN)
        .map(|entry| CurAlarmEntry {
            group: u16::from_le_bytes([entry[0], entry[1]]),
            slot: u16::from_le_bytes([entry[2], entry[3]]),
            row: entry[4..].to_vec(),
        })
        .collect())
}

// ---------------------------------------------------------------------------------------
// Controller event ring buffers (type 0x14)
// ---------------------------------------------------------------------------------------

/// Which ring a 24-byte entry / data packet belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
pub enum CtlRing {
    /// 1: alarm events (the controller evaluated the alarm itself).
    Alarm,
    /// 8: system events, stored by the station as `SY_<n>.dat` (see `events::SysEvent`).
    System,
}

impl CtlRing {
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Alarm),
            8 => Some(Self::System),
            _ => None,
        }
    }
}

/// Subtype 1: the controller announces, per ring, how far it has written.
/// Entry layout read from the subtype 1 payload (all fields tentative except the offsets).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CtlRingStatus {
    pub ring: Option<CtlRing>,
    pub ring_code: u8,
    /// `+2`; compared for equality with the last one seen; a change discards the pending state
    /// (tentative: a boot / ring epoch counter).
    pub epoch: u16,
    /// `+4`; times the ring wrapped (tentative).
    pub laps: u16,
    /// `+6`; write index inside the ring (tentative).
    pub head: u16,
    /// `+8`; ring capacity in records (tentative).
    pub capacity: u32,
}

impl CtlRingStatus {
    /// `laps * capacity + head`, the figure the vendor compares to detect missed events.
    pub fn total_written(&self) -> u64 {
        u64::from(self.laps) * u64::from(self.capacity) + u64::from(self.head)
    }
}

/// Subtype 2: up to 32 ring entries.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CtlEventData {
    pub ring: CtlRing,
    /// `+6`; sequence number compared with the one the station expects next (tentative).
    pub seq: u16,
    /// `+0x10` / `+0x12`; added together and compared with the station's counter (tentative:
    /// index of the first entry and number of entries).
    pub word_10: u16,
    pub word_12: u16,
    pub entries: Vec<[u8; CTL_RECORD_LEN]>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum CtlEventPacket {
    Status(Vec<CtlRingStatus>),
    Data(CtlEventData),
}

/// Parse a type 0x14 payload. `subtype1` is the frame header's subtype 1 (1 or 2).
pub fn parse_ctl_event_payload(subtype1: u8, payload: &[u8]) -> Result<CtlEventPacket> {
    ensure!(
        payload.len() >= CTL_HEADER_LEN,
        "controller event payload shorter than its {CTL_HEADER_LEN}-byte header"
    );
    let u16_at = |o: usize| u16::from_le_bytes([payload[o], payload[o + 1]]);
    let len = usize::from(u16_at(2));
    ensure!(
        len % CTL_RECORD_LEN == 0,
        "entry length {len} is not a multiple of {CTL_RECORD_LEN}"
    );
    let count = len / CTL_RECORD_LEN;
    ensure!(
        payload.len() >= CTL_HEADER_LEN + len,
        "payload holds {} bytes, header declares {} entry bytes",
        payload.len() - CTL_HEADER_LEN,
        len
    );
    let body = &payload[CTL_HEADER_LEN..CTL_HEADER_LEN + len];
    match subtype1 {
        1 => {
            ensure!(payload[1] & 0x7F == 1, "status packet kind byte is not 1");
            ensure!(
                usize::from(u16_at(10)) == count,
                "status packet count field {} differs from {count} entries",
                u16_at(10)
            );
            Ok(CtlEventPacket::Status(
                body.chunks_exact(CTL_RECORD_LEN)
                    .map(|entry| CtlRingStatus {
                        ring: CtlRing::from_code(entry[0]),
                        ring_code: entry[0],
                        epoch: u16::from_le_bytes([entry[2], entry[3]]),
                        laps: u16::from_le_bytes([entry[4], entry[5]]),
                        head: u16::from_le_bytes([entry[6], entry[7]]),
                        capacity: u32::from_le_bytes(entry[8..12].try_into().expect("4 bytes")),
                    })
                    .collect(),
            ))
        }
        2 => {
            ensure!(
                payload[1] == 0x82,
                "data packet kind byte {:#x} is not 0x82",
                payload[1]
            );
            ensure!(
                count != 0 && count <= 32,
                "data packet carries {count} entries"
            );
            let ring = CtlRing::from_code(payload[4]);
            let ring = ring.ok_or_else(|| anyhow::anyhow!("unknown ring code {}", payload[4]))?;
            Ok(CtlEventPacket::Data(CtlEventData {
                ring,
                seq: u16_at(6),
                word_10: u16_at(0x10),
                word_12: u16_at(0x12),
                entries: body
                    .chunks_exact(CTL_RECORD_LEN)
                    .map(|entry| entry.try_into().expect("24 bytes"))
                    .collect(),
            }))
        }
        other => anyhow::bail!("controller event subtype {other} is neither 1 nor 2"),
    }
}

/// One alarm entry of a [`CtlRing::Alarm`] data packet.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CtlAlarmEntry {
    pub time: u32,
    pub nanos: u32,
    /// `+8`; alarm status bits after the change, same bits as [`AlarmStatus`].
    pub status: u8,
    /// `+9`, unknown.
    pub byte_09: u8,
    /// `+0xA`; low two bits: 1 below range, 2 above range, 3 out of range (the 超下限 / 超上限 /
    /// 超限 quality alarms, gated by per-point flags in `dev_v1.db`).
    pub range_class: u8,
    /// `+0xB`; entry format: 1 = no limit carried, 2 = limit at `+0x14`.
    pub format: u8,
    pub item: ItemId,
    /// `+0x10`; raw value (f32 bits for analog points).
    pub value_bits: u32,
    /// `+0x14`; the limit, meaningful for format 2.
    pub limit_bits: u32,
}

impl CtlAlarmEntry {
    pub fn parse(entry: &[u8; CTL_RECORD_LEN]) -> Self {
        let u32_at = |o: usize| u32::from_le_bytes(entry[o..o + 4].try_into().expect("4 bytes"));
        Self {
            time: u32_at(0),
            nanos: u32_at(4),
            status: entry[8],
            byte_09: entry[9],
            range_class: entry[10] & 3,
            format: entry[11],
            item: ItemId(u32_at(12)),
            value_bits: u32_at(16),
            limit_bits: u32_at(20),
        }
    }

    pub fn millis(&self) -> u32 {
        self.nanos / 1_000_000
    }

    pub fn active_kinds(&self) -> Vec<AlarmKind> {
        AlarmStatus(u16::from(self.status)).active_kinds()
    }
}

// ---------------------------------------------------------------------------------------
// AM_<n>.dat alarm history
// ---------------------------------------------------------------------------------------

/// One of the four 12-byte follow-up slots of an AM record (acknowledge / return / reset ...
/// which slot is which is not decoded).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct AmStep {
    pub time: u32,
    pub millis: u16,
    pub user: u8,
    pub bytes_07: [u8; 3],
    pub node: u16,
}

impl AmStep {
    /// Nothing recorded: time 0, user 0xFF, node 0xFFFF as the vendor initialises it.
    pub fn is_empty(&self) -> bool {
        self.time == 0 && self.user == 0xFF && self.node == 0xFFFF
    }
}

/// A 128-byte AM record. Offsets from the saved `AM_<n>.dat` files and the query filter
/// behaviour; fields not named are unknown.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AmRecord {
    pub item: ItemId,
    pub tag: String,
    /// `+0x24`; alarm kind code (compared by the query filter).
    pub kind_code: u8,
    /// `+0x25`; 1 in every sample (tentative: alarm still active / not archived).
    pub byte_25: u8,
    /// `+0x26`; milliseconds of the alarm time.
    pub millis: u16,
    /// `+0x28`; alarm time, controller clock (before time sync: seconds since power-on).
    pub time: u32,
    /// `+0x38`; milliseconds and `+0x3C` seconds of when the station recorded it (station
    /// clock; tentative).
    pub recorded_millis: u32,
    pub recorded_time: u32,
    /// `+0x40`.
    pub byte_40: u8,
    /// `+0x41`; alarm level 0..3 (compared by the filter).
    pub level: u8,
    /// `+0x44` / `+0x48`; limit and value (f32 bits).
    pub limit_bits: u32,
    pub value_bits: u32,
    pub steps: [AmStep; 4],
}

impl AmRecord {
    pub fn parse(record: &[u8]) -> Result<Self> {
        ensure!(
            record.len() == AM_RECORD_LEN,
            "AM record must be {AM_RECORD_LEN} bytes, got {}",
            record.len()
        );
        let u16_at = |o: usize| u16::from_le_bytes([record[o], record[o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes(record[o..o + 4].try_into().expect("4 bytes"));
        let tag_end = record[4..0x24].iter().position(|&b| b == 0).unwrap_or(32);
        let step = |at: usize| AmStep {
            time: u32_at(at),
            millis: u16_at(at + 4),
            user: record[at + 6],
            bytes_07: [record[at + 7], record[at + 8], record[at + 9]],
            node: u16_at(at + 10),
        };
        Ok(Self {
            item: ItemId(u32_at(0)),
            tag: decode_gbk(&record[4..4 + tag_end]),
            kind_code: record[0x24],
            byte_25: record[0x25],
            millis: u16_at(0x26),
            time: u32_at(0x28),
            recorded_millis: u32_at(0x38),
            recorded_time: u32_at(0x3C),
            byte_40: record[0x40],
            level: record[0x41],
            limit_bits: u32_at(0x44),
            value_bits: u32_at(0x48),
            steps: [step(0x50), step(0x5C), step(0x68), step(0x74)],
        })
    }

    pub fn kind(&self) -> Option<AlarmKind> {
        AlarmKind::from_code(self.kind_code)
    }

    pub fn value(&self) -> f32 {
        f32::from_bits(self.value_bits)
    }
}

/// Parse a whole `AM_<n>.dat` (container version 6, see [`EventFile`]).
pub fn parse_am_file(bytes: Vec<u8>) -> Result<Vec<AmRecord>> {
    let file = EventFile::parse(bytes, AM_RECORD_LEN)?;
    file.records().map(AmRecord::parse).collect()
}

// ---------------------------------------------------------------------------------------
// SE_<n>.dat SOE history (partly decoded)
// ---------------------------------------------------------------------------------------

/// A 64-byte SOE record. Only the fields the offline query filter reads are
/// named; nothing was seen on disk (no SOE module in the local projects).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SoeRecord {
    /// `+0` u16, 0xFFFF = empty; `& 0x1F` is filtered as a module / slot number (tentative).
    pub slot_word: u16,
    /// `+2`; milliseconds, filtered as a range.
    pub millis: u16,
    /// `+4`; bits 0..5 channel (shifted right by 2 when bit 6 is set), bit 7 the DI value.
    pub channel_byte: u8,
    /// `+8`; Unix seconds.
    pub time: u32,
    pub raw: Vec<u8>,
}

impl SoeRecord {
    pub fn parse(record: &[u8]) -> Result<Self> {
        ensure!(
            record.len() == SE_RECORD_LEN,
            "SOE record must be {SE_RECORD_LEN} bytes, got {}",
            record.len()
        );
        Ok(Self {
            slot_word: u16::from_le_bytes([record[0], record[1]]),
            millis: u16::from_le_bytes([record[2], record[3]]),
            channel_byte: record[4],
            time: u32::from_le_bytes(record[8..12].try_into().expect("4 bytes")),
            raw: record.to_vec(),
        })
    }

    pub fn channel(&self) -> u8 {
        let channel = self.channel_byte & 0x3F;
        if self.channel_byte & 0x40 != 0 {
            channel >> 2
        } else {
            channel
        }
    }

    pub fn value(&self) -> bool {
        self.channel_byte & 0x80 != 0
    }
}

/// The SOE snapshot geometry (type 7): datagram subtype 0 carries the 160-byte head, 1..=16
/// carry 1024 bytes each; the station publishes the group once all 17 have arrived from the
/// same sender (observed in peer-station traffic).
pub const SOE_HEAD_LEN: usize = 0xA0;
pub const SOE_BLOCK_LEN: usize = 0x400;
pub const SOE_BLOCKS: usize = 16;

/// Reassemble a SOE group from its 17 payloads (`parts[0]` = head, `parts[1..=16]` = blocks).
pub fn assemble_soe_group(parts: &[&[u8]]) -> Result<Vec<u8>> {
    ensure!(
        parts.len() == SOE_BLOCKS + 1,
        "a SOE group has {} parts, got {}",
        SOE_BLOCKS + 1,
        parts.len()
    );
    ensure!(parts[0].len() == SOE_HEAD_LEN, "SOE head must be 160 bytes");
    let mut out = Vec::with_capacity(SOE_HEAD_LEN + SOE_BLOCKS * SOE_BLOCK_LEN);
    out.extend_from_slice(parts[0]);
    for (at, block) in parts[1..].iter().enumerate() {
        ensure!(
            block.len() == SOE_BLOCK_LEN,
            "SOE block {} must be 1024 bytes, got {}",
            at + 1,
            block.len()
        );
        out.extend_from_slice(block);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_event() -> AlarmEvent {
        AlarmEvent {
            item: ItemId::from_point(2, 0x1234),
            tag: "TT0101".to_owned(),
            action_code: 1,
            kind_code: 4,
            source_node: 0x03EF,
            byte_28: 0,
            byte_29: 0,
            millis: 321,
            word_2c: 0,
            level: 2,
            class: 1,
            user: 0,
            byte_31: 0,
            time: 1_700_000_000,
            dword_36: 0,
            limit_bits: 80.0f32.to_bits(),
            value_bits: 83.5f32.to_bits(),
            zone: 0x0000_0001_0000_0003,
        }
    }

    #[test]
    fn alarm_event_roundtrips() {
        let event = sample_event();
        let bytes = event.to_bytes().unwrap();
        assert_eq!(bytes.len(), ALARM_EVENT_LEN);
        // Offsets the code reads.
        assert_eq!(bytes[0x24], 1);
        assert_eq!(bytes[0x25], 4);
        assert_eq!(&bytes[0x32..0x36], &1_700_000_000u32.to_le_bytes());
        let parsed = AlarmEvent::parse(&bytes).unwrap();
        assert_eq!(parsed, event);
        assert_eq!(parsed.action(), Some(AlarmAction::Occur));
        assert_eq!(parsed.kind(), Some(AlarmKind::High));
        assert_eq!(parsed.limit(), 80.0);
        assert_eq!(parsed.value(), 83.5);
        assert_eq!(parsed.item.station(), 2);
        assert_eq!(parsed.item.packed_index(), 0x1234);
        assert!(AlarmEvent::parse(&bytes[..73]).is_err());
    }

    #[test]
    fn long_tag_is_rejected_on_encode() {
        let mut event = sample_event();
        event.tag = "T".repeat(33);
        assert!(event.to_bytes().is_err());
    }

    #[test]
    fn action_codes_cover_the_vendor_values() {
        for code in 0u8..=0x1C {
            let known = AlarmAction::from_code(code).is_some();
            assert_eq!(known, code != 0 && code != 2 && code <= 0x1B, "code {code}");
        }
        assert!(AlarmAction::Acknowledge.sent_to_peers());
        assert!(AlarmAction::Suppress.sent_to_peers());
        assert!(AlarmAction::OutOfService.sent_to_peers());
        assert!(!AlarmAction::Hide.sent_to_peers());
        assert!(!AlarmAction::Occur.sent_to_peers());
        assert!(!AlarmAction::Return.sent_to_peers());
    }

    #[test]
    fn kinds_roundtrip_and_name() {
        for code in 1u8..=11 {
            let kind = AlarmKind::from_code(code).unwrap();
            assert_eq!(kind.code(), code);
            assert!(kind.name_zh().ends_with("报警"));
        }
        assert_eq!(AlarmKind::from_code(0), None);
        assert_eq!(AlarmKind::from_code(12), None);
    }

    #[test]
    fn status_word_decodes_analog_and_switch_bits() {
        assert!(!AlarmStatus(0).is_alarming());
        assert_eq!(
            AlarmStatus(0x0018).active_kinds(),
            vec![AlarmKind::High, AlarmKind::HighHigh]
        );
        assert_eq!(
            AlarmStatus(0x0005).active_kinds(),
            vec![AlarmKind::Deviation, AlarmKind::Low]
        );
        assert_eq!(AlarmStatus(0x20).active_kinds(), vec![AlarmKind::SwitchOn]);
        assert_eq!(AlarmStatus(0x40).active_kinds(), vec![AlarmKind::SwitchOff]);
        assert_eq!(
            AlarmStatus(0x60).active_kinds(),
            vec![AlarmKind::SwitchChange]
        );
        assert_eq!(AlarmStatus(0x0100).unknown_bits(), 0x0100);
        assert!(!AlarmStatus(0x0100).is_alarming());
    }

    #[test]
    fn item_id_splits_station_and_index() {
        let id = ItemId::from_point(5, 0x0ABC);
        assert_eq!(id.0, 0x0005_0ABC);
        assert_eq!(id.kind(), 0);
        assert_eq!(id.station(), 5);
        assert_eq!(id.packed_index(), 0x0ABC);
        assert!(ItemId::NONE.is_none());
        assert!(!id.is_none());
    }

    #[test]
    fn snapshot_entries_split_by_156() {
        let mut payload = Vec::new();
        for (group, slot) in [(0u16, 3u16), (1, 7)] {
            payload.extend_from_slice(&group.to_le_bytes());
            payload.extend_from_slice(&slot.to_le_bytes());
            payload.extend_from_slice(&[0xAB; 152]);
        }
        let entries = parse_cur_alarm_snapshot(&payload).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!((entries[1].group, entries[1].slot), (1, 7));
        assert_eq!(entries[0].row.len(), 152);
        assert!(parse_cur_alarm_snapshot(&payload[..100]).is_err());
    }

    fn ctl_header(kind_byte: u8, len: u16) -> Vec<u8> {
        let mut header = vec![0u8; CTL_HEADER_LEN];
        header[1] = kind_byte;
        header[2..4].copy_from_slice(&len.to_le_bytes());
        header
    }

    #[test]
    fn ctl_status_packet_reads_ring_entries() {
        let mut payload = ctl_header(0x01, 48);
        payload[10..12].copy_from_slice(&2u16.to_le_bytes());
        for (ring, epoch, laps, head, capacity) in
            [(1u8, 7u16, 2u16, 100u16, 1000u32), (8, 7, 0, 5, 500)]
        {
            let mut entry = [0u8; CTL_RECORD_LEN];
            entry[0] = ring;
            entry[2..4].copy_from_slice(&epoch.to_le_bytes());
            entry[4..6].copy_from_slice(&laps.to_le_bytes());
            entry[6..8].copy_from_slice(&head.to_le_bytes());
            entry[8..12].copy_from_slice(&capacity.to_le_bytes());
            payload.extend_from_slice(&entry);
        }
        let CtlEventPacket::Status(rings) = parse_ctl_event_payload(1, &payload).unwrap() else {
            panic!("expected status");
        };
        assert_eq!(rings.len(), 2);
        assert_eq!(rings[0].ring, Some(CtlRing::Alarm));
        assert_eq!(rings[0].total_written(), 2100);
        assert_eq!(rings[1].ring, Some(CtlRing::System));
        assert_eq!(rings[1].total_written(), 5);
    }

    #[test]
    fn ctl_data_packet_reads_alarm_entries() {
        let mut payload = ctl_header(0x82, 24);
        payload[4] = 1;
        payload[6..8].copy_from_slice(&9u16.to_le_bytes());
        payload[0x10..0x12].copy_from_slice(&40u16.to_le_bytes());
        payload[0x12..0x14].copy_from_slice(&1u16.to_le_bytes());
        let mut entry = [0u8; CTL_RECORD_LEN];
        entry[0..4].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        entry[4..8].copy_from_slice(&250_000_000u32.to_le_bytes());
        entry[8] = 0x18;
        entry[10] = 2;
        entry[11] = 2;
        entry[12..16].copy_from_slice(&ItemId::from_point(1, 77).0.to_le_bytes());
        entry[16..20].copy_from_slice(&91.5f32.to_le_bytes());
        entry[20..24].copy_from_slice(&90.0f32.to_le_bytes());
        payload.extend_from_slice(&entry);
        let CtlEventPacket::Data(data) = parse_ctl_event_payload(2, &payload).unwrap() else {
            panic!("expected data");
        };
        assert_eq!(data.ring, CtlRing::Alarm);
        assert_eq!(data.seq, 9);
        assert_eq!((data.word_10, data.word_12), (40, 1));
        let alarm = CtlAlarmEntry::parse(&data.entries[0]);
        assert_eq!(alarm.millis(), 250);
        assert_eq!(
            alarm.active_kinds(),
            vec![AlarmKind::High, AlarmKind::HighHigh]
        );
        assert_eq!(alarm.range_class, 2);
        assert_eq!(alarm.format, 2);
        assert_eq!(alarm.item.packed_index(), 77);
        assert_eq!(f32::from_bits(alarm.value_bits), 91.5);
        assert_eq!(f32::from_bits(alarm.limit_bits), 90.0);
    }

    #[test]
    fn ctl_packets_reject_inconsistent_headers() {
        // Length not a multiple of 24.
        assert!(parse_ctl_event_payload(2, &ctl_header(0x82, 25)).is_err());
        // Declared entries missing.
        let mut payload = ctl_header(0x82, 24);
        payload[4] = 1;
        assert!(parse_ctl_event_payload(2, &payload).is_err());
        // Wrong kind byte for the subtype.
        let mut payload = ctl_header(0x01, 24);
        payload[10] = 1;
        payload.extend_from_slice(&[0u8; 24]);
        assert!(parse_ctl_event_payload(2, &payload).is_err());
        assert!(parse_ctl_event_payload(3, &payload).is_err());
        assert!(parse_ctl_event_payload(1, &payload[..10]).is_err());
    }

    fn am_record(tag: &str, kind: u8, level: u8, time: u32) -> Vec<u8> {
        let mut r = vec![0u8; AM_RECORD_LEN];
        r[0..4].copy_from_slice(&ItemId::from_point(0, 212).0.to_le_bytes());
        r[4..4 + tag.len()].copy_from_slice(tag.as_bytes());
        r[0x24] = kind;
        r[0x25] = 1;
        r[0x26..0x28].copy_from_slice(&600u16.to_le_bytes());
        r[0x28..0x2C].copy_from_slice(&time.to_le_bytes());
        r[0x38..0x3C].copy_from_slice(&318u32.to_le_bytes());
        r[0x3C..0x40].copy_from_slice(&1_700_000_100u32.to_le_bytes());
        r[0x40] = 4;
        r[0x41] = level;
        r[0x48..0x4C].copy_from_slice(&1.0f32.to_le_bytes());
        for slot in 0..4 {
            let at = 0x50 + slot * 12;
            r[at + 6] = 0xFF;
            r[at + 10..at + 12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        }
        r
    }

    #[test]
    fn am_record_reads_the_fields_the_query_filter_uses() {
        let record = AmRecord::parse(&am_record("XV0101", 6, 1, 1_700_000_000)).unwrap();
        assert_eq!(record.tag, "XV0101");
        assert_eq!(record.kind(), Some(AlarmKind::SwitchOn));
        assert_eq!(record.level, 1);
        assert_eq!(record.time, 1_700_000_000);
        assert_eq!(record.millis, 600);
        assert_eq!(record.recorded_millis, 318);
        assert_eq!(record.value(), 1.0);
        assert!(record.steps.iter().all(AmStep::is_empty));
        assert_eq!(record.item.packed_index(), 212);
        assert!(AmRecord::parse(&[0u8; 127]).is_err());
    }

    /// A one-block `AM` container (version 6, the same shape as `OP` / `SY`).
    fn am_file(records: &[Vec<u8>], capacity: u16) -> Vec<u8> {
        let mut file = vec![0u8; 0x62 + 512 * 36];
        file[0..4].copy_from_slice(&6u32.to_le_bytes());
        file[0x14..0x16].copy_from_slice(&512u16.to_le_bytes());
        file[0x16..0x18].copy_from_slice(&1u16.to_le_bytes());
        file[0x62..0x64].copy_from_slice(&capacity.to_le_bytes());
        file[0x64..0x66].copy_from_slice(&(records.len() as u16).to_le_bytes());
        for record in records {
            file.extend_from_slice(record);
        }
        file.resize(
            file.len() + (usize::from(capacity) - records.len()) * AM_RECORD_LEN,
            0,
        );
        file
    }

    #[test]
    fn am_file_is_anchored_at_the_end_like_op_and_sy() {
        let records = vec![
            am_record("A", 6, 0, 10),
            am_record("B", 7, 1, 20),
            am_record("C", 8, 3, 30),
        ];
        let parsed = parse_am_file(am_file(&records, 10)).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[1].tag, "B");
        assert_eq!(parsed[1].kind(), Some(AlarmKind::SwitchOff));
        assert_eq!(parsed[2].level, 3);
    }

    #[test]
    fn soe_record_exposes_the_filtered_fields() {
        let mut raw = vec![0u8; SE_RECORD_LEN];
        raw[0..2].copy_from_slice(&0x0003u16.to_le_bytes());
        raw[2..4].copy_from_slice(&250u16.to_le_bytes());
        raw[4] = 0x80 | 5;
        raw[8..12].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        let record = SoeRecord::parse(&raw).unwrap();
        assert_eq!(record.channel(), 5);
        assert!(record.value());
        assert_eq!(record.millis, 250);
        assert_eq!(record.time, 1_700_000_000);
        // Bit 6 set: channel is stored shifted left by 2.
        raw[4] = 0x40 | 0x14;
        assert_eq!(SoeRecord::parse(&raw).unwrap().channel(), 5);
        assert!(SoeRecord::parse(&raw[..63]).is_err());
    }

    #[test]
    fn soe_group_needs_all_seventeen_parts() {
        let head = vec![1u8; SOE_HEAD_LEN];
        let block = vec![2u8; SOE_BLOCK_LEN];
        let mut parts: Vec<&[u8]> = vec![&head];
        parts.extend(std::iter::repeat_n(block.as_slice(), SOE_BLOCKS));
        let group = assemble_soe_group(&parts).unwrap();
        assert_eq!(group.len(), SOE_HEAD_LEN + SOE_BLOCKS * SOE_BLOCK_LEN);
        assert_eq!(group[SOE_HEAD_LEN], 2);
        assert!(assemble_soe_group(&parts[..16]).is_err());
    }
}
