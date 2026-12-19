//! Operator-station event logs: `Event/<n>/OP_<k>.dat` (操作事件) and `Event/<n>/SY_<k>.dat`
//! (系统事件), read-only.
//!
//! Record layout (UWin 1.07a), from the sample log files (local notes):
//!
//! ```text
//! 0x00    u32 version (6), u32 first, u32 last (Unix seconds), ..., +0x14 u16 slots (512),
//!         +0x16 u16 blocks in use                                         (0x62 bytes)
//! 0x62    slots × 36-byte block descriptors: u16 capacity (4000), u16 count, u32 first, u32 last
//! ...     blocks of `capacity` records, anchored at the END of the file: block k starts at
//!         len - Σ_{j ≥ k} capacity_j × record_size (OP 252 bytes, SY 28 bytes)
//! ```
//!
//! Records inside a block are in write order; the vendor viewer lists them newest first.

use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const HEADER: usize = 0x62;
const DESCRIPTOR: usize = 36;
/// The only layout the vendor reader reads record by record; other versions are converted by
/// the vendor from an older record shape that has no sample.
pub const EVENT_VERSION: u32 = 6;
pub const OP_RECORD: usize = 0xFC;
pub const SYS_RECORD: usize = 0x1C;

/// One used block of an event file.
#[derive(Clone, Debug, Serialize)]
pub struct EventBlock {
    pub capacity: u16,
    pub count: u16,
    pub first: i64,
    pub last: i64,
    /// File offset of record 0.
    pub offset: usize,
}

/// A parsed event file: header plus the raw records in write order.
#[derive(Clone, Debug)]
pub struct EventFile {
    pub version: u32,
    pub first: i64,
    pub last: i64,
    pub blocks: Vec<EventBlock>,
    pub record_size: usize,
    bytes: Vec<u8>,
}

impl EventFile {
    pub fn parse(bytes: Vec<u8>, record_size: usize) -> Result<Self> {
        ensure!(
            bytes.len() >= HEADER,
            "event file shorter than its 0x62-byte header"
        );
        let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
        let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let version = u32_at(0);
        if version != EVENT_VERSION {
            bail!("event file version {version}; only version {EVENT_VERSION} is supported");
        }
        let slots = usize::from(u16_at(0x14));
        let used = usize::from(u16_at(0x16));
        ensure!(used <= slots, "{used} blocks in use but only {slots} slots");
        ensure!(
            bytes.len() >= HEADER + slots * DESCRIPTOR,
            "event file shorter than its block table"
        );
        let mut descriptors = Vec::with_capacity(used);
        for k in 0..used {
            let d = HEADER + k * DESCRIPTOR;
            descriptors.push((
                u16_at(d),
                u16_at(d + 2),
                i64::from(u32_at(d + 4)),
                i64::from(u32_at(d + 8)),
            ));
        }
        // Blocks are anchored at the end of the file (the reader seeks from SEEK_END).
        let mut end = bytes.len();
        let mut blocks = Vec::with_capacity(used);
        for &(capacity, count, first, last) in descriptors.iter().rev() {
            ensure!(
                count <= capacity,
                "block holds {count} records but has room for {capacity}"
            );
            let size = usize::from(capacity) * record_size;
            ensure!(
                end >= HEADER + slots * DESCRIPTOR + size,
                "block of {capacity} records does not fit in the file"
            );
            end -= size;
            blocks.push(EventBlock {
                capacity,
                count,
                first,
                last,
                offset: end,
            });
        }
        blocks.reverse();
        Ok(Self {
            version,
            first: i64::from(u32_at(4)),
            last: i64::from(u32_at(8)),
            blocks,
            record_size,
            bytes,
        })
    }

    /// Raw records in write order (block by block).
    pub fn records(&self) -> impl Iterator<Item = &[u8]> + '_ {
        self.blocks.iter().flat_map(move |block| {
            (0..usize::from(block.count)).map(move |i| {
                let start = block.offset + i * self.record_size;
                &self.bytes[start..start + self.record_size]
            })
        })
    }

    pub fn len(&self) -> usize {
        self.blocks.iter().map(|b| usize::from(b.count)).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// SNet node as the logs store it: high byte = third octet, low byte = fourth (`3.239` for
/// 192.0.2.239).
pub fn node_label(net: u8, host: u8) -> String {
    format!("{net}.{host}")
}

/// One 252-byte operation record (操作事件).
#[derive(Clone, Debug, Serialize)]
pub struct OpEvent {
    /// `InfoEvent_0.ini` `[Type_<module>]` (工程管理器, 画面运行器 …).
    pub module: u8,
    /// `[SubType_<module>_<object>]` (工程, 用户, 画面 …).
    pub object: u8,
    /// `InfoEventEx_0.ini` `[SubSubType_<module>_<object>_<operation>]` (打开, 用户登录 …).
    pub operation: u8,
    /// User number; 1 = the account that logged in in every sample.
    pub user: u8,
    pub time: i64,
    pub millis: u16,
    /// Station that did it, as `net.host` of its SNet address; `None` when stored as 0xFFFF.
    pub node: Option<(u8, u8)>,
    /// `+0x0C`, zero in every sample.
    pub reserved: u32,
    /// Object number: point index (`修改01号站553号记录点` → 552), user number for a login;
    /// -1 when the operation has none.
    pub target: i32,
    pub text: String,
}

impl OpEvent {
    pub fn parse(record: &[u8]) -> Result<Self> {
        ensure!(
            record.len() == OP_RECORD,
            "operation record must be 252 bytes"
        );
        let station = u16::from_le_bytes([record[10], record[11]]);
        let text = &record[0x14..];
        let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
        Ok(Self {
            module: record[0],
            object: record[1],
            operation: record[2],
            user: record[3],
            time: i64::from(u32::from_le_bytes(record[4..8].try_into().unwrap())),
            millis: u16::from_le_bytes([record[8], record[9]]),
            node: (station != 0xFFFF).then_some(((station >> 8) as u8, station as u8)),
            reserved: u32::from_le_bytes(record[12..16].try_into().unwrap()),
            target: i32::from_le_bytes(record[16..20].try_into().unwrap()),
            text: decode_gbk(&text[..end]),
        })
    }
}

/// One 28-byte system-event record (系统事件, reported by the controllers).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct SysEvent {
    /// Reporting node, `net.host` (`0.4` = controller 198.51.100.4).
    pub net: u16,
    pub host: u16,
    /// Controller clock, Unix seconds; before the controller was time-synced this is seconds
    /// since power-on (shows as 1970).
    pub time: i64,
    pub nanos: u32,
    /// Event ID, see [`SysEventId`].
    pub id: u32,
    /// `+0x10`, compared by the vendor filter; meaning unknown (`0xF4C00000`, `0xF4C00100` …).
    pub source: u32,
    /// `+0x14..0x1C`, zero in every sample.
    pub reserved: u64,
}

impl SysEvent {
    pub fn parse(record: &[u8]) -> Result<Self> {
        ensure!(
            record.len() == SYS_RECORD,
            "system-event record must be 28 bytes"
        );
        let u32_at = |o: usize| u32::from_le_bytes(record[o..o + 4].try_into().unwrap());
        Ok(Self {
            net: u16::from_le_bytes([record[0], record[1]]),
            host: u16::from_le_bytes([record[2], record[3]]),
            time: i64::from(u32_at(4)),
            nanos: u32_at(8),
            id: u32_at(12),
            source: u32_at(16),
            reserved: u64::from_le_bytes(record[20..28].try_into().unwrap()),
        })
    }
}

/// Split of a controller system-event ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SysEventId {
    /// Bits 16..21: `SysEvent_Type1` (1 控制模块, 2 底座, 3 IO模件, 4 IO通道, 5 RDB, 6 站间引用).
    pub type1: u8,
    /// Bits 8..15: `SysEvent<type1>_Type2`.
    pub type2: u8,
    /// Bits 0..7: `SysEvent<type1>_<type2>_Type3`.
    pub type3: u8,
    /// Bit 23 set → bit 22 is the state: `true` = 报警, `false` = 恢复.
    pub alarm: Option<bool>,
}

impl SysEventId {
    /// `None` unless the top byte is the 0x81 marker the vendor requires.
    pub fn decode(id: u32) -> Option<Self> {
        if id >> 24 != 0x81 {
            return None;
        }
        Some(Self {
            type1: ((id >> 16) & 0x3F) as u8,
            type2: (id >> 8) as u8,
            type3: id as u8,
            alarm: ((id >> 23) & 1 == 1).then_some((id >> 22) & 1 == 1),
        })
    }

    pub fn codes(&self) -> String {
        let mut text = format!("{}-{}-{}", self.type1, self.type2, self.type3);
        if let Some(alarm) = self.alarm {
            text.push_str(if alarm { " alarm" } else { " recover" });
        }
        text
    }
}

/// Event names from the vendor install: `System/InfoEvent_0.ini`, `System/InfoEventEx_0.ini`
/// and `Language/0/7.ini` (language 0 = Chinese).
#[derive(Clone, Debug, Default)]
pub struct EventNames {
    ini: HashMap<String, HashMap<String, String>>,
}

impl EventNames {
    /// `system_dir` is the install's `System` folder (the one `apu --system-dir` takes).
    pub fn load(system_dir: &Path) -> Result<Self> {
        let language = system_dir
            .parent()
            .map(|p| p.join("Language").join("0").join("7.ini"))
            .unwrap_or_else(|| PathBuf::from("Language/0/7.ini"));
        let mut names = Self::default();
        for path in [
            system_dir.join("InfoEvent_0.ini"),
            system_dir.join("InfoEventEx_0.ini"),
            language,
        ] {
            let bytes =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            names.add_ini(&decode_gbk(&bytes));
        }
        Ok(names)
    }

    /// Merge INI text (later sections with the same name add keys).
    pub fn add_ini(&mut self, text: &str) {
        let mut section = String::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with(';') || line.is_empty() {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.to_owned();
            } else if let Some((key, value)) = line.split_once('=') {
                self.ini
                    .entry(section.clone())
                    .or_default()
                    .insert(key.trim().to_owned(), value.trim().to_owned());
            }
        }
    }

    fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.ini
            .get(section)
            .and_then(|s| s.get(key))
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    /// `模块/对象/操作`, with the number in place of any name the tables leave out.
    pub fn operation(&self, event: &OpEvent) -> String {
        let (m, o, p) = (event.module, event.object, event.operation);
        let module = self.get(&format!("Type_{m}"), "Name");
        let object = self.get(&format!("SubType_{m}_{o}"), "SubName");
        let operation = self.get(&format!("SubSubType_{m}_{o}_{p}"), "SubSubName");
        format!(
            "{}/{}/{}",
            module.map_or_else(|| m.to_string(), str::to_owned),
            object.map_or_else(|| o.to_string(), str::to_owned),
            operation.map_or_else(|| p.to_string(), str::to_owned),
        )
    }

    /// The vendor comment: Type1 name, then `-Type2`, `-Type3`, `-报警/恢复` for each name the
    /// language file has. `None` when the ID has no 0x81 marker or Type1 has no name.
    pub fn system(&self, id: &SysEventId) -> Option<String> {
        let (t1, t2, t3) = (id.type1, id.type2, id.type3);
        let mut text = self
            .get("SysEvent_Type1", &format!("SysEvent_Type1_{t1}"))?
            .to_owned();
        let parts = [
            self.get(
                &format!("SysEvent{t1}_Type2"),
                &format!("SysEvent{t1}_Type2_{t2}"),
            ),
            self.get(
                &format!("SysEvent{t1}_{t2}_Type3"),
                &format!("SysEvent{t1}_{t2}_Type3_{t3}"),
            ),
            id.alarm.and_then(|alarm| {
                self.get(
                    "SysEvent_State",
                    &format!("SysEvent_State{}", u8::from(alarm)),
                )
            }),
        ];
        for part in parts.into_iter().flatten() {
            text.push('-');
            text.push_str(part);
        }
        Some(text)
    }
}

fn decode_gbk(bytes: &[u8]) -> String {
    encoding_rs::GBK.decode(bytes).0.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(record_size: usize, records: &[Vec<u8>], capacity: u16, padding: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; HEADER + 512 * DESCRIPTOR];
        bytes[0..4].copy_from_slice(&6u32.to_le_bytes());
        bytes[0x14..0x16].copy_from_slice(&512u16.to_le_bytes());
        bytes[0x16..0x18].copy_from_slice(&1u16.to_le_bytes());
        let d = HEADER;
        bytes[d..d + 2].copy_from_slice(&capacity.to_le_bytes());
        bytes[d + 2..d + 4].copy_from_slice(&(records.len() as u16).to_le_bytes());
        bytes.extend(std::iter::repeat_n(0, padding));
        let mut block = vec![0u8; usize::from(capacity) * record_size];
        for (i, r) in records.iter().enumerate() {
            block[i * record_size..(i + 1) * record_size].copy_from_slice(r);
        }
        bytes.extend(block);
        bytes
    }

    #[test]
    fn op_record_fields() {
        let mut r = vec![0u8; OP_RECORD];
        r[..4].copy_from_slice(&[0, 4, 6, 1]);
        r[4..8].copy_from_slice(&0x6AF3_061Fu32.to_le_bytes());
        r[8..10].copy_from_slice(&878u16.to_le_bytes());
        r[10..12].copy_from_slice(&0x03EFu16.to_le_bytes());
        r[16..20].copy_from_slice(&1i32.to_le_bytes());
        let text = encoding_rs::GBK.encode("用户[Administrator]登录").0;
        r[0x14..0x14 + text.len()].copy_from_slice(&text);
        let parsed = EventFile::parse(file(OP_RECORD, &[r], 4, 0), OP_RECORD).unwrap();
        let event = OpEvent::parse(parsed.records().next().unwrap()).unwrap();
        assert_eq!(
            (event.module, event.object, event.operation, event.user),
            (0, 4, 6, 1)
        );
        assert_eq!((event.time, event.millis), (0x6AF3_061F, 878));
        assert_eq!(event.node, Some((3, 239)));
        assert_eq!(event.target, 1);
        assert_eq!(event.text, "用户[Administrator]登录");

        let mut names = EventNames::default();
        names.add_ini("[Type_0]\r\nName=工程管理器\r\n[SubType_0_4]\r\nSubName=用户\r\n");
        names.add_ini("[SubSubType_0_4_6]\r\nSubSubName=用户登录\r\n");
        assert_eq!(names.operation(&event), "工程管理器/用户/用户登录");
    }

    #[test]
    fn sys_blocks_are_anchored_at_the_end() {
        let mut r = vec![0u8; SYS_RECORD];
        r[2..4].copy_from_slice(&4u16.to_le_bytes());
        r[4..8].copy_from_slice(&0x6AF4_1D54u32.to_le_bytes());
        r[8..12].copy_from_slice(&950_000_000u32.to_le_bytes());
        r[12..16].copy_from_slice(&0x81C1_0605u32.to_le_bytes());
        // Padding between the table and the block, as in the field SY_0.dat.
        let parsed = EventFile::parse(file(SYS_RECORD, &[r], 4, 3 * 112), SYS_RECORD).unwrap();
        assert_eq!(parsed.len(), 1);
        let event = SysEvent::parse(parsed.records().next().unwrap()).unwrap();
        assert_eq!((event.net, event.host, event.nanos), (0, 4, 950_000_000));
        let id = SysEventId::decode(event.id).unwrap();
        assert_eq!(
            (id.type1, id.type2, id.type3, id.alarm),
            (1, 6, 5, Some(true))
        );

        let mut names = EventNames::default();
        names.add_ini(
            "[SysEvent_State]\nSysEvent_State0=恢复\nSysEvent_State1=报警\n\
             [SysEvent_Type1]\nSysEvent_Type1_1=控制模块\n\
             [SysEvent1_Type2]\nSysEvent1_Type2_6=外部总线\n\
             [SysEvent1_6_Type3]\nSysEvent1_6_Type3_5=时钟同步1\n",
        );
        assert_eq!(
            names.system(&id).unwrap(),
            "控制模块-外部总线-时钟同步1-报警"
        );
        let no_state = SysEventId::decode(0x8141_0501).unwrap();
        assert_eq!(no_state.alarm, None);
        assert_eq!(SysEventId::decode(0x0141_0501), None);
    }

    #[test]
    fn rejects_other_versions_and_short_files() {
        let mut bytes = file(OP_RECORD, &[], 4, 0);
        bytes[0] = 5;
        assert!(EventFile::parse(bytes, OP_RECORD).is_err());
        assert!(EventFile::parse(vec![6, 0, 0, 0], OP_RECORD).is_err());
    }
}
