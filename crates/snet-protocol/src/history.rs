//! Offline reader for the operator-station history database (`DataNN/hdata/<n>/<m>.hdb`)
//! and its configuration (`DataNN/his/hdb.cfg`). Read-only; the offline writers for the
//! configuration files (`hdb.cfg`, `dl.db`, `Statistics.db`) are in [`crate::history_config`].
//!
//! Layout checked against every chunk of two field day files (39 560 + 15 272
//! chunks, no decode error).
//! Details in local notes.
//!
//! `.hdb` ("UW00" layout):
//!
//! ```text
//! 0x000000  "UW00"  u32 base  u32 first  u32 last          (Unix seconds, UTC)
//! 0x000010  u32[63 * 65536]  per point: unused by the reader (writer bookkeeping)
//! 0xFC0010  u32 data_len                                     (file = 0x1F80014 + data_len)
//! 0xFC0014  u32[63 * 65536]  per point: offset of its first chunk (0xFFFFFFFF = none)
//! 0x1F80014 data: chunks, one singly linked list per point
//! ```
//!
//! Slot `station * 65536 + packed_index` (station as in `base.db`, packed_index =
//! `(group << 12) | index`). A chunk:
//!
//! ```text
//! i32 t0    seconds after `base`         u8 N   slots in this chunk (≤ 200, 201 is clamped)
//! i32 dt    seconds per slot             u8 M   stored samples (≤ N)
//! u8 type   low nibble: 0/3 f32 step, 1 f32 linear, 2 u8, 4 u32; bits 6..7 ≠ 0: QS runs follow
//! u8 K      QS runs
//! M values, M slot numbers (u8, first 0, last N-1), [K × u16 QS, K × u8 start slot],
//! i32 next  relative to the end of this field; negative = last chunk
//! ```
//!
//! Samples are change points (plus each chunk's first/last slot): sample *i* is at
//! `base + t0 + slot[i] * dt`. QS is the raw RDB quality word, as on the wire; its bits are
//! not interpreted here.
//!
//! The older `"UWin"` layout (4096 slots per station block, first-chunk table at `0x138014`,
//! data at `0x14B8014`) has only synthetic test coverage. The layout is
//! provisional. Its derivation and compatibility still need independent review.
//!
//! Besides the raw reader this module carries the vendor's *query* semantics
//! ([`query_grid`], [`aggregate`]): fixed-step grid fill with step hold / linear
//! interpolation, the "gap larger than one sample period yields no rows" rule, and the
//! average / max / min / span-difference modes of the vendor's history query API. See the
//! 2026-11-19 notes (local notes).

use anyhow::{bail, ensure, Context, Result};
use encoding_rs::GBK;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAGIC_UW00: &[u8; 4] = b"UW00";
const MAGIC_UWIN: &[u8; 4] = b"UWin";
const STATIONS: usize = 63;
const SLOTS_PER_STATION: usize = 65536;
const DATA_LEN_AT: usize = 0xFC0010;
const FIRST_TABLE: usize = 0xFC0014;
const DATA: usize = 0x1F80014;
/// Old layout: first-chunk table (one 0x4000-byte block per `station + group`), data area.
const UWIN_FIRST_TABLE: usize = 0x138014;
const UWIN_DATA: usize = 0x14B8014;
/// Blocks the old layout actually uses: stations 0..=61 with group 0, station 62 with groups
/// 0..=15 (the same 62 + 16 split as the dense `hdb.cfg` of that era).
const UWIN_BLOCKS: usize = 78;
const UWIN_BLOCK_BYTES: usize = 0x4000;
/// A chunk never holds more than this many slots; the reader clamps 201 to it.
const MAX_SLOTS: u8 = 200;

/// Which `.hdb` layout a file uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HdbLayout {
    /// `"UW00"`: 63 stations x 65536 points, current layout.
    Uw00,
    /// `"UWin"`: provisional older layout, 4096 points per block. No field sample.
    Uwin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HdbEncoding {
    Float32,
    Byte,
    UInt32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct HdbSample {
    /// Unix seconds (UTC).
    pub time: i64,
    pub value: f64,
    /// Raw QS word for this sample, if the chunk carries QS runs.
    pub qs: Option<u16>,
}

/// One chunk of a series: its time coverage and where its samples sit in
/// [`HdbSeries::samples`]. The grid query needs this: the vendor reader decides per chunk
/// whether the gap to the previous chunk is a hole (no rows) or a hold (repeat last value).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct HdbSpan {
    /// Time of slot 0 (Unix seconds).
    pub start: i64,
    /// Time of the last slot the reader honours (`N` clamped to 200; Unix seconds).
    pub end: i64,
    /// Seconds per slot.
    pub dt: i64,
    /// Index of the chunk's first sample in `HdbSeries::samples`.
    pub first: usize,
    /// Number of samples of this chunk in `HdbSeries::samples`.
    pub len: usize,
    /// Value type 1: values between stored samples are linearly interpolated.
    pub linear: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct HdbSeries {
    pub station: u8,
    pub packed_index: u16,
    pub encoding: HdbEncoding,
    /// Chunk type 1: the vendor reader interpolates linearly between samples.
    pub interpolate: bool,
    pub chunks: usize,
    /// The chain ran past the end of the data (file still being written); samples up to the
    /// last complete chunk are kept.
    pub truncated: bool,
    pub samples: Vec<HdbSample>,
    /// Raw quality runs, independently of value change points.
    pub quality: Vec<HdbQuality>,
    /// One entry per decoded chunk, in chain order.
    pub spans: Vec<HdbSpan>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct HdbQuality {
    pub time: i64,
    pub qs: u16,
}

impl HdbSeries {
    /// Append the chunks of the same point from a later day file.
    pub fn extend(&mut self, later: HdbSeries) {
        let shift = self.samples.len();
        self.chunks += later.chunks;
        self.truncated |= later.truncated;
        self.encoding = later.encoding;
        self.interpolate = later.interpolate;
        self.samples.extend(later.samples);
        self.quality.extend(later.quality);
        self.spans.extend(later.spans.into_iter().map(|mut span| {
            span.first += shift;
            span
        }));
    }
}

/// One `.hdb` day file held in memory.
pub struct HdbFile {
    pub layout: HdbLayout,
    /// Unix seconds; chunk times are relative to this.
    pub base: i64,
    /// First and last sample time recorded in the file (Unix seconds).
    pub first: i64,
    pub last: i64,
    bytes: Vec<u8>,
}

impl HdbFile {
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        ensure!(bytes.len() >= 16, ".hdb header is truncated");
        let layout = if &bytes[..4] == MAGIC_UWIN {
            HdbLayout::Uwin
        } else {
            ensure!(
                &bytes[..4] == MAGIC_UW00,
                "not a UWin history file (magic {:02x?})",
                &bytes[..4]
            );
            HdbLayout::Uw00
        };
        match layout {
            HdbLayout::Uw00 => {
                ensure!(bytes.len() >= DATA, ".hdb index tables are truncated");
                let data_len = u32_at(&bytes, DATA_LEN_AT) as usize;
                ensure!(
                    DATA + data_len <= bytes.len(),
                    ".hdb declares {data_len} data bytes but has {}",
                    bytes.len() - DATA
                );
            }
            // The vendor reader takes the end of data from the file size here.
            HdbLayout::Uwin => ensure!(
                bytes.len() >= UWIN_DATA,
                "old-layout .hdb index tables are truncated"
            ),
        }
        Ok(Self {
            layout,
            base: i64::from(u32_at(&bytes, 4)),
            first: i64::from(u32_at(&bytes, 8)),
            last: i64::from(u32_at(&bytes, 12)),
            bytes,
        })
    }

    fn data_start(&self) -> usize {
        match self.layout {
            HdbLayout::Uw00 => DATA,
            HdbLayout::Uwin => UWIN_DATA,
        }
    }

    fn data_end(&self) -> usize {
        match self.layout {
            HdbLayout::Uw00 => DATA + u32_at(&self.bytes, DATA_LEN_AT) as usize,
            HdbLayout::Uwin => self.bytes.len(),
        }
    }

    /// Offset of the table cell holding this point's first-chunk offset.
    fn table_cell(&self, station: u8, packed_index: u16) -> Option<usize> {
        if usize::from(station) >= STATIONS {
            return None;
        }
        Some(match self.layout {
            HdbLayout::Uw00 => {
                FIRST_TABLE
                    + 4 * (usize::from(station) * SLOTS_PER_STATION + usize::from(packed_index))
            }
            // Vendor formula: block = station + (packed >> 12), 4096 cells per block.
            HdbLayout::Uwin => {
                let block = usize::from(station) + usize::from(packed_index >> 12);
                if block >= UWIN_BLOCKS {
                    return None;
                }
                UWIN_FIRST_TABLE + block * UWIN_BLOCK_BYTES + 4 * usize::from(packed_index & 0x0FFF)
            }
        })
    }

    fn first_chunk(&self, station: u8, packed_index: u16) -> Option<usize> {
        match u32_at(&self.bytes, self.table_cell(station, packed_index)?) {
            u32::MAX => None,
            offset => Some(self.data_start() + offset as usize),
        }
    }

    /// Per-point "tail" bookkeeping of the writer (first table of the
    /// file at `0x10`): the data-area offset just past the last chunk's `next` field, or
    /// `None` when the point has no chunk. Only meaningful for the current layout.
    pub fn writer_tail(&self, station: u8, packed_index: u16) -> Option<u32> {
        if self.layout != HdbLayout::Uw00 || usize::from(station) >= STATIONS {
            return None;
        }
        let at = 0x10 + 4 * (usize::from(station) * SLOTS_PER_STATION + usize::from(packed_index));
        match u32_at(&self.bytes, at) {
            u32::MAX => None,
            offset => Some(offset),
        }
    }

    /// Offset (relative to the data area) of this point's first chunk.
    pub fn first_chunk_offset(&self, station: u8, packed_index: u16) -> Option<u32> {
        self.first_chunk(station, packed_index)
            .map(|at| (at - self.data_start()) as u32)
    }

    /// Every (station, packed_index) that has a chunk chain in this file.
    pub fn points(&self) -> Vec<(u8, u16)> {
        match self.layout {
            HdbLayout::Uw00 => {
                let table =
                    &self.bytes[FIRST_TABLE..FIRST_TABLE + 4 * STATIONS * SLOTS_PER_STATION];
                table
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(_, raw)| **raw != [0xFF; 4])
                    .map(|(slot, _)| {
                        (
                            (slot / SLOTS_PER_STATION) as u8,
                            (slot % SLOTS_PER_STATION) as u16,
                        )
                    })
                    .collect()
            }
            // Blocks 0..=61 are stations with group 0; blocks 62.. are station 62, group n-62.
            HdbLayout::Uwin => {
                let table = &self.bytes
                    [UWIN_FIRST_TABLE..UWIN_FIRST_TABLE + UWIN_BLOCKS * UWIN_BLOCK_BYTES];
                table
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(_, raw)| **raw != [0xFF; 4])
                    .map(|(cell, _)| {
                        let block = cell / 4096;
                        let index = (cell % 4096) as u16;
                        if block < 62 {
                            (block as u8, index)
                        } else {
                            (62, (((block - 62) as u16) << 12) | index)
                        }
                    })
                    .collect()
            }
        }
    }

    /// Walk one point's chain. `None` if the point is not recorded in this file.
    pub fn series(&self, station: u8, packed_index: u16) -> Result<Option<HdbSeries>> {
        let Some(mut at) = self.first_chunk(station, packed_index) else {
            return Ok(None);
        };
        let end = self.data_end();
        let b = &self.bytes;
        let mut series = HdbSeries {
            station,
            packed_index,
            encoding: HdbEncoding::Float32,
            interpolate: false,
            chunks: 0,
            truncated: false,
            samples: Vec::new(),
            quality: Vec::new(),
            spans: Vec::new(),
        };
        let what = || format!("station {station} point 0x{packed_index:04X}");
        loop {
            if at + 12 > end {
                series.truncated = true;
                break;
            }
            let t0 = i64::from(i32_at(b, at));
            let dt = i64::from(i32_at(b, at + 4));
            let (n, m, kind_byte, k) = (b[at + 8], b[at + 9], b[at + 10], b[at + 11]);
            let kind = kind_byte & 0x0F;
            let has_qs = kind_byte & 0xC0 != 0;
            let (encoding, width) = match kind {
                0 | 1 | 3 => (HdbEncoding::Float32, 4),
                2 => (HdbEncoding::Byte, 1),
                4 => (HdbEncoding::UInt32, 4),
                other => bail!(
                    "{}: chunk at 0x{at:X} has unknown value type {other}",
                    what()
                ),
            };
            // Same limits as the vendor reader: N and M at most 201, M <= N, K <= N.
            ensure!(
                dt >= 0 && m <= n && k <= n && n <= 201,
                "{}: chunk at 0x{at:X} is inconsistent (dt {dt}, N {n}, M {m}, K {k})",
                what()
            );
            let values_at = at + 12;
            let slots_at = values_at + usize::from(m) * width;
            let qs_at = slots_at + usize::from(m);
            let next_at = qs_at + if has_qs { 3 * usize::from(k) } else { 0 };
            if next_at + 4 > end {
                series.truncated = true;
                break;
            }
            let slots = &b[slots_at..qs_at];
            if n > 1 && m > 1 {
                ensure!(
                    slots[0] == 0 && slots[usize::from(m) - 1] == n - 1,
                    "{}: chunk at 0x{at:X} slots do not span 0..{}",
                    what(),
                    n - 1
                );
            }
            let qs_runs: Vec<(u8, u16)> = if has_qs {
                (0..usize::from(k))
                    .map(|j| (b[qs_at + 2 * usize::from(k) + j], u16_at(b, qs_at + 2 * j)))
                    .collect()
            } else {
                Vec::new()
            };
            let value_at = |i: usize| match encoding {
                HdbEncoding::Float32 => f64::from(f32_at(b, values_at + 4 * i)),
                HdbEncoding::Byte => f64::from(b[values_at + i]),
                HdbEncoding::UInt32 => f64::from(u32_at(b, values_at + 4 * i)),
            };
            let qs_of = |slot: u8| {
                qs_runs
                    .iter()
                    .take_while(|(start, _)| *start <= slot)
                    .last()
                    .or(qs_runs.first())
                    .map(|(_, qs)| *qs)
            };
            // Observed rule: N = 201 is read as 200 slots; with more than one stored
            // sample the last one (slot 200) is dropped. If that leaves exactly one sample, the
            // reader duplicates it into the second position, which keeps slot 200.
            let mut stored: Vec<(u8, f64)> = (0..usize::from(m))
                .map(|i| (slots[i], value_at(i)))
                .collect();
            if n > MAX_SLOTS && m > 1 {
                stored.pop();
                if stored.len() == 1 && m == 2 {
                    stored.push((slots[1], stored[0].1));
                }
            }
            let first_sample = series.samples.len();
            let base_t0 = self.base + t0;
            series.quality.extend(
                qs_runs
                    .iter()
                    .filter(|(slot, _)| *slot < n.min(MAX_SLOTS))
                    .map(|(slot, qs)| HdbQuality {
                        time: base_t0 + i64::from(*slot) * dt,
                        qs: *qs,
                    }),
            );
            for (slot, value) in &stored {
                series.samples.push(HdbSample {
                    time: base_t0 + i64::from(*slot) * dt,
                    value: *value,
                    qs: qs_of(*slot),
                });
            }
            series.spans.push(HdbSpan {
                start: base_t0,
                end: base_t0 + i64::from(n.min(MAX_SLOTS).saturating_sub(1)) * dt,
                dt,
                first: first_sample,
                len: stored.len(),
                linear: kind == 1,
            });
            series.encoding = encoding;
            series.interpolate = kind == 1;
            series.chunks += 1;
            let next = i32_at(b, next_at);
            if next < 0 {
                break;
            }
            at = next_at + 4 + next as usize;
        }
        Ok(Some(series))
    }
}

// ---------------------------------------------------------------------------------------
// hdb.cfg
// ---------------------------------------------------------------------------------------

pub(crate) const CFG_HEADER: usize = 0x48C;
pub(crate) const CFG_PERIODS: usize = 255;
pub(crate) const CFG_PERIOD_LEN: usize = 12;
pub(crate) const CFG_GROUPS: usize = 255;
pub(crate) const CFG_GROUP_LEN: usize = 24;
pub(crate) const CFG_POINT_LEN: usize = 12;
pub(crate) const CFG_POINTS_AT: usize =
    CFG_HEADER + CFG_PERIODS * CFG_PERIOD_LEN + CFG_GROUPS * CFG_GROUP_LEN;
/// Dense (version < 2) point tables: blocks of 4096 records x 8 bytes.
pub(crate) const CFG_DENSE_RECORD: usize = 8;
pub(crate) const CFG_DENSE_BLOCK: usize = 4096 * CFG_DENSE_RECORD;
/// 62 stations x 1 block + station 62 x 16 blocks (older files).
pub(crate) const CFG_DENSE_LEGACY_LEN: usize = CFG_POINTS_AT + (62 + 16) * CFG_DENSE_BLOCK;
/// 63 stations x 16 blocks.
pub(crate) const CFG_DENSE_FULL_LEN: usize = CFG_POINTS_AT + 63 * 16 * CFG_DENSE_BLOCK;

#[derive(Clone, Debug, Serialize)]
pub struct HdbPeriod {
    pub index: u8,
    /// Byte 1 of the record: how many groups use this record type (it is
    /// incremented/decremented by 1 when a group is attached/detached and starts at 0).
    pub flag: u8,
    /// Sampling period in seconds (matches the chunk `dt`). 0 = the "precision" record type
    /// (shown as `^` by the vendor tools), which samples once per second.
    pub seconds: u32,
    /// Points using this period, as counted by the configuration tool.
    pub points: u32,
}

impl HdbPeriod {
    /// Groups attached to this record type (same as `flag`).
    pub fn groups(&self) -> u8 {
        self.flag
    }

    /// The "精度记录" record type (period 0 s).
    pub fn is_precision_type(&self) -> bool {
        self.seconds == 0
    }

    /// Seconds per slot the writer uses (period if > 0, else 1).
    pub fn slot_seconds(&self) -> u32 {
        self.seconds.max(1)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct HdbGroup {
    pub index: u8,
    pub name: String,
    pub period: u8,
    pub points: u32,
}

/// How the writer thins a recorded analog point inside a 200-slot chunk
/// (chunk types 3 and 1).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HdbCompression {
    /// Precision 0: keep a sample only where the value changes (and each chunk's last slot).
    /// Chunk type 3, step-hold when read back.
    ChangeOnly,
    /// Precision != 0: keep the samples a straight line cannot reproduce within +-precision.
    /// Chunk type 1, linearly interpolated when read back.
    Deadband(f32),
}

#[derive(Clone, Debug, Serialize)]
pub struct HdbPointConfig {
    pub station: u8,
    pub packed_index: u16,
    pub period: u8,
    pub group: u8,
    /// Byte 6: the "质量戳跟随" (QS follow) flag (the check box of the
    /// point dialog). Non-zero = chunks of this point carry a QS segment.
    pub mode: u8,
    /// Recording precision / dead band (the precision field of the point dialog).
    pub precision: f32,
}

impl HdbPointConfig {
    /// QS follow: the chunk type gets the `0x40` flag and a QS run list.
    pub fn qs_follow(&self) -> bool {
        self.mode != 0
    }

    /// Compression the writer applies when the point is analog (float). Digital / integer
    /// points ignore the precision and are always change-only.
    pub fn analog_compression(&self) -> HdbCompression {
        if self.precision == 0.0 {
            HdbCompression::ChangeOnly
        } else {
            HdbCompression::Deadband(self.precision)
        }
    }
}

/// Which on-disk shape the point table of `hdb.cfg` has.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HdbCfgLayout {
    /// Version 2: `count` records of 12 bytes.
    Sparse,
    /// Version < 2: 78 blocks (62 stations + 16 blocks of station 62) of 4096 8-byte records.
    DenseLegacy,
    /// Version < 2: 63 stations x 16 blocks of 4096 8-byte records.
    DenseFull,
}

#[derive(Clone, Debug, Serialize)]
pub struct HdbConfig {
    pub version: u8,
    pub layout: HdbCfgLayout,
    /// Header word 0 (passed to the history service at start-up); meaning not established.
    pub capacity: u32,
    /// Day files to keep (header word 2). The writer deletes older files when this is > 0;
    /// `None` = unlimited (the file stores -1).
    pub file_keep: Option<u32>,
    /// Custom save path; empty means the default `DataNN/hdata`.
    pub save_path: String,
    pub periods: Vec<HdbPeriod>,
    pub groups: Vec<HdbGroup>,
    pub points: Vec<HdbPointConfig>,
}

impl HdbConfig {
    /// Parse the decrypted `hdb.cfg`: version 2 (sparse point records) and, per the vendor
    /// loader, the older dense tables of version < 2.
    pub fn parse(plain: &[u8]) -> Result<Self> {
        ensure!(
            plain.len() >= CFG_POINTS_AT,
            "hdb.cfg is truncated ({} bytes)",
            plain.len()
        );
        let version = plain[0x118];
        let (layout, points) = if version >= 2 {
            ensure!(
                version == 2,
                "hdb.cfg version {version} is newer than the supported version 2"
            );
            let count = u32_at(plain, 4) as usize;
            ensure!(
                plain.len() == CFG_POINTS_AT + count * CFG_POINT_LEN,
                "hdb.cfg declares {count} points but is {} bytes",
                plain.len()
            );
            let points = plain[CFG_POINTS_AT..]
                .as_chunks::<CFG_POINT_LEN>()
                .0
                .iter()
                .map(|r| HdbPointConfig {
                    station: u16_at(r, 0) as u8,
                    packed_index: u16_at(r, 2),
                    period: r[4],
                    group: r[5],
                    mode: r[6],
                    precision: f32_at(r, 8),
                })
                .collect();
            (HdbCfgLayout::Sparse, points)
        } else {
            let layout = match plain.len() {
                CFG_DENSE_LEGACY_LEN => HdbCfgLayout::DenseLegacy,
                CFG_DENSE_FULL_LEN => HdbCfgLayout::DenseFull,
                other => bail!(
                    "hdb.cfg version {version} has an unexpected size {other} (dense tables are {CFG_DENSE_LEGACY_LEN} or {CFG_DENSE_FULL_LEN} bytes)"
                ),
            };
            let mut points = Vec::new();
            for (block, table) in plain[CFG_POINTS_AT..]
                .chunks_exact(CFG_DENSE_BLOCK)
                .enumerate()
            {
                let (station, group_nibble) = match layout {
                    HdbCfgLayout::DenseFull => (block / 16, block % 16),
                    _ if block < 62 => (block, 0),
                    _ => (62, block - 62),
                };
                for (index, r) in table.chunks_exact(CFG_DENSE_RECORD).enumerate() {
                    if r[0] != 0 {
                        points.push(HdbPointConfig {
                            station: station as u8,
                            packed_index: ((group_nibble << 12) | index) as u16,
                            period: r[1],
                            group: r[2],
                            mode: r[3],
                            precision: f32_at(r, 4),
                        });
                    }
                }
            }
            (layout, points)
        };
        let periods = (0..CFG_PERIODS)
            .filter_map(|i| {
                let r = &plain[CFG_HEADER + i * CFG_PERIOD_LEN..][..CFG_PERIOD_LEN];
                (r[0] != 0 && r[0] != 0xFF).then(|| HdbPeriod {
                    index: i as u8,
                    flag: r[1],
                    seconds: u32_at(r, 4),
                    points: u32_at(r, 8),
                })
            })
            .collect();
        let groups_at = CFG_HEADER + CFG_PERIODS * CFG_PERIOD_LEN;
        let groups = (0..CFG_GROUPS)
            .filter_map(|i| {
                let r = &plain[groups_at + i * CFG_GROUP_LEN..][..CFG_GROUP_LEN];
                (r[0] != 0).then(|| HdbGroup {
                    index: i as u8,
                    name: c_string(&r[8..24]),
                    period: r[1],
                    points: u32_at(r, 4),
                })
            })
            .collect();
        let keep = i32_at(plain, 8);
        Ok(Self {
            version,
            layout,
            capacity: u32_at(plain, 0),
            file_keep: (keep > 0).then_some(keep as u32),
            save_path: c_string(&plain[0x14..0x118]),
            periods,
            groups,
            points,
        })
    }

    /// Points per group index, from the point records (cross-check for `HdbGroup::points`).
    pub fn group_counts(&self) -> BTreeMap<u8, u32> {
        let mut counts = BTreeMap::new();
        for point in &self.points {
            *counts.entry(point.group).or_default() += 1;
        }
        counts
    }

    /// The record type (period) entry of a point.
    pub fn period_of(&self, point: &HdbPointConfig) -> Option<&HdbPeriod> {
        self.periods.iter().find(|p| p.index == point.period)
    }

    /// Seconds per slot the writer uses for a point (1 when the period is unknown or 0).
    pub fn slot_seconds(&self, point: &HdbPointConfig) -> u32 {
        self.period_of(point).map_or(1, HdbPeriod::slot_seconds)
    }
}

// ---------------------------------------------------------------------------------------
// Finding and loading the history files of a project (shared by the CLI and the HMI backend)
// ---------------------------------------------------------------------------------------

/// `DataNN` folder of the project that keeps the operator-station history.
#[derive(Clone, Debug)]
pub struct HdbLocation {
    /// The `DataNN` folder (the one with `hdata/`).
    pub data_dir: PathBuf,
    /// Day files in index order (`hdata/<n / 450>/<n>.hdb`, sorted by `n`).
    pub files: Vec<PathBuf>,
    /// `DataNN/his/hdb.cfg`, when present.
    pub config: Option<PathBuf>,
}

/// Find the history folder of a project: the `DataNN` directory that has `hdata/` (`data`
/// narrows the choice by folder name, case-insensitive). Several candidates without `data`
/// is an error naming them.
pub fn locate_hdb(project: &Path, data: Option<&str>) -> Result<HdbLocation> {
    locate_hdb_optional(project, data)?.with_context(|| {
        format!(
            "no {}/hdata folder under {}",
            data.unwrap_or("DataNN"),
            project.display()
        )
    })
}

/// Allow cache-only diagnostics when no history exists. Ambiguous selections still fail.
pub fn locate_hdb_optional(project: &Path, data: Option<&str>) -> Result<Option<HdbLocation>> {
    let mut candidates = Vec::new();
    for entry in
        std::fs::read_dir(project).with_context(|| format!("reading {}", project.display()))?
    {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir()
            && name.starts_with("Data")
            && entry.path().join("hdata").is_dir()
            && data.is_none_or(|wanted| wanted.eq_ignore_ascii_case(&name))
        {
            candidates.push(entry.path());
        }
    }
    let data_dir = match candidates.len() {
        1 => candidates.remove(0),
        0 => return Ok(None),
        _ => bail!(
            "several operator stations keep history ({}); pick one by name",
            candidates
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let mut files = Vec::new();
    for folder in std::fs::read_dir(data_dir.join("hdata"))? {
        let folder = folder?.path();
        if !folder.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(&folder)? {
            let path = file?.path();
            let index = path
                .extension()
                .filter(|ext| ext.eq_ignore_ascii_case("hdb"))
                .and_then(|_| path.file_stem()?.to_str()?.parse::<u32>().ok());
            if let Some(index) = index {
                files.push((index, path));
            }
        }
    }
    files.sort();
    let config = Some(data_dir.join("his").join("hdb.cfg")).filter(|p| p.is_file());
    Ok(Some(HdbLocation {
        data_dir,
        files: files.into_iter().map(|(_, path)| path).collect(),
        config,
    }))
}

/// Read and decrypt `hdb.cfg`.
pub fn read_hdb_config(path: &Path) -> Result<HdbConfig> {
    let bytes = std::fs::read(path)?;
    let plain = if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
        crate::decode_project_file(&bytes)?
    } else {
        bytes
    };
    HdbConfig::parse(&plain).with_context(|| path.display().to_string())
}

/// First and last sample time (Unix seconds) from the 16-byte header of a day file, without
/// reading the 30+ MB body.
pub fn read_hdb_times(path: &Path) -> Result<(i64, i64)> {
    use std::io::Read;
    let mut header = [0u8; 16];
    std::fs::File::open(path)?.read_exact(&mut header)?;
    let at = |o: usize| i64::from(u32::from_le_bytes(header[o..o + 4].try_into().expect("4")));
    Ok((at(8), at(12)))
}

/// Series of several points merged across day files.
#[derive(Debug, Default)]
pub struct HdbLoad {
    pub series: BTreeMap<(u8, u16), HdbSeries>,
    /// Points whose last chunk was incomplete in a file (still being written), with the file.
    pub truncated: Vec<((u8, u16), PathBuf)>,
    /// Day files that could not be read or parsed, with the reason (they are skipped).
    pub skipped: Vec<(PathBuf, String)>,
}

/// Load the chunks of `wanted` points (`None` = every recorded point) from the day files
/// whose header times overlap `[from, to]`, merged in file order with [`HdbSeries::extend`]
/// (spans included, which the grid queries need). Unreadable files are reported in
/// [`HdbLoad::skipped`] instead of failing the whole load.
pub fn load_hdb_series(
    files: &[PathBuf],
    wanted: Option<&[(u8, u16)]>,
    from: Option<i64>,
    to: Option<i64>,
) -> HdbLoad {
    let mut load = HdbLoad::default();
    for path in files {
        let read = || -> Result<Option<HdbFile>> {
            let (first, last) = read_hdb_times(path)?;
            if from.is_some_and(|from| last < from) || to.is_some_and(|to| first > to) {
                return Ok(None);
            }
            Ok(Some(HdbFile::parse(std::fs::read(path)?)?))
        };
        let hdb = match read() {
            Ok(Some(hdb)) => hdb,
            Ok(None) => continue,
            Err(error) => {
                load.skipped.push((path.clone(), format!("{error:#}")));
                continue;
            }
        };
        let keys = wanted.map_or_else(|| hdb.points(), <[_]>::to_vec);
        for key in keys {
            let found = match hdb.series(key.0, key.1) {
                Ok(Some(found)) => found,
                Ok(None) => continue,
                Err(error) => {
                    load.skipped.push((path.clone(), format!("{error:#}")));
                    break;
                }
            };
            if found.truncated {
                load.truncated.push((key, path.clone()));
            }
            match load.series.entry(key) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(found);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    slot.get_mut().extend(found);
                }
            }
        }
    }
    load
}

/// Rows of one point on a `step` grid, clamped to the stored samples (the semantics of
/// `snet history query --step`): `kind = None` is the plain grid ([`query_grid`], gaps
/// longer than one sample period give no rows, or [`resample`] when `hold`), otherwise the
/// interval statistic. `from` / `to` default to the first / last stored sample.
pub fn grid_rows(
    series: &HdbSeries,
    from: Option<i64>,
    to: Option<i64>,
    step: i64,
    kind: Option<HdbAggregate>,
    hold: bool,
    max_rows: usize,
) -> Result<Vec<HdbSample>> {
    let (Some(first), Some(last)) = (series.samples.first(), series.samples.last()) else {
        return Ok(Vec::new());
    };
    let from = from.unwrap_or(first.time).max(first.time);
    let to = to.unwrap_or(last.time).min(last.time);
    if from > to {
        return Ok(Vec::new());
    }
    match kind {
        Some(kind) => aggregate(series, kind, from, to, step, max_rows),
        None if hold => resample(series, from, to, step),
        None => query_grid(series, from, to, step, max_rows),
    }
}

// ---------------------------------------------------------------------------------------
// Files next to the history database: Cfg/dl.db, Data63/His/Statistics.db
// ---------------------------------------------------------------------------------------

/// Station and packed index inside a raw InfoID, for the usual
/// record-point IDs (bits 28..31 clear). `None` for other ID classes.
pub fn info_id_point(info_id: u32) -> Option<(u8, u16)> {
    (info_id >> 28 == 0).then_some((((info_id >> 16) & 0x3F) as u8, info_id as u16))
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DisplayLimit {
    /// Raw InfoID of the point (see [`info_id_point`]).
    pub info_id: u32,
    /// First double of the record. Despite the field name this is the pen's **maximum**: the
    /// trend pen dialog passes the `Prop_Max` edit first and `Prop_Min` second (as seen in
    /// the saved pen settings); see [`DisplayLimit::max`]. The names stay for compatibility.
    pub low: f64,
    /// Second double of the record: the pen's minimum ([`DisplayLimit::min`]).
    pub high: f64,
}

impl DisplayLimit {
    /// The pen's maximum display value (first double on disk).
    pub fn max(&self) -> f64 {
        self.low
    }

    /// The pen's minimum display value (second double on disk).
    pub fn min(&self) -> f64 {
        self.high
    }
}

/// `<project>/Cfg/dl.db`, decrypted: the per-point display range a trend pen was last given.
/// Header 0x48 bytes (u32 revision, u32 count,
/// u64 project ID, u8 "has project ID"), then `count` records of u32 InfoID + 2 x f64.
#[derive(Clone, Debug, Serialize)]
pub struct DisplayLimits {
    pub revision: u32,
    /// Project the file belongs to; `None` when the file is not bound to a project.
    pub project_id: Option<u64>,
    pub entries: Vec<DisplayLimit>,
}

impl DisplayLimits {
    pub fn parse(plain: &[u8]) -> Result<Self> {
        ensure!(plain.len() >= 0x48, "dl.db header is truncated");
        let count = u32_at(plain, 4) as usize;
        let body = &plain[0x48..];
        ensure!(
            body.len() >= count * 0x14,
            "dl.db declares {count} records but holds {} bytes",
            body.len()
        );
        let entries = body
            .chunks_exact(0x14)
            .take(count)
            .map(|r| DisplayLimit {
                info_id: u32_at(r, 0),
                low: f64::from_le_bytes(r[4..12].try_into().expect("8 bytes")),
                high: f64::from_le_bytes(r[12..20].try_into().expect("8 bytes")),
            })
            .collect();
        Ok(Self {
            revision: u32_at(plain, 0),
            project_id: (plain[0x10] == 1)
                .then(|| u64::from_le_bytes(plain[8..16].try_into().expect("8 bytes"))),
            entries,
        })
    }

    pub fn get(&self, info_id: u32) -> Option<&DisplayLimit> {
        self.entries.iter().find(|e| e.info_id == info_id)
    }
}

/// InfoIDs of `<project>/Data63/His/Statistics.db` (plain file): the points the trend control
/// may query with the average mode when the range exceeds 90 days.
/// Header 0x108 bytes (u32 revision, u32 count, 0x100
/// bytes), then `count` records of 0x1BC bytes starting with the u32 InfoID; the rest of the
/// record (per-point options) is not decoded.
pub fn parse_statistics_ids(plain: &[u8]) -> Result<Vec<u32>> {
    ensure!(plain.len() >= 0x108, "Statistics.db header is truncated");
    let count = u32_at(plain, 4) as usize;
    let body = &plain[0x108..];
    ensure!(
        body.len() >= count * 0x1BC,
        "Statistics.db declares {count} records but holds {} bytes",
        body.len()
    );
    Ok(body
        .chunks_exact(0x1BC)
        .take(count)
        .map(|r| u32_at(r, 0))
        .collect())
}

/// Step-hold (or linear, for interpolated series) resampling on a fixed grid, the way the
/// vendor trend reader fills a query. Grid points before the first sample are skipped.
pub fn resample(series: &HdbSeries, from: i64, to: i64, step: i64) -> Result<Vec<HdbSample>> {
    ensure!(step > 0, "step must be positive");
    let samples = &series.samples;
    let mut out = Vec::new();
    let mut i = 0;
    let mut t = from;
    while t <= to {
        while i + 1 < samples.len() && samples[i + 1].time <= t {
            i += 1;
        }
        if let Some(current) = samples.get(i).filter(|s| s.time <= t) {
            let value = match samples.get(i + 1) {
                Some(next) if series.interpolate && next.time > current.time => {
                    let f = (t - current.time) as f64 / (next.time - current.time) as f64;
                    current.value + (next.value - current.value) * f
                }
                _ => current.value,
            };
            out.push(HdbSample {
                time: t,
                value,
                qs: current.qs,
            });
        }
        t = t.checked_add(step).context("time overflow")?;
    }
    apply_quality(series, &mut out);
    Ok(out)
}

// QS changes have their own timestamps, independent of value interpolation.
fn apply_quality(series: &HdbSeries, rows: &mut [HdbSample]) {
    if series.quality.is_empty() {
        return;
    }
    let mut next = 0;
    let mut span = 0;
    for row in rows {
        while span < series.spans.len() && series.spans[span].end < row.time {
            span += 1
        }
        while next < series.quality.len() && series.quality[next].time <= row.time {
            next += 1
        }
        if let Some(s) = series.spans.get(span).filter(|s| s.start <= row.time) {
            if next > 0 && series.quality[next - 1].time >= s.start {
                row.qs = Some(series.quality[next - 1].qs)
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Vendor query semantics
// ---------------------------------------------------------------------------------------

/// Output cursor of a grid query: rows are `(cursor, value)`; the
/// cursor moves by `step` per row; `emit` says whether the query may go on.
struct Grid {
    out: Vec<HdbSample>,
    cur: i64,
    to: i64,
    step: i64,
    max: usize,
}

impl Grid {
    fn emit(&mut self, value: f64, qs: Option<u16>) -> bool {
        if self.out.len() >= self.max {
            return false;
        }
        // The vendor reader works in f32 end to end.
        self.out.push(HdbSample {
            time: self.cur,
            value: f64::from(value as f32),
            qs,
        });
        self.cur += self.step;
        self.cur <= self.to
    }

    fn finished(&self) -> bool {
        self.out.len() >= self.max || self.cur > self.to
    }
}

/// Fixed-step data query as the vendor's history query answers it, over the chunks of
/// `series` (append later day files with
/// [`HdbSeries::extend`]). One row per `step` seconds from `from` while `<= to`, at most
/// `max_points` rows.
///
/// * At a grid time the row holds the last stored sample at or before it (step hold); for
///   chunks of value type 1 the value between two samples further apart than one slot is
///   linearly interpolated. A grid time before the first sample of a chunk takes that sample.
/// * A gap between chunks of more than one sample period produces **no rows**: the grid jumps
///   to the first grid time inside the next chunk. A gap of at most one period repeats the
///   last row's value and QS.
/// * Nothing is extended past the last sample on disk. (The vendor also appends the
///   not-yet-flushed tail from the service's shared memory, which is not available offline.)
/// * Values are rounded to `f32`; each row carries the QS of the sample it was taken from.
pub fn query_grid(
    series: &HdbSeries,
    from: i64,
    to: i64,
    step: i64,
    max_points: usize,
) -> Result<Vec<HdbSample>> {
    ensure!(step > 0, "step must be positive");
    let mut g = Grid {
        out: Vec::new(),
        cur: from,
        to,
        step,
        max: max_points,
    };
    for span in &series.spans {
        if g.finished() {
            break;
        }
        if span.end < g.cur {
            continue;
        }
        if span.start >= to.saturating_add(step) {
            break;
        }
        let s = &series.samples[span.first..span.first + span.len];
        if g.cur < span.start {
            match g.out.last().copied() {
                Some(last) if span.start - g.cur <= span.dt => {
                    while g.cur < span.start {
                        if !g.emit(last.value, last.qs) {
                            break;
                        }
                    }
                }
                _ => {
                    g.cur += (span.start - g.cur) / step * step;
                    if g.cur < span.start {
                        g.cur += step;
                    }
                }
            }
        }
        if g.cur > span.end || g.finished() {
            continue;
        }
        let mut i = 0;
        while i < s.len() {
            let ts = s[i].time;
            if ts < g.cur {
                i += 1;
                continue;
            }
            // A later sample outside the window still determines the slope
            // inside a linear chunk. The grid limits emission to the window.
            let (value, qs) = if i == 0 || ts == g.cur {
                (s[i].value, s[i].qs)
            } else {
                let prev = &s[i - 1];
                if span.linear && ts - prev.time >= 2 * span.dt {
                    let frac = (g.cur - prev.time) as f32 / (ts - prev.time) as f32;
                    let (a, b) = (prev.value as f32, s[i].value as f32);
                    (f64::from((b - a) * frac + a), prev.qs)
                } else {
                    (prev.value, prev.qs)
                }
            };
            if !g.emit(value, qs) {
                break;
            }
            if ts < g.cur {
                i += 1;
            }
        }
    }
    apply_quality(series, &mut g.out);
    Ok(g.out)
}

/// The interval statistics of the vendor's aggregate query modes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HdbAggregate {
    /// Mean of the per-slot values of the interval (every slot of every chunk counts, change
    /// points are expanded to slots first). Row time: interval start. Intervals without slots
    /// give no row.
    Average,
    /// Largest stored sample inside the interval. Row time: the time of that sample.
    Max,
    /// Smallest stored sample inside the interval. Row time: the time of that sample.
    Min,
    /// First slot value minus last slot value of the interval. Row time: interval start.
    PreSpan,
    /// Last slot value minus first slot value of the interval. Row time: interval start.
    NextSpan,
}

/// Per-slot values (change points expanded: step hold, or linear for type-1 chunks) of every
/// chunk, restricted to `[from, until]`.
fn expand_slots(series: &HdbSeries, from: i64, until: i64) -> Vec<(i64, f32)> {
    let mut out = Vec::new();
    for span in &series.spans {
        if span.end < from || span.start > until {
            continue;
        }
        let s = &series.samples[span.first..span.first + span.len];
        let dt = span.dt.max(1);
        for (j, sample) in s.iter().enumerate() {
            let (t, v) = (sample.time, sample.value as f32);
            match s.get(j + 1) {
                Some(next) => {
                    let (t1, v1) = (next.time, next.value as f32);
                    let mut at = t;
                    while at < t1 {
                        let value = if span.linear && t1 - t > dt {
                            let frac = ((at - t) / dt) as f32 / ((t1 - t) / dt) as f32;
                            (v1 - v) * frac + v
                        } else {
                            v
                        };
                        if at >= from && at <= until {
                            out.push((at, value));
                        }
                        at += dt;
                    }
                }
                None => {
                    if t >= from && t <= until {
                        out.push((t, v));
                    }
                }
            }
        }
    }
    out
}

/// Interval statistics over the grid `from, from + step, ...` (intervals `[t, t + step)`), at
/// most `max_points` rows. See [`HdbAggregate`] for what each mode returns.
///
/// Aggregate query model for average, max, min and span differences.
/// Sums use `f32`. A positive mean below 1e-10 is flushed to 0. The rules
/// need independent validation, especially at chunk boundaries and in the
/// final partial interval.
pub fn aggregate(
    series: &HdbSeries,
    kind: HdbAggregate,
    from: i64,
    to: i64,
    step: i64,
    max_points: usize,
) -> Result<Vec<HdbSample>> {
    ensure!(step > 0, "step must be positive");
    let until = to.saturating_add(step) - 1;
    let mut out: Vec<HdbSample> = Vec::new();
    let row = |time: i64, value: f32| HdbSample {
        time,
        value: f64::from(value),
        qs: None,
    };
    match kind {
        HdbAggregate::Average | HdbAggregate::PreSpan | HdbAggregate::NextSpan => {
            let mut cur = from;
            let (mut sum, mut count) = (0f32, 0u32);
            let (mut first, mut last) = (0f32, 0f32);
            let flush = |out: &mut Vec<HdbSample>,
                         cur: i64,
                         sum: f32,
                         count: u32,
                         first: f32,
                         last: f32| {
                if count == 0 {
                    return;
                }
                let value = match kind {
                    HdbAggregate::Average => {
                        let mean = (f64::from(sum) / f64::from(count)) as f32;
                        if mean > 0.0 && f64::from(sum) < 1e-10 {
                            0.0
                        } else {
                            mean
                        }
                    }
                    HdbAggregate::PreSpan => first - last,
                    _ => last - first,
                };
                out.push(row(cur, value));
            };
            for (t, v) in expand_slots(series, from, until) {
                while cur + step <= t {
                    flush(&mut out, cur, sum, count, first, last);
                    (sum, count) = (0.0, 0);
                    cur += step;
                    if out.len() >= max_points || cur > to {
                        return Ok(out);
                    }
                    if cur + step <= t {
                        // Empty intervals produce nothing: jump to the interval holding `t`.
                        cur += (t - cur) / step * step;
                    }
                }
                if count == 0 {
                    first = v;
                }
                last = v;
                sum += v;
                count += 1;
            }
            if out.len() < max_points && cur <= to {
                flush(&mut out, cur, sum, count, first, last);
            }
        }
        HdbAggregate::Max | HdbAggregate::Min => {
            let better = |candidate: f32, best: f32| match kind {
                HdbAggregate::Max => candidate > best,
                _ => candidate < best,
            };
            let mut cur = from;
            let mut best: Option<(i64, f32)> = None;
            let mut previous: Option<f32> = None;
            for span in &series.spans {
                if span.end < from {
                    continue;
                }
                if span.start > until {
                    break;
                }
                let s = &series.samples[span.first..span.first + span.len];
                for (j, sample) in s.iter().enumerate() {
                    let (t, v) = (sample.time, sample.value as f32);
                    if t < cur {
                        previous = Some(v);
                        continue;
                    }
                    if t > until {
                        break;
                    }
                    while cur + step <= t {
                        match best.take() {
                            Some((time, value)) => out.push(row(time, value)),
                            // Inside a chunk an interval without samples keeps the held value.
                            None if j > 0 => {
                                if let Some(held) = previous {
                                    out.push(row(cur, held));
                                }
                            }
                            None => {}
                        }
                        cur += step;
                        if out.len() >= max_points || cur > to {
                            return Ok(out);
                        }
                        if j == 0 && cur + step <= t {
                            // A hole before the chunk: no rows, jump to the interval holding t.
                            cur += (t - cur) / step * step;
                        }
                    }
                    match best {
                        Some((_, b)) if !better(v, b) => {}
                        _ => best = Some((t, v)),
                    }
                    previous = Some(v);
                }
            }
            if let Some((time, value)) = best {
                if out.len() < max_points && cur <= to {
                    out.push(row(time, value));
                }
            }
        }
    }
    Ok(out)
}

fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    GBK.decode(&bytes[..end]).0.trim().to_owned()
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn i32_at(b: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn f32_at(b: &[u8], at: usize) -> f32 {
    f32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a synthetic UW00 file holding the given chunk chains.
    fn build(base: u32, last: u32, points: &[(u8, u16, Vec<Vec<u8>>)]) -> Vec<u8> {
        let mut data = Vec::new();
        let mut first = vec![(0usize, 0u32); 0];
        for (station, index, chunks) in points {
            let slot = usize::from(*station) * SLOTS_PER_STATION + usize::from(*index);
            first.push((slot, data.len() as u32));
            for (n, chunk) in chunks.iter().enumerate() {
                data.extend_from_slice(chunk);
                let next: i32 = if n + 1 == chunks.len() { -1 } else { 0 };
                data.extend_from_slice(&next.to_le_bytes());
            }
        }
        let mut file = vec![0xFF; DATA];
        file[..4].copy_from_slice(MAGIC_UW00);
        file[4..8].copy_from_slice(&base.to_le_bytes());
        file[8..12].copy_from_slice(&base.to_le_bytes());
        file[12..16].copy_from_slice(&last.to_le_bytes());
        file[DATA_LEN_AT..DATA_LEN_AT + 4].copy_from_slice(&(data.len() as u32).to_le_bytes());
        for (slot, offset) in first {
            file[FIRST_TABLE + 4 * slot..][..4].copy_from_slice(&offset.to_le_bytes());
        }
        file.extend_from_slice(&data);
        file
    }

    fn chunk(t0: i32, n: u8, kind: u8, values: &[f32], slots: &[u8], qs: &[(u16, u8)]) -> Vec<u8> {
        chunk_dt(t0, 1, n, kind, values, slots, qs)
    }

    fn chunk_dt(
        t0: i32,
        dt: i32,
        n: u8,
        kind: u8,
        values: &[f32],
        slots: &[u8],
        qs: &[(u16, u8)],
    ) -> Vec<u8> {
        let mut c = Vec::new();
        c.extend_from_slice(&t0.to_le_bytes());
        c.extend_from_slice(&dt.to_le_bytes());
        c.extend_from_slice(&[n, values.len() as u8, kind | 0x40, qs.len() as u8]);
        for v in values {
            if kind == 2 {
                c.push(*v as u8);
            } else {
                c.extend_from_slice(&v.to_le_bytes());
            }
        }
        c.extend_from_slice(slots);
        for (q, _) in qs {
            c.extend_from_slice(&q.to_le_bytes());
        }
        c.extend(qs.iter().map(|(_, s)| *s));
        c
    }

    #[test]
    fn walks_chunk_chain_with_slots_and_qs_runs() {
        let a = chunk(
            0,
            200,
            3,
            &[27.0, 27.5, 27.5],
            &[0, 104, 199],
            &[(4, 0), (0x44, 100)],
        );
        let b = chunk(200, 3, 3, &[28.0, 28.0], &[0, 2], &[(4, 0)]);
        let d = chunk(0, 200, 2, &[0.0, 1.0, 1.0], &[0, 10, 199], &[(0x204, 0)]);
        let file = build(
            1_794_311_718,
            1_794_311_718 + 202,
            &[(0, 39, vec![a, b]), (0, 600, vec![d])],
        );
        let hdb = HdbFile::parse(file).unwrap();
        assert_eq!(hdb.points(), vec![(0, 39), (0, 600)]);
        let s = hdb.series(0, 39).unwrap().unwrap();
        assert_eq!(
            s.quality
                .iter()
                .map(|q| (q.time - hdb.base, q.qs))
                .collect::<Vec<_>>(),
            vec![(0, 4), (100, 0x44), (200, 4)]
        );
        let rows = query_grid(&s, hdb.base + 99, hdb.base + 101, 1, 3).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.qs).collect::<Vec<_>>(),
            [Some(4), Some(0x44), Some(0x44)]
        );
        assert_eq!(s.chunks, 2);
        assert!(!s.truncated);
        assert_eq!(s.encoding, HdbEncoding::Float32);
        let got: Vec<_> = s
            .samples
            .iter()
            .map(|x| (x.time - hdb.base, x.value, x.qs))
            .collect();
        assert_eq!(
            got,
            vec![
                (0, 27.0, Some(4)),
                (104, 27.5, Some(0x44)),
                (199, 27.5, Some(0x44)),
                (200, 28.0, Some(4)),
                (202, 28.0, Some(4)),
            ]
        );
        let digital = hdb.series(0, 600).unwrap().unwrap();
        assert_eq!(digital.encoding, HdbEncoding::Byte);
        assert_eq!(digital.samples[1].value, 1.0);
        assert!(hdb.series(0, 1).unwrap().is_none());
    }

    #[test]
    fn truncated_tail_keeps_complete_chunks() {
        let a = chunk(0, 200, 3, &[1.0, 1.0], &[0, 199], &[(4, 0)]);
        let mut file = build(100, 300, &[(0, 0, vec![a.clone(), a])]);
        // Declare the full data length but cut the second chunk short.
        file.truncate(file.len() - 10);
        let len = (file.len() - DATA) as u32;
        file[DATA_LEN_AT..DATA_LEN_AT + 4].copy_from_slice(&len.to_le_bytes());
        let s = HdbFile::parse(file).unwrap().series(0, 0).unwrap().unwrap();
        assert!(s.truncated);
        assert_eq!(s.chunks, 1);
    }

    #[test]
    fn rejects_short_files_and_bad_slots() {
        let mut old = vec![0; 16];
        old[..4].copy_from_slice(MAGIC_UWIN);
        let error = HdbFile::parse(old)
            .err()
            .expect("short old layout rejected");
        assert!(error.to_string().contains("truncated"));
        let bad = chunk(0, 200, 3, &[1.0, 1.0], &[0, 150], &[]);
        let hdb = HdbFile::parse(build(0, 0, &[(0, 0, vec![bad])])).unwrap();
        assert!(hdb.series(0, 0).is_err());
    }

    #[test]
    fn resamples_step_and_linear() {
        let mut series = HdbSeries {
            station: 0,
            packed_index: 0,
            encoding: HdbEncoding::Float32,
            interpolate: false,
            chunks: 1,
            truncated: false,
            samples: vec![
                HdbSample {
                    time: 10,
                    value: 1.0,
                    qs: None,
                },
                HdbSample {
                    time: 20,
                    value: 3.0,
                    qs: None,
                },
            ],
            quality: Vec::new(),
            spans: Vec::new(),
        };
        let step: Vec<_> = resample(&series, 5, 25, 5)
            .unwrap()
            .iter()
            .map(|s| (s.time, s.value))
            .collect();
        assert_eq!(step, vec![(10, 1.0), (15, 1.0), (20, 3.0), (25, 3.0)]);
        series.interpolate = true;
        assert_eq!(resample(&series, 15, 15, 1).unwrap()[0].value, 2.0);
    }

    #[test]
    fn parses_config_groups_periods_and_points() {
        let mut plain = vec![0u8; CFG_POINTS_AT + 2 * CFG_POINT_LEN];
        plain[0..4].copy_from_slice(&856u32.to_le_bytes());
        plain[4..8].copy_from_slice(&2u32.to_le_bytes());
        plain[0x118] = 2;
        let p1 = CFG_HEADER + CFG_PERIOD_LEN;
        plain[p1..p1 + 2].copy_from_slice(&[1, 5]);
        plain[p1 + 4..p1 + 8].copy_from_slice(&1u32.to_le_bytes());
        plain[p1 + 8..p1 + 12].copy_from_slice(&2u32.to_le_bytes());
        let g2 = CFG_HEADER + CFG_PERIODS * CFG_PERIOD_LEN + 2 * CFG_GROUP_LEN;
        plain[g2..g2 + 2].copy_from_slice(&[1, 1]);
        plain[g2 + 4..g2 + 8].copy_from_slice(&2u32.to_le_bytes());
        plain[g2 + 8..g2 + 16].copy_from_slice(b"Front_AI");
        for (n, id) in [32u16, 39].iter().enumerate() {
            let r = CFG_POINTS_AT + n * CFG_POINT_LEN;
            plain[r + 2..r + 4].copy_from_slice(&id.to_le_bytes());
            plain[r + 4..r + 7].copy_from_slice(&[1, 2, 1]);
        }
        let cfg = HdbConfig::parse(&plain).unwrap();
        assert_eq!(cfg.periods.len(), 1);
        assert_eq!(cfg.periods[0].seconds, 1);
        assert_eq!(cfg.groups[0].name, "Front_AI");
        assert_eq!(cfg.group_counts()[&2], cfg.groups[0].points);
        assert_eq!(cfg.points[1].packed_index, 39);
        plain.pop();
        assert!(HdbConfig::parse(&plain).is_err());
    }

    fn one_point(chunks: Vec<Vec<u8>>) -> HdbSeries {
        let hdb = HdbFile::parse(build(1000, 0, &[(0, 7, chunks)])).unwrap();
        hdb.series(0, 7).unwrap().unwrap()
    }

    fn rows(rows: &[HdbSample]) -> Vec<(i64, f64)> {
        rows.iter().map(|s| (s.time, s.value)).collect()
    }

    #[test]
    fn records_chunk_spans_and_clamps_201_slots() {
        let a = chunk(0, 10, 3, &[1.0, 3.0, 3.0], &[0, 5, 9], &[]);
        // N = 201, M = 3: the sample in slot 200 is dropped, the chunk ends at slot 199.
        let b = chunk(20, 201, 3, &[1.0, 2.0, 3.0], &[0, 100, 200], &[]);
        // N = 201, M = 2: one sample is left, the reader duplicates it into slot 200.
        let c = chunk(300, 201, 3, &[5.0, 9.0], &[0, 200], &[]);
        let s = one_point(vec![a, b, c]);
        assert_eq!(s.chunks, 3);
        assert_eq!(
            s.spans
                .iter()
                .map(|x| (x.start, x.end, x.len))
                .collect::<Vec<_>>(),
            vec![(1000, 1009, 3), (1020, 1219, 2), (1300, 1499, 2)]
        );
        assert_eq!(s.spans[1].first, 3);
        let tail: Vec<_> = s.samples[5..].iter().map(|x| (x.time, x.value)).collect();
        assert_eq!(tail, vec![(1300, 5.0), (1500, 5.0)]);
        // K larger than N is rejected like the vendor reader does.
        let mut bad = chunk(
            0,
            3,
            3,
            &[1.0, 1.0],
            &[0, 2],
            &[(4, 0), (4, 1), (4, 2), (4, 2)],
        );
        bad[11] = 4;
        let hdb = HdbFile::parse(build(0, 0, &[(0, 0, vec![bad])])).unwrap();
        assert!(hdb.series(0, 0).is_err());
    }

    #[test]
    fn grid_query_holds_values_and_skips_gaps() {
        let a = chunk(0, 10, 3, &[1.0, 3.0, 3.0], &[0, 5, 9], &[(4, 0)]);
        let b = chunk(20, 5, 3, &[7.0, 7.0], &[0, 4], &[(0x44, 0)]);
        let s = one_point(vec![a, b]);
        let q = query_grid(&s, 1000, 1030, 1, 100).unwrap();
        let times: Vec<_> = q.iter().map(|r| r.time).collect();
        assert_eq!(
            times,
            [
                1000, 1001, 1002, 1003, 1004, 1005, 1006, 1007, 1008, 1009, 1020, 1021, 1022, 1023,
                1024
            ]
        );
        assert_eq!(q[4].value, 1.0);
        assert_eq!(q[5].value, 3.0);
        assert_eq!((q[0].qs, q[14].qs), (Some(4), Some(0x44)));
        // Coarser grid: the jump over the hole lands on a grid time inside the next chunk.
        let q = query_grid(&s, 1000, 1030, 4, 100).unwrap();
        assert_eq!(
            rows(&q),
            vec![
                (1000, 1.0),
                (1004, 1.0),
                (1008, 3.0),
                (1020, 7.0),
                (1024, 7.0)
            ]
        );
        // `to` and `max_points` cut the query.
        assert_eq!(query_grid(&s, 1000, 1003, 1, 100).unwrap().len(), 4);
        assert_eq!(query_grid(&s, 1000, 1030, 1, 2).unwrap().len(), 2);
        // A start inside the data and a start before it.
        assert_eq!(
            rows(&query_grid(&s, 1008, 1009, 1, 9).unwrap()),
            vec![(1008, 3.0), (1009, 3.0)]
        );
        assert_eq!(query_grid(&s, 900, 1001, 1, 100).unwrap()[0].time, 1000);
        assert!(query_grid(&s, 0, 10, 0, 1).is_err());
    }

    #[test]
    fn grid_query_repeats_the_last_row_over_a_gap_of_one_period() {
        let a = chunk(0, 10, 3, &[1.0, 3.0, 3.0], &[0, 5, 9], &[(4, 0)]);
        // Slot 10 is missing: a hole of exactly one period (1 s) is held, not skipped.
        let b = chunk(11, 3, 3, &[7.0, 7.0], &[0, 2], &[(4, 0)]);
        let s = one_point(vec![a, b]);
        let q = query_grid(&s, 1000, 1020, 1, 100).unwrap();
        assert_eq!(q.len(), 14);
        assert_eq!((q[10].time, q[10].value), (1010, 3.0));
        assert_eq!((q[11].time, q[11].value), (1011, 7.0));
    }

    #[test]
    fn grid_query_interpolates_type_one_chunks() {
        let s = one_point(vec![chunk(0, 11, 1, &[0.0, 10.0], &[0, 10], &[])]);
        assert!(s.spans[0].linear);
        assert_eq!(
            rows(&query_grid(&s, 1000, 1010, 5, 10).unwrap()),
            vec![(1000, 0.0), (1005, 5.0), (1010, 10.0)]
        );
        assert_eq!(query_grid(&s, 1000, 1010, 1, 20).unwrap()[3].value, 3.0);
        assert_eq!(
            rows(&query_grid(&s, 1002, 1004, 1, 10).unwrap()),
            vec![(1002, 2.0), (1003, 3.0), (1004, 4.0)]
        );
        // Neighbouring slots are not interpolated (nothing in between to fill).
        let adjacent = one_point(vec![chunk(0, 4, 1, &[1.0, 2.0, 4.0], &[0, 1, 3], &[])]);
        let q = query_grid(&adjacent, 1000, 1003, 1, 10).unwrap();
        assert_eq!(
            rows(&q),
            vec![(1000, 1.0), (1001, 2.0), (1002, 3.0), (1003, 4.0)]
        );
    }

    #[test]
    fn extending_a_series_keeps_span_offsets() {
        let mut all = one_point(vec![chunk(0, 3, 3, &[1.0, 1.0], &[0, 2], &[])]);
        all.extend(one_point(vec![chunk(3, 3, 3, &[2.0, 2.0], &[0, 2], &[])]));
        assert_eq!(all.chunks, 2);
        assert_eq!(all.spans[1].first, 2);
        let q = query_grid(&all, 1000, 1005, 1, 10).unwrap();
        assert_eq!(
            rows(&q),
            vec![
                (1000, 1.0),
                (1001, 1.0),
                (1002, 1.0),
                (1003, 2.0),
                (1004, 2.0),
                (1005, 2.0)
            ]
        );
    }

    #[test]
    fn interval_statistics() {
        let a = chunk(0, 4, 3, &[1.0, 3.0], &[0, 3], &[]);
        let b = chunk(20, 2, 3, &[9.0, 9.0], &[0, 1], &[]);
        let s = one_point(vec![a, b]);
        let one = |kind, step| rows(&aggregate(&s, kind, 1000, 1030, step, 100).unwrap());
        // Slots 1000..=1003 hold 1, 1, 1, 3.
        assert_eq!(
            one(HdbAggregate::Average, 4),
            vec![(1000, 1.5), (1020, 9.0)]
        );
        assert_eq!(
            rows(&aggregate(&s, HdbAggregate::Average, 1000, 1003, 2, 100).unwrap()),
            vec![(1000, 1.0), (1002, 2.0)]
        );
        assert_eq!(
            one(HdbAggregate::PreSpan, 4),
            vec![(1000, -2.0), (1020, 0.0)]
        );
        assert_eq!(
            one(HdbAggregate::NextSpan, 4),
            vec![(1000, 2.0), (1020, 0.0)]
        );
        // Max / Min report the time of the sample that wins; empty stretches give no rows.
        assert_eq!(one(HdbAggregate::Max, 4), vec![(1003, 3.0), (1020, 9.0)]);
        assert_eq!(one(HdbAggregate::Min, 4), vec![(1000, 1.0), (1020, 9.0)]);
        assert_eq!(
            aggregate(&s, HdbAggregate::Average, 1000, 1030, 4, 1)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn interval_statistics_hold_over_quiet_intervals_and_expand_linear_chunks() {
        let quiet = one_point(vec![chunk(0, 10, 3, &[1.0, 2.0], &[0, 9], &[])]);
        let q = aggregate(&quiet, HdbAggregate::Max, 1000, 1010, 2, 100).unwrap();
        assert_eq!(
            q.iter().map(|r| r.time).collect::<Vec<_>>(),
            [1000, 1002, 1004, 1006, 1009]
        );
        let ramp = one_point(vec![chunk(0, 5, 1, &[0.0, 4.0], &[0, 4], &[])]);
        // Slots 0, 1, 2, 3, 4 of the interpolated chunk: mean 2.
        let q = aggregate(&ramp, HdbAggregate::Average, 1000, 1004, 5, 10).unwrap();
        assert_eq!(rows(&q), vec![(1000, 2.0)]);
    }

    /// Build a synthetic old-layout file: `(block, cell, chunk)` per point.
    fn build_uwin(points: &[(usize, usize, Vec<u8>)]) -> Vec<u8> {
        let mut file = vec![0xFF; UWIN_DATA];
        file[..4].copy_from_slice(MAGIC_UWIN);
        file[4..8].copy_from_slice(&1000u32.to_le_bytes());
        let mut data = Vec::new();
        for (block, cell, chunk) in points {
            let at = UWIN_FIRST_TABLE + block * UWIN_BLOCK_BYTES + 4 * cell;
            file[at..at + 4].copy_from_slice(&(data.len() as u32).to_le_bytes());
            data.extend_from_slice(chunk);
            data.extend_from_slice(&(-1i32).to_le_bytes());
        }
        file.extend_from_slice(&data);
        file
    }

    #[test]
    fn reads_the_old_uwin_layout() {
        let a = chunk(0, 3, 3, &[4.0, 6.0], &[0, 2], &[(4, 0)]);
        let b = chunk(0, 2, 2, &[0.0, 1.0], &[0, 1], &[(0, 0)]);
        let file = build_uwin(&[(3, 5, a), (64, 7, b)]);
        let hdb = HdbFile::parse(file).unwrap();
        assert_eq!(hdb.layout, HdbLayout::Uwin);
        assert_eq!(hdb.base, 1000);
        assert_eq!(hdb.points(), vec![(3, 5), (62, 0x2007)]);
        let s = hdb.series(3, 5).unwrap().unwrap();
        assert_eq!(rows(&s.samples), vec![(1000, 4.0), (1002, 6.0)]);
        assert_eq!(s.samples[0].qs, Some(4));
        let d = hdb.series(62, 0x2007).unwrap().unwrap();
        assert_eq!(d.encoding, HdbEncoding::Byte);
        assert_eq!(d.samples[1].value, 1.0);
        assert!(hdb.series(3, 6).unwrap().is_none());
        assert_eq!(hdb.writer_tail(3, 5), None);
    }

    #[test]
    fn exposes_the_writer_tail_table() {
        let chunks = vec![chunk(0, 3, 3, &[1.0, 1.0], &[0, 2], &[])];
        let mut file = build(1000, 1010, &[(0, 7, chunks)]);
        assert_eq!(
            HdbFile::parse(file.clone()).unwrap().writer_tail(0, 7),
            None
        );
        file[0x10 + 4 * 7..][..4].copy_from_slice(&0x1Cu32.to_le_bytes());
        let hdb = HdbFile::parse(file).unwrap();
        assert_eq!(hdb.writer_tail(0, 7), Some(0x1C));
        assert_eq!(hdb.first_chunk_offset(0, 7), Some(0));
    }

    #[test]
    fn point_config_flags_and_period_helpers() {
        let mut plain = vec![0u8; CFG_POINTS_AT + CFG_POINT_LEN];
        plain[4..8].copy_from_slice(&1u32.to_le_bytes());
        plain[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        plain[0x118] = 2;
        // Period 0 (0 s, precision type) with one group, period 1 (10 s) with two.
        plain[CFG_HEADER..CFG_HEADER + 2].copy_from_slice(&[1, 1]);
        let p1 = CFG_HEADER + CFG_PERIOD_LEN;
        plain[p1..p1 + 2].copy_from_slice(&[1, 2]);
        plain[p1 + 4..p1 + 8].copy_from_slice(&10u32.to_le_bytes());
        let r = CFG_POINTS_AT;
        plain[r + 4..r + 7].copy_from_slice(&[1, 2, 1]);
        plain[r + 8..r + 12].copy_from_slice(&0.5f32.to_le_bytes());
        let cfg = HdbConfig::parse(&plain).unwrap();
        assert_eq!(cfg.file_keep, None);
        assert_eq!(cfg.layout, HdbCfgLayout::Sparse);
        assert!(cfg.periods[0].is_precision_type());
        assert_eq!(
            (cfg.periods[0].slot_seconds(), cfg.periods[1].slot_seconds()),
            (1, 10)
        );
        assert_eq!(cfg.periods[1].groups(), 2);
        let point = &cfg.points[0];
        assert!(point.qs_follow());
        assert_eq!(point.analog_compression(), HdbCompression::Deadband(0.5));
        assert_eq!(cfg.slot_seconds(point), 10);
        plain[8..12].copy_from_slice(&3u32.to_le_bytes());
        plain[r + 8..r + 12].copy_from_slice(&0.0f32.to_le_bytes());
        plain[r + 6] = 0;
        let cfg = HdbConfig::parse(&plain).unwrap();
        assert_eq!(cfg.file_keep, Some(3));
        assert!(!cfg.points[0].qs_follow());
        assert_eq!(
            cfg.points[0].analog_compression(),
            HdbCompression::ChangeOnly
        );
    }

    #[test]
    fn parses_dense_config_tables_of_older_versions() {
        let mut plain = vec![0u8; CFG_DENSE_LEGACY_LEN];
        plain[0x118] = 1;
        // Station 3, group 0, index 5; station 62, group nibble 2, index 9.
        for (block, index, group) in [(3usize, 5usize, 2u8), (62 + 2, 9, 3)] {
            let at = CFG_POINTS_AT + block * CFG_DENSE_BLOCK + index * CFG_DENSE_RECORD;
            plain[at..at + 4].copy_from_slice(&[1, 1, group, 1]);
            plain[at + 4..at + 8].copy_from_slice(&0.25f32.to_le_bytes());
        }
        let cfg = HdbConfig::parse(&plain).unwrap();
        assert_eq!(cfg.layout, HdbCfgLayout::DenseLegacy);
        let got: Vec<_> = cfg
            .points
            .iter()
            .map(|p| (p.station, p.packed_index, p.group, p.precision))
            .collect();
        assert_eq!(got, vec![(3, 5, 2, 0.25), (62, 0x2009, 3, 0.25)]);
        assert!(cfg.points.iter().all(HdbPointConfig::qs_follow));
        plain.pop();
        assert!(HdbConfig::parse(&plain).is_err());
        let mut newer = vec![0u8; CFG_POINTS_AT];
        newer[0x118] = 3;
        assert!(HdbConfig::parse(&newer).is_err());
    }

    #[test]
    fn parses_display_limits_and_statistics_lists() {
        let mut dl = vec![0u8; 0x48];
        dl[0..4].copy_from_slice(&3u32.to_le_bytes());
        dl[4..8].copy_from_slice(&2u32.to_le_bytes());
        dl[8..16].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        dl[0x10] = 1;
        for (id, low, high) in [(0x0140_0071u32, 0.0f64, 100.0f64), (0x0140_0072, -5.5, 5.5)] {
            dl.extend_from_slice(&id.to_le_bytes());
            dl.extend_from_slice(&low.to_le_bytes());
            dl.extend_from_slice(&high.to_le_bytes());
        }
        let limits = DisplayLimits::parse(&dl).unwrap();
        assert_eq!(limits.project_id, Some(0x1122_3344_5566_7788));
        assert_eq!(
            limits.get(0x0140_0072).map(|l| (l.low, l.high)),
            Some((-5.5, 5.5))
        );
        assert!(limits.get(1).is_none());
        dl[0x10] = 0;
        assert_eq!(DisplayLimits::parse(&dl).unwrap().project_id, None);
        dl.truncate(dl.len() - 1);
        assert!(DisplayLimits::parse(&dl).is_err());
        assert_eq!(info_id_point(0x0140_0071), Some((0, 0x71)));
        assert_eq!(info_id_point(0x0145_8005), Some((5, 0x8005)));
        assert_eq!(info_id_point(0x4000_0001), None);

        let mut stat = vec![0u8; 0x108];
        stat[4..8].copy_from_slice(&2u32.to_le_bytes());
        for id in [0x0140_0071u32, 0x0140_0099] {
            let mut record = vec![0u8; 0x1BC];
            record[..4].copy_from_slice(&id.to_le_bytes());
            stat.extend(record);
        }
        assert_eq!(
            parse_statistics_ids(&stat).unwrap(),
            vec![0x0140_0071, 0x0140_0099]
        );
        stat.pop();
        assert!(parse_statistics_ids(&stat).is_err());
    }

    /// A project folder with two history stations' worth of day files.
    fn project_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("snet-hdb-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn locates_loads_and_grids_across_day_files() {
        let root = project_dir("load");
        let hdata = root.join("Data63").join("hdata").join("0");
        std::fs::create_dir_all(&hdata).unwrap();
        // File 1 (day 1): 0..10 s; file 2: 10..20 s; file 9 (file 10 sorts after 9 by number).
        let day1 = build(
            1000,
            1010,
            &[(0, 7, vec![chunk(0, 10, 3, &[1.0, 2.0], &[0, 9], &[(4, 0)])])],
        );
        let day2 = build(
            1010,
            1020,
            &[
                (0, 7, vec![chunk(0, 10, 3, &[3.0, 4.0], &[0, 9], &[(4, 0)])]),
                (0, 8, vec![chunk(0, 10, 3, &[9.0, 9.0], &[0, 9], &[])]),
            ],
        );
        std::fs::write(hdata.join("10.hdb"), &day2).unwrap();
        std::fs::write(hdata.join("2.hdb"), &day1).unwrap();
        std::fs::write(hdata.join("notes.txt"), b"x").unwrap();

        let location = locate_hdb(&root, None).unwrap();
        assert_eq!(location.files.len(), 2);
        assert!(location.files[0].ends_with("2.hdb"), "sorted by number");
        assert!(location.config.is_none());
        assert!(locate_hdb(&root, Some("Data01")).is_err());
        assert_eq!(read_hdb_times(&location.files[1]).unwrap(), (1010, 1020));

        // Both files: one merged series with two spans.
        let all = load_hdb_series(&location.files, Some(&[(0, 7), (0, 99)]), None, None);
        assert_eq!(all.series.len(), 1);
        assert!(all.skipped.is_empty() && all.truncated.is_empty());
        let merged = &all.series[&(0, 7)];
        assert_eq!(merged.spans.len(), 2);
        assert_eq!(merged.samples.len(), 4);
        // No point list: every recorded point.
        assert_eq!(
            load_hdb_series(&location.files, None, None, None)
                .series
                .len(),
            2
        );

        // A range inside day 2 skips day 1 by its header times.
        let late = load_hdb_series(&location.files, Some(&[(0, 7)]), Some(1015), Some(1030));
        assert_eq!(late.series[&(0, 7)].spans.len(), 1);
        assert_eq!(late.series[&(0, 7)].samples[0].value, 3.0);
        let none = load_hdb_series(&location.files, Some(&[(0, 7)]), Some(2000), None);
        assert!(none.series.is_empty());

        // Grid: clamps to the stored samples; hold repeats, plain grid does too within a period.
        let rows = grid_rows(merged, None, None, 5, None, false, 100).unwrap();
        assert_eq!(rows.first().map(|s| s.time), Some(1000));
        assert_eq!(rows.last().map(|s| s.time), Some(1015));
        let held = grid_rows(merged, Some(0), Some(5000), 5, None, true, 100).unwrap();
        assert_eq!(held.first().map(|s| s.time), Some(1000));
        let max = grid_rows(merged, None, None, 10, Some(HdbAggregate::Max), false, 100).unwrap();
        assert!(max.iter().any(|s| s.value == 4.0));
        assert!(
            grid_rows(merged, Some(5000), Some(6000), 5, None, false, 10)
                .unwrap()
                .is_empty()
        );

        // An unreadable file is skipped with a reason.
        std::fs::write(hdata.join("11.hdb"), b"UW00short-header-only!").unwrap();
        let located = locate_hdb(&root, Some("data63")).unwrap();
        let broken = load_hdb_series(&located.files, Some(&[(0, 7)]), None, None);
        assert_eq!(broken.skipped.len(), 1);
        assert_eq!(broken.series[&(0, 7)].samples.len(), 4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn several_history_folders_need_a_name() {
        let root = project_dir("many");
        for name in ["Data01", "Data63"] {
            std::fs::create_dir_all(root.join(name).join("hdata")).unwrap();
        }
        let error = locate_hdb(&root, None).unwrap_err().to_string();
        assert!(error.contains("Data01") && error.contains("Data63"));
        assert!(locate_hdb(&root, Some("DATA63")).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }
}
