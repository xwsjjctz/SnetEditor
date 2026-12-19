//! Byte-exact models of the small project-level files UWin's project manager owns:
//! `ProjectCfg.cfg`, `DataServiceCfg.cfg`, `Cfg/PrjStnLinkSfAuth.cfg`,
//! `DataNN/cfg/StnLinkSf.cfg` and the header of `Cfg/InterStnSync.cfg`, plus the table of
//! project-ID copies and `.hash` companions that new / renamed projects must keep consistent.
//!
//! Every type here keeps the *whole* decrypted file (unknown and stale bytes included), so
//! `parse(bytes).to_bytes() == bytes` holds for any file it accepts. Typed accessors read and
//! write fields in place. Layouts come from the 1.07a samples and from comparing files saved
//! by the vendor project manager; the evidence per field is in local notes.
//! Nothing here has been checked against a file the vendor tool wrote for a *new* project.

use anyhow::{bail, ensure, Context, Result};
use std::path::Path;

use crate::{
    blackbox::{decode_project_file, encode_project_file, reencode_project_file_resized},
    crc32,
};

// ---------------------------------------------------------------------------------------------
// Containers and randomness
// ---------------------------------------------------------------------------------------------

/// Source of the random bytes new encrypted containers need (keys, header filler).
pub trait RandomBytes {
    fn fill(&mut self, buffer: &mut [u8]);
}

/// Operating-system randomness, through random UUIDs.
#[derive(Debug, Default)]
pub struct OsRandom;

impl RandomBytes for OsRandom {
    fn fill(&mut self, buffer: &mut [u8]) {
        for chunk in buffer.chunks_mut(16) {
            let uuid = uuid::Uuid::new_v4();
            chunk.copy_from_slice(&uuid.as_bytes()[..chunk.len()]);
        }
    }
}

/// Reproducible bytes (splitmix64) for tests and byte-for-byte repeatable output.
#[derive(Debug)]
pub struct SeededRandom(pub u64);

impl RandomBytes for SeededRandom {
    fn fill(&mut self, buffer: &mut [u8]) {
        for byte in buffer {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *byte = (z ^ (z >> 31)) as u8;
        }
    }
}

/// Whether `raw` is an encrypted UWin container (`43 02` or `CRPTUWN1`).
pub fn is_container(raw: &[u8]) -> bool {
    raw.starts_with(&[0x43, 0x02]) || raw.starts_with(b"CRPTUWN1")
}

/// The plaintext of a project file, decrypting it when it is a container.
pub fn plain_of(raw: &[u8]) -> Result<Vec<u8>> {
    if is_container(raw) {
        Ok(decode_project_file(raw)?)
    } else {
        Ok(raw.to_vec())
    }
}

/// Encrypt a plaintext as a fresh container (new random header and per-block keys).
pub fn new_container(plain: &[u8], random: &mut dyn RandomBytes) -> Result<Vec<u8>> {
    let mut header = [0u8; 16];
    random.fill(&mut header);
    Ok(encode_project_file(plain, header, |_| {
        let mut metadata = [0u8; 20];
        random.fill(&mut metadata);
        // The vendor picks one of these per 4096-byte block at random.
        metadata[16] = [1, 2, 5, 6][usize::from(metadata[16]) % 4];
        metadata
    })?)
}

/// Pack `plain` the way `template` was packed: a container stays a container (keys and header
/// reused, length may change), a plain file stays plain.
pub fn repack_like(template: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    if is_container(template) {
        Ok(reencode_project_file_resized(template, plain)?)
    } else {
        Ok(plain.to_vec())
    }
}

/// The 4-byte CRC-32 companion (`X.hash`, `X_c.db`) of an on-disk file.
pub fn crc_companion(on_disk: &[u8]) -> [u8; 4] {
    crc32::ieee(on_disk).to_le_bytes()
}

/// Path of the checksum companion UWin keeps for `rel`, if that kind of file has one:
/// `X.db` -> `X_c.db`, `X.cfg` -> `X.cfg.hash` (and likewise for `.iec`, `.prj`, `.def`).
/// Not every file has one; the caller decides by looking at what exists next to the original.
pub fn companion_path(rel: &str) -> Option<String> {
    let name = rel.rsplit('/').next()?;
    if name.ends_with(".hash") || name.ends_with("_c.db") {
        return None;
    }
    if let Some(stem) = rel.strip_suffix(".db") {
        return Some(format!("{stem}_c.db"));
    }
    Some(format!("{rel}.hash"))
}

// ---------------------------------------------------------------------------------------------
// Text fields
// ---------------------------------------------------------------------------------------------

fn text_of(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    encoding_rs::GBK.decode(&bytes[..end]).0.into_owned()
}

/// Write `value` GBK-encoded and NUL-terminated into a fixed field, zeroing the rest.
/// (The vendor `strcpy`s over the old content and leaves stale bytes behind; zero fill is what
/// a freshly cleared record looks like.)
fn put_text(field: &mut [u8], value: &str, what: &str) -> Result<()> {
    let (encoded, _, bad) = encoding_rs::GBK.encode(value);
    ensure!(!bad, "{what} contains characters GBK cannot store");
    ensure!(
        encoded.len() < field.len(),
        "{what} is {} bytes in GBK; the field holds at most {}",
        encoded.len(),
        field.len() - 1
    );
    ensure!(!encoded.contains(&0), "{what} contains a NUL");
    field.fill(0);
    field[..encoded.len()].copy_from_slice(&encoded);
    Ok(())
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

// ---------------------------------------------------------------------------------------------
// ProjectCfg.cfg
// ---------------------------------------------------------------------------------------------

const HEAD_LEN: usize = 0x10;
const RECORD_LEN: usize = 0x25F0;
const SLOT_COUNT: usize = 63;
const SLOT_LEN: usize = 0x94;
const SLOT_BASE: usize = 0x184;
/// Offset of the 0x800-byte user-file header block (and so the minimum file size).
const USER_BLOCK: usize = 0x2600;
/// Offset of the opaque user account data, when present.
const USER_DATA: usize = 0x2E00;

/// Station type of an operator station.
pub const OPERATOR_TYPE: i32 = 199;
/// The operator station always has station ID 62 (folder `Data63`).
pub const OPERATOR_STATION_ID: u8 = 62;
/// Control stations use IDs 0..=61.
pub const MAX_CONTROL_STATION_ID: u8 = 61;

/// Whether `station_type` is a control-station code (`System/Info0.ini [CtlStnType]`, 100..=198).
pub fn is_control_type(station_type: i32) -> bool {
    (100..199).contains(&station_type)
}

/// One 0x94-byte station record of `ProjectCfg.cfg`.
///
/// ```text
/// +0x00 i32 station ID (-1 = free slot)   +0x04 i32 type (100..198 control, 199 operator)
/// +0x08 char[32] name                     +0x28 u32 SNet base address (0 for operators)
/// +0x2C u32 controllers (redundancy)      +0x30 char[66] comment
/// +0x70 u8 / +0x71 u8 (0)                 +0x72 u8 SNet work mode (1 = run)
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StationRecord {
    pub raw: [u8; SLOT_LEN],
}

impl StationRecord {
    /// A free slot: ID -1, everything else zero.
    pub fn free() -> Self {
        let mut raw = [0u8; SLOT_LEN];
        raw[..4].copy_from_slice(&(-1i32).to_le_bytes());
        Self { raw }
    }

    /// A new station as the vendor tool leaves it: SNet work mode 1 (run).
    pub fn new(
        id: u8,
        station_type: i32,
        name: &str,
        comment: &str,
        snet_address: u8,
        controllers: u32,
    ) -> Result<Self> {
        let mut record = Self::free();
        record.raw[..4].copy_from_slice(&i32::from(id).to_le_bytes());
        record.raw[4..8].copy_from_slice(&station_type.to_le_bytes());
        record.set_name(name)?;
        record.set_comment(comment)?;
        put_u32(&mut record.raw, 0x28, u32::from(snet_address));
        put_u32(&mut record.raw, 0x2C, controllers);
        record.raw[0x72] = 1;
        Ok(record)
    }

    pub fn id(&self) -> i32 {
        i32::from_le_bytes(self.raw[..4].try_into().expect("id"))
    }
    pub fn is_free(&self) -> bool {
        !(0..SLOT_COUNT as i32).contains(&self.id())
    }
    pub fn station_type(&self) -> i32 {
        i32::from_le_bytes(self.raw[4..8].try_into().expect("type"))
    }
    pub fn is_operator(&self) -> bool {
        self.station_type() == OPERATOR_TYPE
    }
    pub fn name(&self) -> String {
        text_of(&self.raw[0x08..0x28])
    }
    pub fn set_name(&mut self, name: &str) -> Result<()> {
        put_text(&mut self.raw[0x08..0x28], name, "station name")
    }
    pub fn snet_address(&self) -> u32 {
        u32_at(&self.raw, 0x28)
    }
    pub fn controllers(&self) -> u32 {
        u32_at(&self.raw, 0x2C)
    }
    pub fn comment(&self) -> String {
        text_of(&self.raw[0x30..0x72])
    }
    pub fn set_comment(&mut self, comment: &str) -> Result<()> {
        put_text(&mut self.raw[0x30..0x72], comment, "station comment")
    }
    pub fn snet_mode(&self) -> u8 {
        self.raw[0x72]
    }
}

/// `ProjectCfg.cfg` (decrypted): 0x10-byte header, 0x25F0-byte project record, then everything
/// from 0x2600 (user-file header block and the opaque account data) kept verbatim.
///
/// Project record offsets (relative to the record, i.e. file offset - 0x10):
///
/// ```text
/// +0x000 u32 save counter / project VS     +0x004 u64 project ID (low u32 = creation time at +0x06C)
/// +0x00C char[32] name   +0x02C char[64] comment   +0x06C u32 created   +0x070 u32 modified
/// +0x074 u32 station count   +0x078 char[256] project path at last save
/// +0x178 u8 dirty flag   +0x179 u8 project type   +0x17A char[6] "P1.0"
/// +0x180 u16 module-option VS mask   +0x182 i16 GPS clock server (-1 off)
/// +0x184 63 x 0x94 station records
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCfgFile {
    head: [u8; HEAD_LEN],
    record: Vec<u8>,
    tail: Vec<u8>,
}

impl ProjectCfgFile {
    /// Parse a decrypted file. Only the file format (4) and the minimum size are checked.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= USER_BLOCK + 4,
            "ProjectCfg.cfg is {} bytes, shorter than the {} fixed part",
            bytes.len(),
            USER_BLOCK + 4
        );
        let format = u32_at(bytes, 0);
        ensure!(
            format == 4,
            "ProjectCfg.cfg format {format}; only format 4 (UWin 1.07a) is supported"
        );
        Ok(Self {
            head: bytes[..HEAD_LEN].try_into().expect("head"),
            record: bytes[HEAD_LEN..HEAD_LEN + RECORD_LEN].to_vec(),
            tail: bytes[USER_BLOCK..].to_vec(),
        })
    }

    /// The exact plaintext (`parse(x).to_bytes() == x`).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(USER_BLOCK + self.tail.len());
        out.extend_from_slice(&self.head);
        out.extend_from_slice(&self.record);
        out.extend_from_slice(&self.tail);
        out
    }

    /// A new project the way the vendor tool writes it: record
    /// zeroed, all 63 slots free, counter 1, created = modified = `now`, `"P1.0"`, no stations,
    /// an empty user-file block (no accounts; the file is exactly 0x2E00 bytes).
    pub fn new_project(
        name: &str,
        comment: &str,
        project_type: u8,
        project_id: u64,
        now: u32,
        saved_path: &str,
    ) -> Result<Self> {
        let mut file = Self {
            head: [0; HEAD_LEN],
            record: vec![0; RECORD_LEN],
            tail: vec![0; USER_DATA - USER_BLOCK],
        };
        file.head[..4].copy_from_slice(&4u32.to_le_bytes());
        for slot in 0..SLOT_COUNT {
            file.slot_mut(slot)
                .copy_from_slice(&StationRecord::free().raw);
        }
        file.set_save_counter(1);
        file.set_project_id(project_id);
        file.set_name(name)?;
        file.set_comment(comment)?;
        file.set_created(now);
        file.set_modified(now);
        file.set_saved_path(saved_path)?;
        file.record[0x179] = project_type;
        file.record[0x17A..0x17E].copy_from_slice(b"P1.0");
        // Values a reloaded project shows (see the docs): VS mask 1, GPS clock server off.
        file.record[0x180..0x182].copy_from_slice(&1u16.to_le_bytes());
        file.record[0x182..0x184].copy_from_slice(&(-1i16).to_le_bytes());
        Ok(file)
    }

    fn slot(&self, index: usize) -> &[u8] {
        let at = SLOT_BASE + index * SLOT_LEN;
        &self.record[at..at + SLOT_LEN]
    }
    fn slot_mut(&mut self, index: usize) -> &mut [u8] {
        let at = SLOT_BASE + index * SLOT_LEN;
        &mut self.record[at..at + SLOT_LEN]
    }

    pub fn save_counter(&self) -> u32 {
        u32_at(&self.record, 0)
    }
    pub fn set_save_counter(&mut self, value: u32) {
        put_u32(&mut self.record, 0, value);
    }
    pub fn project_id(&self) -> u64 {
        u64::from_le_bytes(self.record[4..12].try_into().expect("id"))
    }
    pub fn set_project_id(&mut self, id: u64) {
        self.record[4..12].copy_from_slice(&id.to_le_bytes());
    }
    pub fn name(&self) -> String {
        text_of(&self.record[0x0C..0x2C])
    }
    pub fn set_name(&mut self, name: &str) -> Result<()> {
        put_text(&mut self.record[0x0C..0x2C], name, "project name")
    }
    pub fn comment(&self) -> String {
        text_of(&self.record[0x2C..0x6C])
    }
    pub fn set_comment(&mut self, comment: &str) -> Result<()> {
        put_text(&mut self.record[0x2C..0x6C], comment, "project comment")
    }
    pub fn created(&self) -> u32 {
        u32_at(&self.record, 0x6C)
    }
    pub fn set_created(&mut self, value: u32) {
        put_u32(&mut self.record, 0x6C, value);
    }
    pub fn modified(&self) -> u32 {
        u32_at(&self.record, 0x70)
    }
    pub fn set_modified(&mut self, value: u32) {
        put_u32(&mut self.record, 0x70, value);
    }
    /// The stored station count (the vendor recomputes it from the slots on every load).
    pub fn station_count_field(&self) -> u32 {
        u32_at(&self.record, 0x74)
    }
    pub fn saved_path(&self) -> String {
        text_of(&self.record[0x78..0x178])
    }
    pub fn set_saved_path(&mut self, path: &str) -> Result<()> {
        put_text(&mut self.record[0x78..0x178], path, "project path")
    }
    pub fn dirty_flag(&self) -> u8 {
        self.record[0x178]
    }
    pub fn set_dirty_flag(&mut self, value: u8) {
        self.record[0x178] = value;
    }
    pub fn project_type(&self) -> u8 {
        self.record[0x179]
    }
    pub fn format_tag(&self) -> String {
        text_of(&self.record[0x17A..0x180])
    }
    pub fn vs_mask(&self) -> u16 {
        u16::from_le_bytes([self.record[0x180], self.record[0x181]])
    }
    pub fn gps_clock_server(&self) -> i16 {
        i16::from_le_bytes([self.record[0x182], self.record[0x183]])
    }
    /// Length of the user account data (`u32` at 0x2600); never decoded here.
    pub fn user_file_len(&self) -> u32 {
        u32_at(&self.tail, 0)
    }

    /// The station in slot `id`, if the slot is in use.
    pub fn station(&self, id: u8) -> Option<StationRecord> {
        if usize::from(id) >= SLOT_COUNT {
            return None;
        }
        let record = StationRecord {
            raw: self.slot(usize::from(id)).try_into().expect("slot"),
        };
        (record.id() == i32::from(id)).then_some(record)
    }

    /// Every station in use, ordered by slot.
    pub fn stations(&self) -> Vec<StationRecord> {
        (0..SLOT_COUNT as u8)
            .filter_map(|id| self.station(id))
            .collect()
    }

    /// Put `record` into its slot (the record's own ID picks the slot) and recount.
    pub fn set_station(&mut self, record: &StationRecord) -> Result<()> {
        let id = record.id();
        ensure!(
            (0..SLOT_COUNT as i32).contains(&id),
            "station ID {id} is outside 0..=62"
        );
        self.slot_mut(id as usize).copy_from_slice(&record.raw);
        self.recount();
        Ok(())
    }

    /// Free slot `id` (the 0x94 bytes become a free record) and recount.
    pub fn clear_station(&mut self, id: u8) -> Result<()> {
        ensure!(
            usize::from(id) < SLOT_COUNT,
            "station ID {id} is outside 0..=62"
        );
        self.slot_mut(usize::from(id))
            .copy_from_slice(&StationRecord::free().raw);
        self.recount();
        Ok(())
    }

    fn recount(&mut self) {
        let count = self.stations().len() as u32;
        put_u32(&mut self.record, 0x74, count);
    }
}

// ---------------------------------------------------------------------------------------------
// DataServiceCfg.cfg
// ---------------------------------------------------------------------------------------------

const DATA_SERVICE_LEN: usize = 0x800;
const DATA_SERVICE_ENTRY: usize = 0x40;
const DATA_SERVICE_ENTRIES: usize = 16;

/// `DataServiceCfg.cfg` (decrypted, 2048 bytes): 16 x 64-byte service entries, then 1024 spare
/// bytes. In every known file each entry is `u32 1, u32 0, 16 x 0xFF, 40 x 0`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataServiceCfgFile {
    bytes: Vec<u8>,
}

impl DataServiceCfgFile {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == DATA_SERVICE_LEN,
            "DataServiceCfg.cfg is {} bytes, expected {DATA_SERVICE_LEN}",
            bytes.len()
        );
        Ok(Self {
            bytes: bytes.to_vec(),
        })
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        self.bytes.clone()
    }
    /// The content both sample projects hold (role 1 everywhere, no remote servers).
    pub fn new_default() -> Self {
        let mut bytes = vec![0u8; DATA_SERVICE_LEN];
        for entry in 0..DATA_SERVICE_ENTRIES {
            let at = entry * DATA_SERVICE_ENTRY;
            put_u32(&mut bytes, at, 1);
            bytes[at + 8..at + 24].fill(0xFF);
        }
        Self { bytes }
    }
    pub fn entry_role(&self, entry: usize) -> Option<u32> {
        (entry < DATA_SERVICE_ENTRIES).then(|| u32_at(&self.bytes, entry * DATA_SERVICE_ENTRY))
    }
}

// ---------------------------------------------------------------------------------------------
// Cfg/PrjStnLinkSfAuth.cfg
// ---------------------------------------------------------------------------------------------

/// Decrypted size of `PrjStnLinkSfAuth.cfg` (the vendor tool checks for exactly this length).
pub const LINK_AUTH_LEN: usize = 0x10440;
const LINK_AUTH_ENTRIES: usize = 0x40;
const LINK_AUTH_MATRIX: usize = 0x440;

/// One control station as the link-auth table lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkStation {
    pub id: u8,
    pub snet_base: u8,
    pub controllers: u8,
}

/// `Cfg/PrjStnLinkSfAuth.cfg` (decrypted, 0x10440 bytes):
///
/// ```text
/// +0x000 u32 version 1    +0x004 u64 project ID    +0x00C u32 control-station count
/// +0x040 256 x 4-byte entries [station ID, SNet base, controllers, 0]; unused = [FF 00 00 00]
/// +0x440 256 x 256 authorisation matrix, byte [row * 256 + column], 0..3; diagonal = 3
/// ```
///
/// The vendor dialog indexes the matrix by *station ID* (control stations 0..=61).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StnLinkSfAuthFile {
    bytes: Vec<u8>,
}

impl StnLinkSfAuthFile {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == LINK_AUTH_LEN,
            "PrjStnLinkSfAuth.cfg is {} bytes, expected {LINK_AUTH_LEN}",
            bytes.len()
        );
        ensure!(
            u32_at(bytes, 0) == 1,
            "PrjStnLinkSfAuth.cfg version {}, expected 1",
            u32_at(bytes, 0)
        );
        Ok(Self {
            bytes: bytes.to_vec(),
        })
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        self.bytes.clone()
    }

    /// What the vendor tool builds for a project:
    /// version 1, the ID, the listed control stations, diagonal 3, nothing else authorised.
    pub fn new(project_id: u64, stations: &[LinkStation]) -> Self {
        let mut file = Self {
            bytes: vec![0; LINK_AUTH_LEN],
        };
        put_u32(&mut file.bytes, 0, 1);
        for row in 0..256 {
            file.bytes[LINK_AUTH_MATRIX + row * 256 + row] = 3;
        }
        file.rebuild_entries(project_id, stations);
        file
    }

    /// Stamp the ID, reset all 256 entries to unused, list `stations`.
    pub fn rebuild_entries(&mut self, project_id: u64, stations: &[LinkStation]) {
        self.bytes[4..12].copy_from_slice(&project_id.to_le_bytes());
        for id in 0..256 {
            self.bytes[LINK_AUTH_ENTRIES + id * 4..LINK_AUTH_ENTRIES + id * 4 + 4]
                .copy_from_slice(&[0xFF, 0, 0, 0]);
        }
        for station in stations {
            let at = LINK_AUTH_ENTRIES + usize::from(station.id) * 4;
            self.bytes[at..at + 4].copy_from_slice(&[
                station.id,
                station.snet_base,
                station.controllers,
                0,
            ]);
        }
        put_u32(&mut self.bytes, 0x0C, stations.len() as u32);
    }

    pub fn project_id(&self) -> u64 {
        u64::from_le_bytes(self.bytes[4..12].try_into().expect("id"))
    }
    pub fn control_station_count(&self) -> u32 {
        u32_at(&self.bytes, 0x0C)
    }
    /// The entry of station `id`, if listed.
    pub fn entry(&self, id: u8) -> Option<LinkStation> {
        let at = LINK_AUTH_ENTRIES + usize::from(id) * 4;
        let entry = &self.bytes[at..at + 4];
        (entry[0] == id).then(|| LinkStation {
            id,
            snet_base: entry[1],
            controllers: entry[2],
        })
    }
    /// Every listed station, by ID.
    pub fn entries(&self) -> Vec<LinkStation> {
        (0..=255u8).filter_map(|id| self.entry(id)).collect()
    }
    /// Authorisation value of `row` referencing `column`.
    pub fn auth(&self, row: u8, column: u8) -> u8 {
        self.bytes[LINK_AUTH_MATRIX + usize::from(row) * 256 + usize::from(column)]
    }
    pub fn set_auth(&mut self, row: u8, column: u8, value: u8) {
        self.bytes[LINK_AUTH_MATRIX + usize::from(row) * 256 + usize::from(column)] = value;
    }
    /// Cross-station authorisations (off-diagonal, non-zero) as `(row, column, value)`.
    pub fn cross_links(&self) -> Vec<(u8, u8, u8)> {
        let mut links = Vec::new();
        for row in 0..=255u8 {
            for column in 0..=255u8 {
                let value = self.auth(row, column);
                if value != 0 && row != column {
                    links.push((row, column, value));
                }
            }
        }
        links
    }
    /// Remove every authorisation to or from `id` (its row and column, diagonal kept).
    pub fn clear_links_of(&mut self, id: u8) {
        for other in 0..=255u8 {
            if other != id {
                self.set_auth(id, other, 0);
                self.set_auth(other, id, 0);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// DataNN/cfg/StnLinkSf.cfg
// ---------------------------------------------------------------------------------------------

const STN_LINK_HEADER: usize = 0x40;

/// `DataNN/cfg/StnLinkSf.cfg` (plain, with a `.hash`): 0x40-byte header + 4 bytes per linked
/// station.
///
/// ```text
/// +0x00 u32 version 1   +0x04 u64 project ID   +0x0C u16 station ID   +0x10 u32 entry count N
/// +0x40 N x 4 bytes
/// ```
///
/// The vendor tool writes entries only for stations whose matrix rows link to
/// this one; their layout is not modelled here (all sample files have N = 0), so a file with
/// N > 0 round-trips but `entries` stay opaque.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StnLinkSfFile {
    bytes: Vec<u8>,
}

impl StnLinkSfFile {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= STN_LINK_HEADER,
            "StnLinkSf.cfg is {} bytes, shorter than its header",
            bytes.len()
        );
        ensure!(
            u32_at(bytes, 0) == 1,
            "StnLinkSf.cfg version {}, expected 1",
            u32_at(bytes, 0)
        );
        let count = u32_at(bytes, 0x10) as usize;
        ensure!(
            bytes.len() == STN_LINK_HEADER + 4 * count,
            "StnLinkSf.cfg is {} bytes but its header lists {count} entries",
            bytes.len()
        );
        Ok(Self {
            bytes: bytes.to_vec(),
        })
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        self.bytes.clone()
    }
    /// A file with no linked stations, as written for a single-station project.
    pub fn new_empty(project_id: u64, station_id: u8) -> Self {
        let mut bytes = vec![0u8; STN_LINK_HEADER];
        put_u32(&mut bytes, 0, 1);
        bytes[4..12].copy_from_slice(&project_id.to_le_bytes());
        bytes[0x0C..0x0E].copy_from_slice(&u16::from(station_id).to_le_bytes());
        Self { bytes }
    }
    pub fn project_id(&self) -> u64 {
        u64::from_le_bytes(self.bytes[4..12].try_into().expect("id"))
    }
    pub fn station_id(&self) -> u16 {
        u16::from_le_bytes([self.bytes[0x0C], self.bytes[0x0D]])
    }
    pub fn entry_count(&self) -> usize {
        u32_at(&self.bytes, 0x10) as usize
    }
}

// ---------------------------------------------------------------------------------------------
// Cfg/InterStnSync.cfg
// ---------------------------------------------------------------------------------------------

const INTER_SYNC_HEADER: usize = 0x20;

/// `Cfg/InterStnSync.cfg` (decrypted): a 0x20-byte header and, once co-operating operator
/// stations are configured, machine-specific records (they carry an SMBIOS UUID; never copied
/// to another machine or project).
///
/// ```text
/// +0x00 u32 version 1   +0x04 u16 0x0402   +0x06 u64 project ID   rest of the header: counters
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterStnSyncFile {
    bytes: Vec<u8>,
}

impl InterStnSyncFile {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= INTER_SYNC_HEADER,
            "InterStnSync.cfg is {} bytes, shorter than its header",
            bytes.len()
        );
        ensure!(
            u32_at(bytes, 0) == 1,
            "InterStnSync.cfg version {}, expected 1",
            u32_at(bytes, 0)
        );
        Ok(Self {
            bytes: bytes.to_vec(),
        })
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        self.bytes.clone()
    }
    /// The 32-byte file the vendor tool creates before any record exists.
    pub fn new_empty(project_id: u64) -> Self {
        let mut bytes = vec![0u8; INTER_SYNC_HEADER];
        put_u32(&mut bytes, 0, 1);
        bytes[4..6].copy_from_slice(&0x0402u16.to_le_bytes());
        bytes[6..14].copy_from_slice(&project_id.to_le_bytes());
        Self { bytes }
    }
    pub fn project_id(&self) -> u64 {
        u64::from_le_bytes(self.bytes[6..14].try_into().expect("id"))
    }
    /// Bytes after the header (records), opaque.
    pub fn record_bytes(&self) -> &[u8] {
        &self.bytes[INTER_SYNC_HEADER..]
    }
}

// ---------------------------------------------------------------------------------------------
// Project-ID stamps
// ---------------------------------------------------------------------------------------------

/// Offsets of the 8-byte project ID inside the in-scope files, by project-relative path
/// (`/` separators; `DataNN` stands for any station folder). `None` for files that carry no ID.
///
/// The ID-bearing files and offsets agree with `project_station::recognized_fields` (used by
/// `project id-scan`); this table additionally covers `Cfg/struct.tmp`-style files that carry none.
pub fn project_id_offsets(rel: &str) -> Option<&'static [usize]> {
    let station_file = |suffix: &str| -> bool {
        rel.strip_prefix("Data").is_some_and(|rest| {
            rest.len() == 2 + suffix.len()
                && rest.is_char_boundary(2)
                && rest[..2].bytes().all(|b| b.is_ascii_digit())
                && &rest[2..] == suffix
        })
    };
    match rel {
        "ProjectCfg.cfg" => Some(&[20]),
        "Cfg/Odb/General.cfg" => Some(&[0x00]),
        "Cfg/Ft.cfg" => Some(&[0x08]),
        "Cfg/InterStnSync.cfg" => Some(&[0x06]),
        "Cfg/PrjStnLinkSfAuth.cfg" => Some(&[0x04]),
        "Event/CtlSys.st" => Some(&[0x04]),
        "Cfg/apu/ArithID.def" => Some(&[0x10]),
        "Cfg/apu/eng00001.prj" => Some(&[0x04]),
        "Cfg/apu/eng00002.prj" | "Cfg/apu/eng00002.prj.ext" => Some(&[0x20]),
        _ if station_file("/cfg/StnLinkSf.cfg") => Some(&[0x04]),
        _ if station_file("/cfg/CfgPos.cfg") => Some(&[0x07]),
        _ if station_file("/cfg/DesignIO.cfg") => Some(&[0x8C, 0xA0, 0x160]),
        _ if station_file("/web/WebSvrCfg.dat") => Some(&[0x2C]),
        _ if station_file("/his/hdb.cfg") => Some(&[0x11C]),
        _ => None,
    }
}

/// Overwrite the project ID at every known offset of `rel`. Returns how many were written.
pub fn stamp_project_id(rel: &str, plain: &mut [u8], project_id: u64) -> Result<usize> {
    let Some(offsets) = project_id_offsets(rel) else {
        return Ok(0);
    };
    for &offset in offsets {
        ensure!(
            plain.len() >= offset + 8,
            "{rel} is too short ({} bytes) for a project ID at {offset:#x}",
            plain.len()
        );
        plain[offset..offset + 8].copy_from_slice(&project_id.to_le_bytes());
    }
    Ok(offsets.len())
}

/// Read a file of a project directory as plaintext, or `None` if it does not exist.
pub fn read_plain_optional(root: &Path, rel: &str) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
    let path = root.join(rel);
    match std::fs::read(&path) {
        Ok(raw) => {
            let plain = plain_of(&raw).with_context(|| path.display().to_string())?;
            Ok(Some((raw, plain)))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => bail!("reading {}: {error}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cfg() -> ProjectCfgFile {
        let mut cfg = ProjectCfgFile::new_project(
            "Demo",
            "synthetic",
            0,
            0x1122_3344_5566_7788,
            1_700_000_000,
            "C:\\Demo",
        )
        .unwrap();
        cfg.set_station(&StationRecord::new(0, 100, "CS1", "", 4, 2).unwrap())
            .unwrap();
        cfg.set_station(&StationRecord::new(62, 199, "OS", "", 0, 0).unwrap())
            .unwrap();
        cfg
    }

    #[test]
    fn project_cfg_round_trips_byte_for_byte_with_stale_bytes() {
        let mut bytes = sample_cfg().to_bytes();
        assert_eq!(bytes.len(), USER_DATA);
        // stale bytes after the path terminator, an opaque user file, odd tail: all kept
        bytes[HEAD_LEN + 0x78 + 0x20] = 0x41;
        bytes.extend_from_slice(&[7, 7, 7, 7, 7]);
        let parsed = ProjectCfgFile::parse(&bytes).unwrap();
        assert_eq!(parsed.to_bytes(), bytes);
    }

    #[test]
    fn new_project_matches_the_documented_layout() {
        let cfg = sample_cfg();
        let bytes = cfg.to_bytes();
        assert_eq!(u32_at(&bytes, 0), 4);
        assert_eq!(&bytes[4..16], &[0; 12]);
        assert_eq!(cfg.save_counter(), 1);
        assert_eq!(cfg.project_id(), 0x1122_3344_5566_7788);
        assert_eq!(cfg.created(), 1_700_000_000);
        assert_eq!(cfg.modified(), cfg.created());
        assert_eq!(cfg.format_tag(), "P1.0");
        assert_eq!(cfg.gps_clock_server(), -1);
        assert_eq!(cfg.station_count_field(), 2);
        assert_eq!(cfg.user_file_len(), 0);
        let slots = cfg.stations();
        assert_eq!(slots.len(), 2);
        assert_eq!((slots[0].id(), slots[0].station_type()), (0, 100));
        assert_eq!(slots[0].name(), "CS1");
        assert_eq!((slots[0].snet_address(), slots[0].controllers()), (4, 2));
        assert_eq!(slots[0].snet_mode(), 1);
        assert!(slots[1].is_operator());
        // free slots keep id -1
        assert_eq!(cfg.station(5), None);
        // the existing read-only parser agrees with this writer
        let seen = crate::project_config::ProjectConfig::parse(&bytes).unwrap();
        assert_eq!(seen.project_id, cfg.project_id());
        assert_eq!(seen.stations.len(), 2);
        assert_eq!(seen.stations[1].data_directory, "Data63");
        assert_eq!(seen.name, "Demo");
    }

    #[test]
    fn station_edits_recount_and_zero_the_slot() {
        let mut cfg = sample_cfg();
        let mut record = cfg.station(0).unwrap();
        record.set_name("Renamed").unwrap();
        cfg.set_station(&record).unwrap();
        assert_eq!(cfg.station(0).unwrap().name(), "Renamed");
        cfg.clear_station(0).unwrap();
        assert_eq!(cfg.station_count_field(), 1);
        assert_eq!(cfg.station(0), None);
        assert!(cfg.slot(0) == StationRecord::free().raw);
        assert!(StationRecord::new(1, 100, &"x".repeat(32), "", 4, 2).is_err());
        assert!(StationRecord::new(1, 100, "ok", &"y".repeat(66), 4, 2).is_err());
    }

    #[test]
    fn gbk_names_survive() {
        let mut cfg = sample_cfg();
        cfg.set_name("测试工程").unwrap();
        assert_eq!(
            ProjectCfgFile::parse(&cfg.to_bytes()).unwrap().name(),
            "测试工程"
        );
    }

    #[test]
    fn data_service_default_and_round_trip() {
        let file = DataServiceCfgFile::new_default();
        let bytes = file.to_bytes();
        assert_eq!(bytes.len(), 2048);
        assert_eq!(&bytes[..8], &[1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&bytes[8..24], &[0xFF; 16]);
        assert_eq!(file.entry_role(15), Some(1));
        assert_eq!(file.entry_role(16), None);
        assert!(bytes[1024..].iter().all(|&b| b == 0));
        assert_eq!(DataServiceCfgFile::parse(&bytes).unwrap().to_bytes(), bytes);
        assert!(DataServiceCfgFile::parse(&bytes[..2047]).is_err());
    }

    #[test]
    fn link_auth_default_entries_and_clearing() {
        let id = 0x0102_0304_0506_0708;
        let mut file = StnLinkSfAuthFile::new(
            id,
            &[
                LinkStation {
                    id: 0,
                    snet_base: 4,
                    controllers: 2,
                },
                LinkStation {
                    id: 3,
                    snet_base: 8,
                    controllers: 1,
                },
            ],
        );
        let bytes = file.to_bytes();
        assert_eq!(bytes.len(), LINK_AUTH_LEN);
        assert_eq!(StnLinkSfAuthFile::parse(&bytes).unwrap().to_bytes(), bytes);
        assert_eq!(file.control_station_count(), 2);
        assert_eq!(&bytes[0x40..0x44], &[0, 4, 2, 0]);
        assert_eq!(&bytes[0x44..0x48], &[0xFF, 0, 0, 0]);
        assert_eq!(file.entry(3).unwrap().snet_base, 8);
        assert_eq!(file.entry(1), None);
        assert!((0..=255u8).all(|n| file.auth(n, n) == 3));
        assert!(file.cross_links().is_empty());
        file.set_auth(0, 3, 3);
        file.set_auth(3, 0, 2);
        assert_eq!(file.cross_links(), vec![(0, 3, 3), (3, 0, 2)]);
        file.clear_links_of(3);
        assert!(file.cross_links().is_empty());
        assert_eq!(file.auth(3, 3), 3);
        file.rebuild_entries(
            id,
            &[LinkStation {
                id: 0,
                snet_base: 4,
                controllers: 2,
            }],
        );
        assert_eq!(file.control_station_count(), 1);
        assert_eq!(file.entry(3), None);
    }

    #[test]
    fn link_auth_rejects_wrong_size_or_version() {
        let ok = StnLinkSfAuthFile::new(1, &[]).to_bytes();
        assert!(StnLinkSfAuthFile::parse(&ok[..ok.len() - 1]).is_err());
        let mut bad = ok.clone();
        bad[0] = 2;
        assert!(StnLinkSfAuthFile::parse(&bad).is_err());
    }

    #[test]
    fn stn_link_sf_header_and_length_check() {
        let file = StnLinkSfFile::new_empty(0xAABB_CCDD_0011_2233, 5);
        let bytes = file.to_bytes();
        assert_eq!(bytes.len(), 0x40);
        assert_eq!(StnLinkSfFile::parse(&bytes).unwrap().to_bytes(), bytes);
        assert_eq!(file.station_id(), 5);
        assert_eq!(file.entry_count(), 0);
        assert_eq!(file.project_id(), 0xAABB_CCDD_0011_2233);
        let mut with_entries = bytes.clone();
        put_u32(&mut with_entries, 0x10, 2);
        assert!(StnLinkSfFile::parse(&with_entries).is_err());
        with_entries.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            StnLinkSfFile::parse(&with_entries).unwrap().entry_count(),
            2
        );
    }

    #[test]
    fn inter_stn_sync_empty_header() {
        let file = InterStnSyncFile::new_empty(0x1122_3344_5566_7788);
        let bytes = file.to_bytes();
        assert_eq!(bytes.len(), 0x20);
        assert_eq!(&bytes[..6], &[1, 0, 0, 0, 0x02, 0x04]);
        assert_eq!(file.project_id(), 0x1122_3344_5566_7788);
        let mut with_records = bytes.clone();
        with_records.extend_from_slice(&[9; 300]);
        let parsed = InterStnSyncFile::parse(&with_records).unwrap();
        assert_eq!(parsed.to_bytes(), with_records);
        assert_eq!(parsed.record_bytes().len(), 300);
    }

    #[test]
    fn id_stamp_table_covers_station_folders() {
        assert_eq!(project_id_offsets("ProjectCfg.cfg"), Some(&[20][..]));
        assert_eq!(
            project_id_offsets("Data07/cfg/StnLinkSf.cfg"),
            Some(&[4][..])
        );
        assert_eq!(
            project_id_offsets("Data07/cfg/DesignIO.cfg"),
            Some(&[0x8C, 0xA0, 0x160][..])
        );
        assert_eq!(project_id_offsets("DataXY/cfg/StnLinkSf.cfg"), None);
        assert_eq!(project_id_offsets("Cfg/struct.tmp"), None);
        let mut plain = vec![0u8; 0x30];
        assert_eq!(
            stamp_project_id("Cfg/Ft.cfg", &mut plain, 0x0807_0605_0403_0201).unwrap(),
            1
        );
        assert_eq!(&plain[8..16], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(stamp_project_id("Cfg/Ft.cfg", &mut [0u8; 8], 1).is_err());
        assert_eq!(
            stamp_project_id("Cfg/struct.tmp", &mut plain, 1).unwrap(),
            0
        );
    }

    #[test]
    fn containers_round_trip_and_repack() {
        let plain: Vec<u8> = (0..10_000u32).map(|i| (i * 7) as u8).collect();
        let mut random = SeededRandom(7);
        let raw = new_container(&plain, &mut random).unwrap();
        assert!(is_container(&raw));
        assert_eq!(plain_of(&raw).unwrap(), plain);
        let big: Vec<u8> = (0..60_000u32).map(|i| (i % 253) as u8).collect();
        let mixed = new_container(&big, &mut SeededRandom(3)).unwrap();
        let algorithms = crate::project_file_block_algorithms(&mixed).unwrap();
        assert_eq!(algorithms.len(), 15);
        assert!(algorithms.iter().all(|a| [1, 2, 5, 6].contains(a)));
        assert!(
            algorithms
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                > 1
        );
        assert_eq!(plain_of(&mixed).unwrap(), big);
        let longer: Vec<u8> = plain.iter().chain([1u8, 2, 3].iter()).copied().collect();
        let repacked = repack_like(&raw, &longer).unwrap();
        assert_eq!(plain_of(&repacked).unwrap(), longer);
        assert_eq!(repacked[10..26], raw[10..26], "header filler kept");
        assert_eq!(repack_like(&plain, &longer).unwrap(), longer);
        // seeded randomness is reproducible
        assert_eq!(new_container(&plain, &mut SeededRandom(7)).unwrap(), raw);
        assert_ne!(new_container(&plain, &mut SeededRandom(8)).unwrap(), raw);
    }

    #[test]
    fn companion_paths() {
        assert_eq!(
            companion_path("Data01/rdb/base.db").as_deref(),
            Some("Data01/rdb/base_c.db")
        );
        assert_eq!(
            companion_path("Data01/cfg/StnLinkSf.cfg").as_deref(),
            Some("Data01/cfg/StnLinkSf.cfg.hash")
        );
        assert_eq!(companion_path("Data01/cfg/StnLinkSf.cfg.hash"), None);
        assert_eq!(companion_path("Data01/rdb/base_c.db"), None);
        assert_eq!(crc_companion(b"123456789"), 0xCBF4_3926u32.to_le_bytes());
    }
}
