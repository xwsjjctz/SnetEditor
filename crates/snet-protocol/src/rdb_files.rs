//! Typed, byte-exact readers and writers for every file of a `DataNN/rdb` directory
//! (UWin 1.07a real-time database).
//!
//! | file | enc | header | record | meaning |
//! |---|---|---|---|---|
//! | `base.db` | no | 76 B | 52 B ([`BaseRecord`]) | one record per record point, sorted by packed index |
//! | `curinfo.db` | no | 76 B | 4 B per slot ([`CurInfoDb`]) | the runtime value array, slot = packed index |
//! | `info.db` | yes | 72 B | 68 B ([`InfoRecord`]) | point descriptions (only points that have one) |
//! | `dev_v1.db` | no | 72 B | 68 B ([`DevRecord`]) | hardware link + conversion block (authoritative in 1.07a) |
//! | `dev.db` | no | 72 B | 64 B ([`DevRecord`]) | legacy form of the same block |
//! | `alarm.db` | no | 72 B | 40 B ([`AlarmFile`]) | alarm settings of points whose alarm is enabled |
//! | `dgrp.db` | yes | 72 B | variable ([`DgrpDb`]) | record groups and their member points |
//! | `string.db` | no | 72 B | 0x404 B ([`StringDb`]) | operator-station string points |
//!
//! The vendor database tool does not edit these files in place: it keeps the whole table in
//! shared memory (228-byte items) and regenerates the files from it on every
//! save (base, string, dev, dev_v1, info and alarm files alike). Every file is therefore
//! a pure function of the table: records come out in packed-index order and a record is only
//! written while its item (or the matching sub-block) is in use. See local notes.
//!
//! Every type here round-trips: `parse` then `to_bytes` reproduces the input exactly, header
//! bytes we do not interpret included.
use super::{
    alarm_config::{AlarmRecord, ALARM_DB_HEADER, ALARM_DB_RECORD},
    crc32,
    project_mapping::{encrypted, read_plain},
};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{fs, path::Path};

pub const HEADER: usize = 72;
pub const BASE_HEADER: usize = 76;
pub const BASE_RECORD: usize = 52;
pub const INFO_RECORD: usize = 68;
pub const DEV_V1_RECORD: usize = 68;
pub const DEV_RECORD: usize = 64;
pub const STRING_RECORD: usize = 0x404;
pub const DGRP_GROUP_FIXED: usize = 160;
pub const CURINFO_HEADER: usize = 76;

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().expect("2 bytes"))
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"))
}
fn f32_at(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"))
}

/// GBK text of a NUL-terminated field.
pub fn c_text(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    encoding_rs::GBK.decode(&field[..end]).0.into_owned()
}

// ---------------------------------------------------------------------------------------
// Generic fixed-record table
// ---------------------------------------------------------------------------------------

/// A fixed-size record of an rdb table.
pub trait RdbRecord: Sized + Clone {
    const SIZE: usize;
    /// `bytes.len() == Self::SIZE`.
    fn from_bytes(bytes: &[u8]) -> Self;
    fn write_to(&self, out: &mut Vec<u8>);
}

/// Header + fixed-size records, with the record count at `count_offset` of the header.
#[derive(Clone, Debug, PartialEq)]
pub struct RdbTable<R> {
    pub header: Vec<u8>,
    pub count_offset: usize,
    pub records: Vec<R>,
}

impl<R: RdbRecord> RdbTable<R> {
    /// Parse `bytes`; the declared count must match the body exactly.
    pub fn parse(bytes: &[u8], header_len: usize, count_offset: usize, what: &str) -> Result<Self> {
        ensure!(
            bytes.len() >= header_len,
            "{what} is {} bytes, shorter than its {header_len}-byte header",
            bytes.len()
        );
        let body = &bytes[header_len..];
        ensure!(
            body.len() % R::SIZE == 0,
            "{what} body of {} bytes is not a multiple of {}",
            body.len(),
            R::SIZE
        );
        let count = body.len() / R::SIZE;
        let declared = u32_at(bytes, count_offset) as usize;
        ensure!(
            declared == count,
            "{what} declares {declared} records but holds {count}"
        );
        Ok(Self {
            header: bytes[..header_len].to_vec(),
            count_offset,
            records: body.chunks_exact(R::SIZE).map(R::from_bytes).collect(),
        })
    }

    /// Serialize; the header's count field is set to the number of records.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        out[self.count_offset..self.count_offset + 4]
            .copy_from_slice(&(self.records.len() as u32).to_le_bytes());
        out.reserve(self.records.len() * R::SIZE);
        for record in &self.records {
            record.write_to(&mut out);
        }
        out
    }

    /// Insert keeping the order when the table is sorted by `key`, append otherwise (an
    /// existing table that is not sorted keeps the order it already had).
    pub fn insert_by_key<K: Ord>(&mut self, record: R, key: impl Fn(&R) -> K) {
        let sorted = self
            .records
            .windows(2)
            .all(|pair| key(&pair[0]) <= key(&pair[1]));
        if sorted {
            let at = self
                .records
                .partition_point(|existing| key(existing) <= key(&record));
            self.records.insert(at, record);
        } else {
            self.records.push(record);
        }
    }
}

// ---------------------------------------------------------------------------------------
// base.db
// ---------------------------------------------------------------------------------------

/// Flags word (`+2`) bit 5: 掉电保持 (retain across power loss). The tool sets it when the
/// station's retentive-point quota allows; every normal point has it.
pub const FLAG_RETAIN: u16 = 0x0020;
/// Flags word bits 6..7: value type (0 analog/float, 1 switch/int, 2 string).
pub const FLAG_TYPE_MASK: u16 = 0x00C0;

/// What a point stores (flags bits 6..7).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum BaseValueType {
    Float,
    Int,
    String,
    Unknown(u8),
}

/// One 52-byte `base.db` record (written from the runtime item).
///
/// ```text
/// +0x00 u16 packed index (group << 12 | slot)
/// +0x02 u16 flags: bit5 retain, bits6..7 type; high byte = record category (UserInfo)
/// +0x04 4 B initial value (f32 for analog, i32 for switch, 0 for strings)
/// +0x08 32 B tag (GBK, NUL padded)
/// +0x28 u32 unit id (0xFFFFFFFF none; strings always none)
/// +0x2C 8 B feature id (特征量 / safety zone): one type code per byte, 0..35, 0xFF = '?'
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct BaseRecord {
    pub index: u16,
    pub flags: u16,
    pub value: [u8; 4],
    pub tag: [u8; 32],
    pub unit: u32,
    pub feature: [u8; 8],
}

impl RdbRecord for BaseRecord {
    const SIZE: usize = BASE_RECORD;
    fn from_bytes(b: &[u8]) -> Self {
        Self {
            index: u16_at(b, 0),
            flags: u16_at(b, 2),
            value: b[4..8].try_into().expect("4 bytes"),
            tag: b[8..40].try_into().expect("32 bytes"),
            unit: u32_at(b, 40),
            feature: b[44..52].try_into().expect("8 bytes"),
        }
    }
    fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.index.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.value);
        out.extend_from_slice(&self.tag);
        out.extend_from_slice(&self.unit.to_le_bytes());
        out.extend_from_slice(&self.feature);
    }
}

impl BaseRecord {
    pub fn tag_text(&self) -> String {
        c_text(&self.tag)
    }
    pub fn value_type(&self) -> BaseValueType {
        match (self.flags as u8) >> 6 {
            0 => BaseValueType::Float,
            1 => BaseValueType::Int,
            2 => BaseValueType::String,
            other => BaseValueType::Unknown(other),
        }
    }
    pub fn retained(&self) -> bool {
        self.flags & FLAG_RETAIN != 0
    }
    /// High byte of the flags word (the vendor API calls it the user-info class).
    pub fn category(&self) -> u8 {
        (self.flags >> 8) as u8
    }
    pub fn unit_id(&self) -> Option<u32> {
        (self.unit != u32::MAX).then_some(self.unit)
    }
    pub fn feature_text(&self) -> String {
        feature_to_text(&self.feature)
    }
}

/// `base.db`: 76-byte header (`+0` station, `+4` database version VS, `+8` count, `+0xC` project
/// id, `+0x14` option version OptVS, `+0x19` = 1) and the point records.
pub type BaseDb = RdbTable<BaseRecord>;

pub fn parse_base_db(bytes: &[u8]) -> Result<BaseDb> {
    BaseDb::parse(bytes, BASE_HEADER, 8, "base.db")
}

/// Header accessors shared by `base.db` / `curinfo.db` (76 bytes).
pub fn base_header_version(header: &[u8]) -> u32 {
    u32_at(header, 4)
}
pub fn base_header_opt_version(header: &[u8]) -> u32 {
    u32_at(header, 0x14)
}

/// Feature id of the default text `0000 0000`.
pub const FEATURE_DEFAULT: [u8; 8] = [0; 8];

/// Parse a feature id text: `ABCD EFGH` or `ABCD ????` (the space is optional). Each position
/// is `0`-`9` / `A`-`Z` (0..35); `?` (stored as 0xFF) is only allowed in the last four
/// positions and, once used, must fill the rest. Whether a type
/// is enabled in `Cfg/Ft.cfg` is not checked here.
pub fn parse_feature_text(text: &str) -> Result<[u8; 8]> {
    let text = text.trim();
    let chars: Vec<char> = text.chars().collect();
    let chars: Vec<char> = match chars.len() {
        8 => chars,
        9 if chars[4] == ' ' => chars[..4]
            .iter()
            .chain(chars[5..].iter())
            .copied()
            .collect(),
        _ => bail!("feature id {text:?}: use 8 characters, `ABCD EFGH` or `ABCD ????`"),
    };
    let mut out = [0u8; 8];
    let mut wild = false;
    for (i, c) in chars.iter().enumerate() {
        out[i] = match c {
            '0'..='9' => *c as u8 - b'0',
            'a'..='z' => *c as u8 - b'a' + 10,
            'A'..='Z' => *c as u8 - b'A' + 10,
            '?' => 0xFF,
            _ => bail!("feature id {text:?}: bad character {c:?}"),
        };
        if out[i] == 0xFF {
            ensure!(
                i >= 4,
                "feature id {text:?}: `?` is only allowed in the last four positions"
            );
            wild = true;
        } else {
            ensure!(!wild, "feature id {text:?}: after `?` only `?` may follow");
        }
    }
    Ok(out)
}

pub fn feature_to_text(feature: &[u8; 8]) -> String {
    let ch = |b: u8| match b {
        0..=9 => (b'0' + b) as char,
        10..=35 => (b'A' + b - 10) as char,
        _ => '?',
    };
    let mut text: String = feature[..4].iter().map(|&b| ch(b)).collect();
    text.push(' ');
    text.extend(feature[4..].iter().map(|&b| ch(b)));
    text
}

// ---------------------------------------------------------------------------------------
// curinfo.db
// ---------------------------------------------------------------------------------------

/// `curinfo.db`: 76-byte header (`+4` = the option version OptVS the runtime had) followed by one
/// 4-byte value per packed index. Written by the runtime, not by the database tool.
#[derive(Clone, Debug, PartialEq)]
pub struct CurInfoDb {
    pub header: Vec<u8>,
    pub slots: Vec<[u8; 4]>,
}

impl CurInfoDb {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= CURINFO_HEADER,
            "curinfo.db shorter than its header"
        );
        let body = &bytes[CURINFO_HEADER..];
        ensure!(
            body.len() % 4 == 0,
            "curinfo.db body is not a multiple of 4"
        );
        Ok(Self {
            header: bytes[..CURINFO_HEADER].to_vec(),
            slots: body
                .chunks_exact(4)
                .map(|c| c.try_into().expect("4 bytes"))
                .collect(),
        })
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        for slot in &self.slots {
            out.extend_from_slice(slot);
        }
        out
    }
}

// ---------------------------------------------------------------------------------------
// info.db
// ---------------------------------------------------------------------------------------

/// One 68-byte `info.db` record: packed index (u32) and the 64-byte GBK description.
#[derive(Clone, Debug, PartialEq)]
pub struct InfoRecord {
    pub index: u32,
    pub text: [u8; 64],
}

impl RdbRecord for InfoRecord {
    const SIZE: usize = INFO_RECORD;
    fn from_bytes(b: &[u8]) -> Self {
        Self {
            index: u32_at(b, 0),
            text: b[4..68].try_into().expect("64 bytes"),
        }
    }
    fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.index.to_le_bytes());
        out.extend_from_slice(&self.text);
    }
}

impl InfoRecord {
    pub fn description(&self) -> String {
        c_text(&self.text)
    }
}

/// `info.db` (BlackBox encrypted; this type works on the plaintext).
pub type InfoDb = RdbTable<InfoRecord>;

pub fn parse_info_db(bytes: &[u8]) -> Result<InfoDb> {
    InfoDb::parse(bytes, HEADER, 4, "info.db")
}

// ---------------------------------------------------------------------------------------
// dev_v1.db / dev.db
// ---------------------------------------------------------------------------------------

/// The engineering conversion of a point: `value = k1 * raw_scaled + k2`, with the engineering
/// range `low..high` (help text of the point dialog: 工程上限/下限, 转换系数 K1 乘 / K2 加).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Conversion {
    pub high: f32,
    pub low: f32,
    pub k1: f32,
    pub k2: f32,
}

impl Conversion {
    /// What the tool writes when the conversion is enabled without touching K1/K2.
    pub fn new(low: f32, high: f32) -> Self {
        Self {
            high,
            low,
            k1: 1.0,
            k2: 0.0,
        }
    }
    /// 反作用: K1 = -1, K2 = high + low (0..100 gives K2 = 100 as seen in the field projects;
    /// the K2 rule for `low != 0` is inferred, not seen).
    pub fn reverse(low: f32, high: f32) -> Self {
        Self {
            high,
            low,
            k1: -1.0,
            k2: high + low,
        }
    }
    pub fn is_reverse(&self) -> bool {
        self.k1 < 0.0
    }
}

/// One `dev_v1.db` (68 B, `N = 68`) or `dev.db` (64 B, `N = 64`) record. Both are the vendor's
/// runtime dev block (item `+0xA0`, 68 bytes): `dev_v1.db` stores it verbatim with the packed
/// index in the first word, `dev.db` drops the 4 bytes at `+0x30` (so the conversion numbers
/// sit 4 bytes earlier).
///
/// ```text
/// +0x00 u16 packed index
/// +0x02 u8  number of linked registers (0..3)      +0x03 u8 bits0..2 link source kind
/// +0x04 u8  bit7 multi-register mode               +0x06 u16, +0x08 u8 (link details)
/// +0x0C 4 x (u32 low, u32 high) register ids; v1 hardware link: ch, module, station-1, 0xC0
/// +0x2C u32 conversion enable (two u16)
/// v1:  +0x30 u8,u8,u16 (operator-station source bytes), +0x34 high, +0x38 low, +0x3C K1, +0x40 K2
/// dev: +0x30 high, +0x34 low, +0x38 K1, +0x3C K2
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct DevRecord<const N: usize> {
    pub raw: Vec<u8>,
}

pub type DevV1Record = DevRecord<DEV_V1_RECORD>;
pub type DevLegacyRecord = DevRecord<DEV_RECORD>;

impl<const N: usize> RdbRecord for DevRecord<N> {
    const SIZE: usize = N;
    fn from_bytes(b: &[u8]) -> Self {
        Self { raw: b.to_vec() }
    }
    fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.raw);
    }
}

impl<const N: usize> DevRecord<N> {
    const CONVERSION_AT: usize = N - 0x10;
    pub fn index(&self) -> u16 {
        u16_at(&self.raw, 0)
    }
    pub fn link_count(&self) -> u8 {
        self.raw[2]
    }
    /// The u16 at `+2` that the older notes call the link flag.
    pub fn link_word(&self) -> u16 {
        u16_at(&self.raw, 2)
    }
    pub fn conversion_enabled(&self) -> bool {
        u32_at(&self.raw, 0x2C) != 0
    }
    pub fn conversion(&self) -> Option<Conversion> {
        self.conversion_enabled().then(|| Conversion {
            high: f32_at(&self.raw, Self::CONVERSION_AT),
            low: f32_at(&self.raw, Self::CONVERSION_AT + 4),
            k1: f32_at(&self.raw, Self::CONVERSION_AT + 8),
            k2: f32_at(&self.raw, Self::CONVERSION_AT + 12),
        })
    }
    /// Enable (or disable) the conversion. Disabling zeroes the whole block `+0x2C..` — the
    /// disabled records of the field projects have all of it zero (K1 = 0, not 1.0).
    pub fn set_conversion(&mut self, conversion: Option<Conversion>) {
        self.raw[0x2C..].fill(0);
        if let Some(c) = conversion {
            self.raw[0x2C..0x30].copy_from_slice(&1u32.to_le_bytes());
            let at = Self::CONVERSION_AT;
            self.raw[at..at + 4].copy_from_slice(&c.high.to_le_bytes());
            self.raw[at + 4..at + 8].copy_from_slice(&c.low.to_le_bytes());
            self.raw[at + 8..at + 12].copy_from_slice(&c.k1.to_le_bytes());
            self.raw[at + 12..at + 16].copy_from_slice(&c.k2.to_le_bytes());
        }
    }
    /// A record with no register link and only a conversion block (what a virtual point with an
    /// engineering range gets).
    pub fn virtual_conversion(index: u16, conversion: Conversion) -> Self {
        let mut raw = vec![0u8; N];
        raw[0..4].copy_from_slice(&u32::from(index).to_le_bytes());
        if N == DEV_V1_RECORD {
            raw[12..44].fill(0xFF);
        }
        let mut record = Self { raw };
        record.set_conversion(Some(conversion));
        record
    }
    /// No register link and no conversion: the vendor writes no record for such a point.
    pub fn is_empty(&self) -> bool {
        self.link_count() == 0 && self.link_word() == 0 && !self.conversion_enabled()
    }
}

/// `dev_v1.db` (header `+20` = 2) and `dev.db` (header `+20` = 1).
pub type DevV1Db = RdbTable<DevV1Record>;
pub type DevDb = RdbTable<DevLegacyRecord>;

pub fn parse_dev_v1_db(bytes: &[u8]) -> Result<DevV1Db> {
    DevV1Db::parse(bytes, HEADER, 4, "dev_v1.db")
}
pub fn parse_dev_db(bytes: &[u8]) -> Result<DevDb> {
    DevDb::parse(bytes, HEADER, 4, "dev.db")
}

// ---------------------------------------------------------------------------------------
// alarm.db
// ---------------------------------------------------------------------------------------

/// `alarm.db`: 72-byte header (`+4` point records, `+8` u16 system records), then the point
/// records and the system-property records. Keeps the raw header so unknown bytes survive.
#[derive(Clone, Debug, PartialEq)]
pub struct AlarmFile {
    pub header: Vec<u8>,
    /// Point records first, then `system_records` system records.
    pub records: Vec<AlarmRecord>,
}

impl AlarmFile {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= ALARM_DB_HEADER,
            "alarm.db shorter than its header"
        );
        let body = &bytes[ALARM_DB_HEADER..];
        ensure!(
            body.len() % ALARM_DB_RECORD == 0,
            "alarm.db body is not a multiple of {ALARM_DB_RECORD}"
        );
        let points = u32_at(bytes, 4) as usize;
        let system = u16_at(bytes, 8) as usize;
        let total = body.len() / ALARM_DB_RECORD;
        ensure!(
            total == points + system,
            "alarm.db declares {points} point + {system} system records but holds {total}"
        );
        let records = body
            .as_chunks::<ALARM_DB_RECORD>()
            .0
            .iter()
            .enumerate()
            .map(|(at, chunk)| AlarmRecord::parse(chunk, at >= points))
            .collect();
        Ok(Self {
            header: bytes[..ALARM_DB_HEADER].to_vec(),
            records,
        })
    }

    pub fn point_records(&self) -> impl Iterator<Item = &AlarmRecord> {
        self.records.iter().filter(|r| !r.system)
    }

    /// Serialize; the two counts in the header follow the records.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        let points = self.records.iter().filter(|r| !r.system).count() as u32;
        let system = self.records.iter().filter(|r| r.system).count() as u16;
        out[4..8].copy_from_slice(&points.to_le_bytes());
        out[8..10].copy_from_slice(&system.to_le_bytes());
        // Point records precede system records on disk.
        for record in self.records.iter().filter(|r| !r.system) {
            out.extend_from_slice(&record.to_bytes());
        }
        for record in self.records.iter().filter(|r| r.system) {
            out.extend_from_slice(&record.to_bytes());
        }
        out
    }
}

// ---------------------------------------------------------------------------------------
// dgrp.db
// ---------------------------------------------------------------------------------------

/// One record group of `dgrp.db`: `[id u32][name 16][member count u32][136 reserved][member
/// point indices u32 ...]`. Group ids start at 0x100 and are handed out lowest-free (the tool
/// allows at most 128 groups).
#[derive(Clone, Debug, PartialEq)]
pub struct DgrpGroup {
    pub id: u32,
    pub name: [u8; 16],
    pub reserved: Vec<u8>,
    pub members: Vec<u32>,
}

impl DgrpGroup {
    pub fn name_text(&self) -> String {
        c_text(&self.name)
    }
}

/// `dgrp.db` (BlackBox encrypted; this type works on the plaintext): 72-byte header (`+4` group
/// count, u16 at `+10` the group version counter), groups sorted by id.
#[derive(Clone, Debug, PartialEq)]
pub struct DgrpDb {
    pub header: Vec<u8>,
    pub groups: Vec<DgrpGroup>,
}

impl DgrpDb {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() >= HEADER, "dgrp.db is truncated");
        let count = u32_at(bytes, 4) as usize;
        let mut p = HEADER;
        let mut groups = Vec::with_capacity(count);
        for _ in 0..count {
            ensure!(
                p + DGRP_GROUP_FIXED <= bytes.len(),
                "dgrp.db group record is truncated"
            );
            let n = u32_at(bytes, p + 20) as usize;
            ensure!(
                p + DGRP_GROUP_FIXED + 4 * n <= bytes.len(),
                "dgrp.db member list is truncated"
            );
            groups.push(DgrpGroup {
                id: u32_at(bytes, p),
                name: bytes[p + 4..p + 20].try_into().expect("16 bytes"),
                reserved: bytes[p + 24..p + DGRP_GROUP_FIXED].to_vec(),
                members: (0..n)
                    .map(|k| u32_at(bytes, p + DGRP_GROUP_FIXED + 4 * k))
                    .collect(),
            });
            p += DGRP_GROUP_FIXED + 4 * n;
        }
        ensure!(p == bytes.len(), "dgrp.db has trailing bytes");
        Ok(Self {
            header: bytes[..HEADER].to_vec(),
            groups,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        out[4..8].copy_from_slice(&(self.groups.len() as u32).to_le_bytes());
        for g in &self.groups {
            out.extend_from_slice(&g.id.to_le_bytes());
            out.extend_from_slice(&g.name);
            out.extend_from_slice(&(g.members.len() as u32).to_le_bytes());
            out.extend_from_slice(&g.reserved);
            for m in &g.members {
                out.extend_from_slice(&m.to_le_bytes());
            }
        }
        out
    }

    /// The group version counter (u16 at header `+10`).
    pub fn version(&self) -> u16 {
        u16_at(&self.header, 10)
    }
    pub fn set_version(&mut self, version: u16) {
        self.header[10..12].copy_from_slice(&version.to_le_bytes());
    }
}

// ---------------------------------------------------------------------------------------
// string.db
// ---------------------------------------------------------------------------------------

/// One 0x404-byte `string.db` record: `[u16 slot][u16 length][1024 B text]` (operator stations).
#[derive(Clone, Debug, PartialEq)]
pub struct StringRecord {
    pub raw: Vec<u8>,
}

impl RdbRecord for StringRecord {
    const SIZE: usize = STRING_RECORD;
    fn from_bytes(b: &[u8]) -> Self {
        Self { raw: b.to_vec() }
    }
    fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.raw);
    }
}

pub type StringDb = RdbTable<StringRecord>;

pub fn parse_string_db(bytes: &[u8]) -> Result<StringDb> {
    StringDb::parse(bytes, HEADER, 4, "string.db")
}

// ---------------------------------------------------------------------------------------
// Directory round trip
// ---------------------------------------------------------------------------------------

/// State of the `*_c.db` CRC32 side file of a file.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum CrcState {
    /// This file has no side file.
    NotApplicable,
    Missing,
    /// The side file equals the CRC32 of the file as stored.
    Matches,
    Mismatch,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileRoundTrip {
    pub name: &'static str,
    pub encrypted: bool,
    pub plain_len: usize,
    /// Parsing and serializing reproduced the plaintext byte for byte.
    pub identical: bool,
    pub first_difference: Option<usize>,
    pub crc: CrcState,
}

fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    a.iter()
        .zip(b)
        .position(|(x, y)| x != y)
        .or((a.len() != b.len()).then(|| a.len().min(b.len())))
}

/// Parse every rdb file found in `rdb`, serialize it again and compare with the plaintext
/// (decrypting `info.db` / `dgrp.db`). Also checks the CRC32 side files. Read-only.
pub fn verify_rdb_roundtrip(rdb: &Path) -> Result<Vec<FileRoundTrip>> {
    type Codec = fn(&[u8]) -> Result<Vec<u8>>;
    let files: [(&'static str, bool, Codec); 8] = [
        ("base.db", true, |b| Ok(parse_base_db(b)?.to_bytes())),
        ("curinfo.db", false, |b| Ok(CurInfoDb::parse(b)?.to_bytes())),
        ("info.db", false, |b| Ok(parse_info_db(b)?.to_bytes())),
        ("dev_v1.db", true, |b| Ok(parse_dev_v1_db(b)?.to_bytes())),
        ("dev.db", true, |b| Ok(parse_dev_db(b)?.to_bytes())),
        ("alarm.db", true, |b| Ok(AlarmFile::parse(b)?.to_bytes())),
        ("dgrp.db", false, |b| Ok(DgrpDb::parse(b)?.to_bytes())),
        ("string.db", false, |b| Ok(parse_string_db(b)?.to_bytes())),
    ];
    let mut report = Vec::new();
    for (name, has_crc, codec) in files {
        let path = rdb.join(name);
        if !path.is_file() {
            continue;
        }
        let stored = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let plain = read_plain(&path)?;
        let again = codec(&plain).with_context(|| format!("parse {}", path.display()))?;
        let crc = if !has_crc {
            CrcState::NotApplicable
        } else {
            match fs::read(rdb.join(name.replace(".db", "_c.db"))) {
                Err(_) => CrcState::Missing,
                Ok(side) if side.len() == 4 => {
                    let side = u32::from_le_bytes(side.try_into().expect("4 bytes"));
                    if side == crc32::ieee(&stored) || side == crc32::ieee(&plain) {
                        CrcState::Matches
                    } else {
                        CrcState::Mismatch
                    }
                }
                Ok(_) => CrcState::Mismatch,
            }
        };
        report.push(FileRoundTrip {
            name,
            encrypted: encrypted(&stored),
            plain_len: plain.len(),
            identical: again == plain,
            first_difference: first_difference(&again, &plain),
            crc,
        });
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_bytes() -> Vec<u8> {
        let mut out = vec![0u8; BASE_HEADER];
        out[8..12].copy_from_slice(&2u32.to_le_bytes());
        for (index, flags, tag, unit, feature) in [
            (0u16, 0x0120u16, "AI01", 0x801u32, [1, 2, 3, 4, 5, 6, 7, 8]),
            (5, 0x0160, "DI01", u32::MAX, [0u8; 8]),
        ] {
            let mut rec = vec![0u8; BASE_RECORD];
            rec[0..2].copy_from_slice(&index.to_le_bytes());
            rec[2..4].copy_from_slice(&flags.to_le_bytes());
            rec[4..8].copy_from_slice(&1.5f32.to_le_bytes());
            rec[8..8 + tag.len()].copy_from_slice(tag.as_bytes());
            rec[40..44].copy_from_slice(&unit.to_le_bytes());
            rec[44..52].copy_from_slice(&feature);
            out.extend(rec);
        }
        out
    }

    #[test]
    fn base_round_trips_and_exposes_fields() {
        let bytes = base_bytes();
        let db = parse_base_db(&bytes).unwrap();
        assert_eq!(db.to_bytes(), bytes);
        assert_eq!(db.records[0].tag_text(), "AI01");
        assert_eq!(db.records[0].value_type(), BaseValueType::Float);
        assert_eq!(db.records[0].unit_id(), Some(0x801));
        assert!(db.records[0].retained());
        assert_eq!(db.records[1].value_type(), BaseValueType::Int);
        assert_eq!(db.records[1].unit_id(), None);
        assert_eq!(db.records[0].feature_text(), "1234 5678");
        // A wrong count is refused.
        let mut bad = bytes.clone();
        bad[8] = 3;
        assert!(parse_base_db(&bad).is_err());
    }

    #[test]
    fn feature_text_follows_the_vendor_grammar() {
        assert_eq!(parse_feature_text("0000 0000").unwrap(), [0; 8]);
        assert_eq!(
            parse_feature_text("1A2z 3456").unwrap(),
            [1, 10, 2, 35, 3, 4, 5, 6]
        );
        assert_eq!(
            parse_feature_text("ABCD????").unwrap(),
            [10, 11, 12, 13, 0xFF, 0xFF, 0xFF, 0xFF]
        );
        assert_eq!(
            feature_to_text(&parse_feature_text("AB12 3???").unwrap()),
            "AB12 3???"
        );
        // `?` only at the end and only in the last four positions.
        assert!(parse_feature_text("A?CD EFGH").is_err());
        assert!(parse_feature_text("ABCD ?FGH").is_err());
        assert!(parse_feature_text("ABCDEFG").is_err());
        assert!(parse_feature_text("ABCD EF-H").is_err());
    }

    #[test]
    fn dev_records_expose_the_conversion_block_in_both_layouts() {
        let conv = Conversion::new(0.0, 100.0);
        let v1 = DevV1Record::virtual_conversion(7, conv);
        assert_eq!(v1.raw.len(), 68);
        assert_eq!(v1.index(), 7);
        assert!(v1.raw[12..44].iter().all(|&b| b == 0xFF));
        assert_eq!(v1.conversion(), Some(conv));
        assert_eq!(&v1.raw[0x34..0x38], &100f32.to_le_bytes());
        assert_eq!(&v1.raw[0x3C..0x40], &1f32.to_le_bytes());
        let legacy = DevLegacyRecord::virtual_conversion(7, conv);
        assert_eq!(legacy.raw.len(), 64);
        assert_eq!(&legacy.raw[0x30..0x34], &100f32.to_le_bytes());
        assert_eq!(&legacy.raw[0x38..0x3C], &1f32.to_le_bytes());
        assert_eq!(legacy.conversion(), Some(conv));
        // Disabling zeroes the block and leaves a record with nothing in it.
        let mut off = v1.clone();
        off.set_conversion(None);
        assert!(off.is_empty());
        assert!(off.raw[0x2C..].iter().all(|&b| b == 0));
        assert!(Conversion::reverse(0.0, 100.0).is_reverse());
        assert_eq!(Conversion::reverse(0.0, 100.0).k2, 100.0);
    }

    #[test]
    fn dgrp_alarm_info_and_curinfo_round_trip() {
        let mut dgrp = vec![0u8; HEADER];
        dgrp[4..8].copy_from_slice(&2u32.to_le_bytes());
        dgrp[10..12].copy_from_slice(&9u16.to_le_bytes());
        for (id, name, members) in [(0x100u32, "G1", vec![1u32, 2]), (0x102, "G3", vec![])] {
            let mut g = vec![0u8; DGRP_GROUP_FIXED];
            g[0..4].copy_from_slice(&id.to_le_bytes());
            g[4..4 + name.len()].copy_from_slice(name.as_bytes());
            g[20..24].copy_from_slice(&(members.len() as u32).to_le_bytes());
            dgrp.extend(g);
            for m in members {
                dgrp.extend(m.to_le_bytes());
            }
        }
        let parsed = DgrpDb::parse(&dgrp).unwrap();
        assert_eq!(parsed.version(), 9);
        assert_eq!(parsed.groups[0].name_text(), "G1");
        assert_eq!(parsed.to_bytes(), dgrp);
        assert!(DgrpDb::parse(&dgrp[..dgrp.len() - 1]).is_err());

        let mut alarm = vec![0u8; ALARM_DB_HEADER];
        alarm[4..8].copy_from_slice(&1u32.to_le_bytes());
        alarm[8..10].copy_from_slice(&1u16.to_le_bytes());
        alarm.extend(vec![0x11u8; ALARM_DB_RECORD * 2]);
        let parsed = AlarmFile::parse(&alarm).unwrap();
        assert_eq!(parsed.point_records().count(), 1);
        assert_eq!(parsed.to_bytes(), alarm);

        let mut info = vec![0u8; HEADER];
        info[4..8].copy_from_slice(&1u32.to_le_bytes());
        info.extend(vec![7u8; INFO_RECORD]);
        assert_eq!(parse_info_db(&info).unwrap().to_bytes(), info);

        let mut cur = vec![0u8; CURINFO_HEADER];
        cur.extend(vec![3u8; 4 * 16]);
        assert_eq!(CurInfoDb::parse(&cur).unwrap().to_bytes(), cur);

        let mut string = vec![0u8; HEADER];
        string[4..8].copy_from_slice(&1u32.to_le_bytes());
        string.extend(vec![1u8; STRING_RECORD]);
        assert_eq!(parse_string_db(&string).unwrap().to_bytes(), string);
    }

    #[test]
    fn sorted_insert_keeps_order_and_unsorted_tables_append() {
        let mut table = parse_info_db(&{
            let mut b = vec![0u8; HEADER];
            b[4..8].copy_from_slice(&2u32.to_le_bytes());
            for index in [1u32, 5] {
                let mut r = vec![0u8; INFO_RECORD];
                r[0..4].copy_from_slice(&index.to_le_bytes());
                b.extend(r);
            }
            b
        })
        .unwrap();
        let row = |index| InfoRecord {
            index,
            text: [0; 64],
        };
        table.insert_by_key(row(3), |r| r.index);
        table.insert_by_key(row(9), |r| r.index);
        let order: Vec<u32> = table.records.iter().map(|r| r.index).collect();
        assert_eq!(order, vec![1, 3, 5, 9]);
        let mut unsorted = table.clone();
        unsorted.records.swap(0, 3);
        unsorted.insert_by_key(row(2), |r| r.index);
        assert_eq!(unsorted.records.last().unwrap().index, 2);
    }

    #[test]
    fn directory_round_trip_reports_identical_files() {
        let dir = std::env::temp_dir().join(format!("snet-rdbfiles-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let base = base_bytes();
        fs::write(dir.join("base.db"), &base).unwrap();
        fs::write(dir.join("base_c.db"), crc32::ieee(&base).to_le_bytes()).unwrap();
        let report = verify_rdb_roundtrip(&dir).unwrap();
        assert_eq!(report.len(), 1);
        assert!(report[0].identical);
        assert_eq!(report[0].crc, CrcState::Matches);
        fs::write(dir.join("base_c.db"), [0u8; 4]).unwrap();
        assert_eq!(
            verify_rdb_roundtrip(&dir).unwrap()[0].crc,
            CrcState::Mismatch
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
