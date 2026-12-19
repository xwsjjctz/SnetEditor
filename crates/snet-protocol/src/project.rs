//! Offline parser for UWin engineering project point catalogues.
//!
//! The parser intentionally keeps the binary layout explicit. Several project
//! fields are still not fully understood, so fixed offsets make evidence
//! and confidence boundaries easier to audit than a speculative packed struct.

use crate::{decode_project_file, Error, Result};
use encoding_rs::GBK;
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

const PROJECT_CFG_NAME_OFFSET: usize = 28;
const PROJECT_CFG_NAME_LEN: usize = 32;
const BASE_HEADER_LEN: usize = 76;
const BASE_RECORD_LEN: usize = 52;
const INFO_HEADER_LEN: usize = 72;
const INFO_RECORD_LEN: usize = 68;
const DEV_HEADER_LEN: usize = 72;
const DEV_RECORD_LEN: usize = 64;
const PARSER_VERSION: u32 = 2;

#[derive(Clone, Debug, Default)]
pub struct UnitCatalog {
    names: HashMap<u32, String>,
}

impl UnitCatalog {
    pub fn parse_ini(bytes: &[u8]) -> Result<Self> {
        if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
            return Self::parse_ini(&decode_project_file(bytes)?);
        }
        if bytes.starts_with(&2_u32.to_le_bytes()) {
            return Self::parse_unit_table(bytes);
        }
        let text = decode_text(bytes)?;
        let mut names = HashMap::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('[') || line.starts_with(';') {
                continue;
            }
            let Some((id, name)) = line.split_once('=') else {
                continue;
            };
            let Ok(id) = id.trim().parse::<u32>() else {
                continue;
            };
            let name = name.trim();
            if !name.is_empty() {
                names.insert(id, name.to_owned());
            }
        }
        Ok(Self { names })
    }

    /// UnitInfo v2: 76-byte header, 136-byte groups, 196-byte unit entries.
    /// Packed IDs select group/entry in bits 9..14/0..8; bit 15 selects
    /// the full name instead of the symbol. Setting/unit.ini is not this map.
    fn parse_unit_table(bytes: &[u8]) -> Result<Self> {
        const HEADER: usize = 76;
        const GROUP: usize = 136;
        const ENTRY: usize = 196;
        if bytes.len() < HEADER {
            return Err(format_error("unit table header is truncated"));
        }
        let groups = read_u32(bytes, 4)? as usize;
        if groups > 33 {
            return Err(format_error("unit table has too many groups"));
        }
        let mut offset = HEADER;
        let mut names = HashMap::new();
        for _ in 0..groups {
            let group = bytes
                .get(offset..offset + GROUP)
                .ok_or_else(|| format_error("unit group is truncated"))?;
            let group_id = read_u32(group, 0)?;
            let count = read_u32(group, 68)? as usize;
            if group_id >= 33 || count > 512 {
                return Err(format_error("invalid unit group or entry count"));
            }
            offset += GROUP;
            for _ in 0..count {
                let entry = bytes
                    .get(offset..offset + ENTRY)
                    .ok_or_else(|| format_error("unit entry is truncated"))?;
                let id = read_u32(entry, 0)?;
                if id > 0x7fff || (id >> 9) != group_id {
                    return Err(format_error("unit entry ID does not match its group"));
                }
                let full = decode_c_string(&entry[4..68])?;
                let symbol = decode_c_string(&entry[68..132])?;
                for (key, name) in [(id, symbol), (id | 0x8000, full)] {
                    if names.insert(key, name.trim().to_owned()).is_some() {
                        return Err(format_error("duplicate unit entry ID"));
                    }
                }
                offset += ENTRY;
            }
        }
        if offset != bytes.len() {
            return Err(format_error("unit table contains trailing data"));
        }
        Ok(Self { names })
    }

    pub fn get(&self, id: u32) -> Option<&str> {
        self.names.get(&id).map(String::as_str)
    }

    /// Unit ids whose symbol is `symbol` (e.g. `℃`, `m3/h`); points store the symbol id (bit 15
    /// clear), not the full-name id. Sorted; more than one means the symbol is ambiguous.
    pub fn find_symbol(&self, symbol: &str) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .names
            .iter()
            .filter(|(id, name)| **id < 0x8000 && name.as_str() == symbol)
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectValueType {
    Float32,
    Int32,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProjectPoint {
    pub station: u8,
    pub packed_index: u16,
    pub info_id: u32,
    pub tag: String,
    pub comment: Option<String>,
    pub unit_id: Option<u32>,
    pub unit: Option<String>,
    pub engineering_low: Option<f32>,
    pub engineering_high: Option<f32>,
    pub value_type: ProjectValueType,
    pub value_type_code: u8,
    pub module_address: Option<u8>,
    pub channel: Option<u8>,
    pub base_flags: u16,
    pub mapping_confidence: &'static str,
    /// Raw register payloads, retained for traceability but never serialized to
    /// JSON. `snet-store` persists them together with the decoded point.
    #[serde(skip)]
    pub raw_base: Vec<u8>,
    #[serde(skip)]
    pub raw_info: Option<Vec<u8>>,
    #[serde(skip)]
    pub raw_dev: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProjectCatalog {
    pub project_name: String,
    /// Original vendor Project ID, distinct from the catalogue UUID/hash kept by this tool.
    pub wire_project_id: Option<String>,
    pub station: u8,
    pub station_name: String,
    pub fingerprint: String,
    pub parser_version: u32,
    pub data_directory: String,
    pub points: Vec<ProjectPoint>,
}

pub fn parse_project_directory(
    project_root: impl AsRef<Path>,
    unit_catalog_path: Option<&Path>,
) -> Result<ProjectCatalog> {
    let project_root = project_root.as_ref();
    let data_directory = find_rdb_directory(project_root)?;
    read_catalog(project_root, data_directory, unit_catalog_path)
}

/// Load exactly one station. Packed point indices are local to the station.
pub fn parse_station_directory(
    project_root: &Path,
    station: u8,
    unit_catalog_path: Option<&Path>,
) -> Result<ProjectCatalog> {
    if station > 62 {
        return Err(format_error("station outside 0..62"));
    }
    let rdb = project_root
        .join(format!("Data{:02}", station + 1))
        .join("rdb");
    read_catalog(project_root, rdb, unit_catalog_path)
}

fn read_catalog(
    project_root: &Path,
    data_directory: PathBuf,
    unit_catalog_path: Option<&Path>,
) -> Result<ProjectCatalog> {
    let project_cfg = read_maybe_encrypted(&project_root.join("ProjectCfg.cfg"))?;
    let base = read_maybe_encrypted(&data_directory.join("base.db"))?;
    let info = read_optional_maybe_encrypted(&data_directory.join("info.db"))?;
    let dev_v1 = read_optional_maybe_encrypted(&data_directory.join("dev_v1.db"))?;
    let dev = match &dev_v1 {
        Some(bytes) => Some(normalize_dev_v1(bytes)?),
        None => read_optional_maybe_encrypted(&data_directory.join("dev.db"))?,
    };
    let units = unit_catalog_path
        .map(fs::read)
        .transpose()?
        .map(|bytes| UnitCatalog::parse_ini(&bytes))
        .transpose()?
        .unwrap_or_default();

    let data_name = data_directory
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .unwrap_or("Data")
        .to_owned();
    let mut catalog = parse_project_bytes(
        &project_cfg,
        &base,
        info.as_deref(),
        dev.as_deref(),
        &units,
        data_name,
    )?;
    if let Some(bytes) = dev_v1 {
        let raw: HashMap<u16, &[u8]> = records(&bytes, DEV_HEADER_LEN, 68, 4, "dev_v1.db")?
            .into_iter()
            .map(|r| (u16::from_le_bytes([r[0], r[1]]), r))
            .collect();
        for point in &mut catalog.points {
            point.raw_dev = raw.get(&point.packed_index).map(|r| r.to_vec());
        }
        // Include the authoritative link file in the fingerprint as well.
        let mut fingerprint = catalog.fingerprint.as_bytes().to_vec();
        fingerprint.extend_from_slice(&bytes);
        catalog.fingerprint = digest(&SHA256, &fingerprint)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
    }
    Ok(catalog)
}

fn normalize_dev_v1(bytes: &[u8]) -> Result<Vec<u8>> {
    let rows = records(bytes, DEV_HEADER_LEN, 68, 4, "dev_v1.db")?;
    if read_u32(bytes, 20)? != 2 {
        return Err(format_error("unsupported dev_v1.db version"));
    }
    let mut normalized = bytes[..DEV_HEADER_LEN].to_vec();
    for row in rows {
        let mut converted = vec![0; DEV_RECORD_LEN];
        converted[..12].copy_from_slice(&row[..12]);
        if read_u16(row, 2)? != 0 && row[15] == 0xc0 {
            converted[14] = row[12];
            converted[15] = row[13];
        } else {
            converted[2..4].fill(0);
        }
        // dev_v1.db is the dev.db row with 4 extra bytes inserted at +48:
        // everything after that moves on by 4 (+0x34/+0x38/+0x3C in the field
        // are the converted +48/+52/+56). Drop the inserted word so downstream
        // readers see the dev.db layout (scale flag +44, high +48, low +52).
        converted[16..48].copy_from_slice(&row[16..48]);
        converted[48..64].copy_from_slice(&row[52..68]);
        normalized.extend_from_slice(&converted);
    }
    Ok(normalized)
}

fn parse_project_bytes(
    project_cfg: &[u8],
    base: &[u8],
    info: Option<&[u8]>,
    dev: Option<&[u8]>,
    units: &UnitCatalog,
    data_directory: String,
) -> Result<ProjectCatalog> {
    let project_name = parse_project_name(project_cfg)?;
    let (station, station_name) = parse_station(project_cfg, &data_directory)?;
    let base_records = records(base, BASE_HEADER_LEN, BASE_RECORD_LEN, 8, "base.db")?;
    let info_records = info
        .map(|bytes| records(bytes, INFO_HEADER_LEN, INFO_RECORD_LEN, 4, "info.db"))
        .transpose()?
        .unwrap_or_default();
    let dev_records = dev
        .map(|bytes| records(bytes, DEV_HEADER_LEN, DEV_RECORD_LEN, 4, "dev.db"))
        .transpose()?
        .unwrap_or_default();

    let info_by_index: HashMap<u16, &[u8]> = info_records
        .into_iter()
        .filter_map(|record| {
            let index = read_u32(record, 0).ok()?;
            u16::try_from(index).ok().map(|index| (index, record))
        })
        .collect();
    let dev_by_index: HashMap<u16, &[u8]> = dev_records
        .into_iter()
        .filter_map(|record| read_u16(record, 0).ok().map(|index| (index, record)))
        .collect();

    let mut points = Vec::with_capacity(base_records.len());
    for base_record in base_records {
        let info_id = read_u32(base_record, 0)?;
        let packed_index = info_id as u16;
        let tag = decode_c_string(&base_record[8..40])?;
        if tag.is_empty() {
            return Err(format_error(format!(
                "base.db point 0x{packed_index:04X} has an empty tag"
            )));
        }
        let value_type_code = ((info_id >> 22) & 0x03) as u8;
        let value_type = match value_type_code {
            0 => ProjectValueType::Float32,
            1 => ProjectValueType::Int32,
            _ => ProjectValueType::Unknown,
        };
        let unit_id = match read_u32(base_record, 40)? {
            u32::MAX => None,
            id => Some(id),
        };
        let info_record = info_by_index.get(&packed_index).copied();
        let comment = info_record
            .map(|record| decode_c_string(&record[4..68]))
            .transpose()?
            .filter(|value| !value.is_empty());
        let dev_record = dev_by_index.get(&packed_index).copied();
        let scale_configured = dev_record
            .map(|record| read_u32(record, 44))
            .transpose()?
            .is_some_and(|configured| configured != 0);
        let (engineering_low, engineering_high) = if scale_configured {
            let record = dev_record.expect("configured scale has a dev record");
            let high = read_f32(record, 48)?;
            let low = read_f32(record, 52)?;
            if high.is_finite() && low.is_finite() {
                (Some(low), Some(high))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        // dev.db offset 2 is the hardware-I/O association flag observed in
        // UWin 1.07a projects. Controller/derived points still have dev rows
        // for scaling, but their module/channel bytes are zero placeholders.
        let (module_address, channel) = match dev_record {
            Some(record) if read_u16(record, 2)? != 0 => (Some(record[15]), Some(record[14])),
            None => (None, None),
            Some(_) => (None, None),
        };

        points.push(ProjectPoint {
            station,
            packed_index,
            info_id,
            tag,
            comment,
            unit_id,
            unit: unit_id.and_then(|id| units.get(id).map(str::to_owned)),
            engineering_low,
            engineering_high,
            value_type,
            value_type_code,
            module_address,
            channel,
            base_flags: read_u16(base_record, 2)?,
            mapping_confidence: "binary_verified",
            raw_base: base_record.to_vec(),
            raw_info: info_record.map(<[u8]>::to_vec),
            raw_dev: dev_record.map(<[u8]>::to_vec),
        });
    }

    let mut fingerprint_input = Vec::new();
    for (name, bytes) in [
        ("ProjectCfg.cfg", project_cfg),
        ("base.db", base),
        ("info.db", info.unwrap_or_default()),
        ("dev.db", dev.unwrap_or_default()),
    ] {
        fingerprint_input.extend_from_slice(&(name.len() as u64).to_le_bytes());
        fingerprint_input.extend_from_slice(name.as_bytes());
        fingerprint_input.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        fingerprint_input.extend_from_slice(bytes);
    }
    let fingerprint = digest(&SHA256, &fingerprint_input)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    Ok(ProjectCatalog {
        project_name,
        wire_project_id: Some(format!(
            "0x{:016X}",
            u64::from_le_bytes(
                project_cfg[20..28]
                    .try_into()
                    .expect("validated project header")
            )
        )),
        station,
        station_name,
        fingerprint,
        parser_version: PARSER_VERSION,
        data_directory,
        points,
    })
}

fn find_rdb_directory(project_root: &Path) -> Result<PathBuf> {
    let mut candidates = Vec::new();
    for entry in fs::read_dir(project_root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("Data") || name[4..].parse::<u8>().is_err() {
            continue;
        }
        let rdb = entry.path().join("rdb");
        let base = rdb.join("base.db");
        if base.is_file() {
            let len = fs::metadata(&base)?.len();
            if len > BASE_HEADER_LEN as u64 {
                candidates.push((len, rdb));
            }
        }
    }
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
    candidates
        .into_iter()
        .next()
        .map(|(_, path)| path)
        .ok_or_else(|| format_error("no non-empty DataNN/rdb/base.db found"))
}

fn read_optional_maybe_encrypted(path: &Path) -> Result<Option<Vec<u8>>> {
    if path.is_file() {
        read_maybe_encrypted(path).map(Some)
    } else {
        Ok(None)
    }
}

fn read_maybe_encrypted(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
        decode_project_file(&bytes)
    } else {
        Ok(bytes)
    }
}

fn records<'a>(
    bytes: &'a [u8],
    header_len: usize,
    record_len: usize,
    count_offset: usize,
    file_name: &str,
) -> Result<Vec<&'a [u8]>> {
    if bytes.len() < header_len {
        return Err(format_error(format!(
            "{file_name} is {} bytes; expected at least {header_len}",
            bytes.len()
        )));
    }
    let declared = usize::try_from(read_u32(bytes, count_offset)?)
        .map_err(|_| format_error(format!("{file_name} record count overflows")))?;
    let payload = &bytes[header_len..];
    if !payload.len().is_multiple_of(record_len) {
        return Err(format_error(format!(
            "{file_name} has {} trailing record bytes; record size is {record_len}",
            payload.len()
        )));
    }
    let actual = payload.len() / record_len;
    if actual != declared {
        return Err(format_error(format!(
            "{file_name} declares {declared} records but contains {actual}"
        )));
    }
    Ok(payload.chunks_exact(record_len).collect())
}

fn parse_project_name(bytes: &[u8]) -> Result<String> {
    let end = PROJECT_CFG_NAME_OFFSET + PROJECT_CFG_NAME_LEN;
    let field = bytes
        .get(PROJECT_CFG_NAME_OFFSET..end)
        .ok_or_else(|| format_error("ProjectCfg.cfg is too short for project name"))?;
    let name = decode_c_string(field)?;
    if name.is_empty() {
        Err(format_error("ProjectCfg.cfg project name is empty"))
    } else {
        Ok(name)
    }
}

fn parse_station(bytes: &[u8], data_directory: &str) -> Result<(u8, String)> {
    // PrjInfo v4 loads the table at plaintext 0x194, stride 0x94. A DataNN
    // directory is one-based, while table and wire station IDs are zero-based.
    // The human-readable name (e.g. CS2) is independent of that numeric ID.
    let data_number = data_directory
        .strip_prefix("Data")
        .and_then(|number| number.parse::<u8>().ok())
        .filter(|number| (1..=63).contains(number))
        .ok_or_else(|| format_error("station directory must be Data01..Data63"))?;
    let station = data_number - 1;
    let offset = 0x194 + usize::from(station) * 0x94;
    if read_u32(bytes, offset)? != u32::from(station) {
        return Err(format_error(
            "station table ID does not match DataNN directory",
        ));
    }
    let name_bytes = bytes
        .get(offset + 8..offset + 40)
        .ok_or_else(|| format_error("station name record is truncated"))?;
    let station_name = decode_c_string(name_bytes)?;
    if station_name.is_empty() {
        return Err(format_error("selected station name is empty"));
    }
    Ok((station, station_name))
}

fn decode_c_string(bytes: &[u8]) -> Result<String> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    decode_text(&bytes[..end]).map(|text| text.into_owned())
}

fn decode_text(bytes: &[u8]) -> Result<Cow<'_, str>> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(Cow::Borrowed(text));
    }
    let (text, _, had_errors) = GBK.decode(bytes);
    if had_errors {
        Err(format_error("text is neither valid UTF-8 nor valid GBK"))
    } else {
        Ok(text)
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    let value = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| format_error(format!("missing u16 at offset {offset}")))?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| format_error(format!("missing u32 at offset {offset}")))?;
    Ok(u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

fn read_f32(bytes: &[u8], offset: usize) -> Result<f32> {
    Ok(f32::from_bits(read_u32(bytes, offset)?))
}

fn format_error(message: impl Into<String>) -> Error {
    Error::InvalidArgument(format!("invalid UWin project: {}", message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vendor_unit_bytes() -> Vec<u8> {
        // Use the retained vendor subset when present (workspace-root
        // tests/fixtures/snet-project/; provenance in local notes); local binary fixtures are
        // intentionally not distributed by this repository, so a clean checkout
        // falls back to an equivalent synthetic table.
        if let Some(bytes) = crate::field_fixture("snet-project/unit-subset.bin") {
            return bytes;
        }
        let mut bytes = vec![0; 76];
        bytes[..4].copy_from_slice(&2_u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&3_u32.to_le_bytes());
        for (group, entries) in [
            (0_u32, vec![(0_u32, "阿米", "am")]),
            (4, vec![(2048, "开尔文", "K"), (2049, "摄氏度", "℃")]),
            (32, vec![(16384, "百分号", "%"), (16385, "吨每小时", "t/h")]),
        ] {
            let mut header = vec![0; 136];
            header[..4].copy_from_slice(&group.to_le_bytes());
            header[68..72].copy_from_slice(&(entries.len() as u32).to_le_bytes());
            bytes.extend(header);
            for (id, name, symbol) in entries {
                let mut entry = vec![0; 196];
                entry[..4].copy_from_slice(&id.to_le_bytes());
                entry[4..4 + name.len()].copy_from_slice(name.as_bytes());
                entry[68..68 + symbol.len()].copy_from_slice(symbol.as_bytes());
                bytes.extend(entry);
            }
        }
        bytes
    }

    fn header_and_records(header_len: usize, count_offset: usize, records: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0; header_len];
        bytes[count_offset..count_offset + 4]
            .copy_from_slice(&(records.len() as u32).to_le_bytes());
        for record in records {
            bytes.extend_from_slice(record);
        }
        bytes
    }

    fn project_cfg() -> Vec<u8> {
        let mut bytes = vec![0; 512];
        bytes[PROJECT_CFG_NAME_OFFSET..PROJECT_CFG_NAME_OFFSET + 12]
            .copy_from_slice(b"Test_Project");
        bytes[412..416].copy_from_slice(b"CS2\0");
        bytes
    }

    #[test]
    fn station_ids_come_from_table_and_directory_not_cs_labels() {
        assert_eq!(
            parse_station(&project_cfg(), "Data01").unwrap(),
            (0, "CS2".into())
        );
        let mut cfg = project_cfg();
        cfg.resize(1024, 0);
        let record = 0x194 + 2 * 0x94;
        cfg[record..record + 4].copy_from_slice(&2_u32.to_le_bytes());
        cfg[record + 8..record + 14].copy_from_slice(b"Boiler");
        assert_eq!(parse_station(&cfg, "Data03").unwrap(), (2, "Boiler".into()));
        cfg[record] = 7;
        assert!(parse_station(&cfg, "Data03").is_err());
        for directory in ["Data00", "Data64", "DataX", "Other"] {
            assert!(parse_station(&cfg, directory).is_err());
        }
        assert!(parse_station(&cfg[..420], "Data03").is_err());
    }

    #[test]
    fn vendor_unit_table_resolves_packed_symbols_names_and_zero() {
        let bytes = vendor_unit_bytes();
        let catalog = UnitCatalog::parse_ini(&bytes).unwrap();
        assert_eq!(catalog.get(0), Some("am"));
        assert_eq!(catalog.get(0x8000), Some("阿米"));
        assert_eq!(catalog.get(0x0801), Some("℃"));
        assert_eq!(catalog.get(0x8801), Some("摄氏度"));
        assert_eq!(catalog.get(0x4000), Some("%"));
        assert_eq!(catalog.get(0x4001), Some("t/h"));
        assert_eq!(catalog.get(u32::MAX), None);
        assert_eq!(catalog.get(0x0802), None);
    }

    #[test]
    fn rejects_truncated_inconsistent_and_duplicate_unit_tables() {
        let bytes = vendor_unit_bytes();
        assert!(UnitCatalog::parse_ini(&bytes[..75]).is_err());
        assert!(UnitCatalog::parse_ini(&bytes[..bytes.len() - 1]).is_err());
        let mut bad = bytes.to_vec();
        bad[4..8].copy_from_slice(&34_u32.to_le_bytes());
        assert!(UnitCatalog::parse_ini(&bad).is_err());
        let mut bad = bytes.to_vec();
        bad[76 + 68..76 + 72].copy_from_slice(&513_u32.to_le_bytes());
        assert!(UnitCatalog::parse_ini(&bad).is_err());
        let mut bad = bytes.to_vec();
        bad[76 + 136..76 + 140].copy_from_slice(&512_u32.to_le_bytes());
        assert!(UnitCatalog::parse_ini(&bad).is_err());
        let mut bad = bytes.to_vec();
        bad.push(0);
        assert!(UnitCatalog::parse_ini(&bad).is_err());
    }

    #[test]
    fn unit_zero_is_valid_and_all_ones_is_unconfigured() {
        let mut row = vec![0; BASE_RECORD_LEN];
        row[8..12].copy_from_slice(b"TAG0");
        let units = UnitCatalog::parse_ini(b"[Unit]\n0=am\n").unwrap();
        for id in [0, u32::MAX] {
            row[40..44].copy_from_slice(&id.to_le_bytes());
            let base = header_and_records(BASE_HEADER_LEN, 8, &[row.clone()]);
            let catalog =
                parse_project_bytes(&project_cfg(), &base, None, None, &units, "Data01".into())
                    .unwrap();
            assert_eq!(catalog.points[0].unit_id, (id != u32::MAX).then_some(id));
            assert_eq!(
                catalog.points[0].unit.as_deref(),
                if id == 0 { Some("am") } else { None }
            );
        }
    }

    #[test]
    fn parses_mapping_comment_range_type_and_unit() {
        let info_id = 0x0160_1234_u32;
        let mut base_record = vec![0; BASE_RECORD_LEN];
        base_record[0..4].copy_from_slice(&info_id.to_le_bytes());
        base_record[8..14].copy_from_slice(b"TI1001");
        base_record[40..44].copy_from_slice(&5_u32.to_le_bytes());
        base_record[48..52].copy_from_slice(&999_u32.to_le_bytes());
        let base = header_and_records(BASE_HEADER_LEN, 8, &[base_record]);

        let mut info_record = vec![0; INFO_RECORD_LEN];
        info_record[0..4].copy_from_slice(&0x1234_u32.to_le_bytes());
        let comment = [0xB2, 0xE2, 0xCA, 0xD4]; // GBK: 测试
        info_record[4..8].copy_from_slice(&comment);
        let info = header_and_records(INFO_HEADER_LEN, 4, &[info_record]);

        let mut dev_record = vec![0; DEV_RECORD_LEN];
        dev_record[0..2].copy_from_slice(&0x1234_u16.to_le_bytes());
        dev_record[2..4].copy_from_slice(&1_u16.to_le_bytes());
        dev_record[14] = 7;
        dev_record[15] = 3;
        dev_record[44..48].copy_from_slice(&1_u32.to_le_bytes());
        dev_record[48..52].copy_from_slice(&200.0_f32.to_le_bytes());
        dev_record[52..56].copy_from_slice(&(-50.0_f32).to_le_bytes());
        let dev = header_and_records(DEV_HEADER_LEN, 4, &[dev_record]);
        let units = UnitCatalog::parse_ini("[Unit]\n5=摄氏度\n".as_bytes()).unwrap();

        let catalog = parse_project_bytes(
            &project_cfg(),
            &base,
            Some(&info),
            Some(&dev),
            &units,
            "Data01".into(),
        )
        .unwrap();

        assert_eq!(catalog.project_name, "Test_Project");
        assert_eq!(
            catalog.wire_project_id.as_deref(),
            Some("0x0000000000000000")
        );
        assert_eq!(catalog.station, 0);
        assert_eq!(catalog.station_name, "CS2");
        assert_eq!(catalog.points.len(), 1);
        let point = &catalog.points[0];
        assert_eq!(point.packed_index, 0x1234);
        assert_eq!(point.info_id, info_id);
        assert_eq!(point.tag, "TI1001");
        assert_eq!(point.comment.as_deref(), Some("测试"));
        assert_eq!(point.unit.as_deref(), Some("摄氏度"));
        assert_eq!(point.unit_id, Some(5));
        assert_eq!(point.base_flags, 0x0160);
        assert_eq!(point.engineering_low, Some(-50.0));
        assert_eq!(point.engineering_high, Some(200.0));
        assert_eq!(point.value_type, ProjectValueType::Int32);
        assert_eq!(point.module_address, Some(3));
        assert_eq!(point.channel, Some(7));
    }

    #[test]
    fn normalizes_dev_v1_scale_and_io_link() {
        // Field dev_v1.db layout (UWin 1.07a): +2 I/O flag, module at +12,
        // channel at +13, 0xc0 marker at +15, then the dev.db row with 4 extra
        // bytes at +48 (scale flag +44, high +52, low +56, slope +60).
        let mut row = vec![0_u8; 68];
        row[0..2].copy_from_slice(&0x0077_u16.to_le_bytes());
        row[2..4].copy_from_slice(&1_u16.to_le_bytes());
        row[12] = 7;
        row[13] = 7;
        row[15] = 0xc0;
        row[44..48].copy_from_slice(&1_u32.to_le_bytes());
        row[52..56].copy_from_slice(&360.0_f32.to_le_bytes());
        row[56..60].copy_from_slice(&0.0_f32.to_le_bytes());
        row[60..64].copy_from_slice(&1.0_f32.to_le_bytes());
        let mut bytes = vec![0_u8; DEV_HEADER_LEN];
        bytes[4..8].copy_from_slice(&1_u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&2_u32.to_le_bytes());
        bytes.extend_from_slice(&row);

        let normalized = normalize_dev_v1(&bytes).unwrap();
        let record = &normalized[DEV_HEADER_LEN..];
        assert_eq!(record.len(), DEV_RECORD_LEN);
        assert_eq!(record[15], 7, "module address");
        assert_eq!(record[14], 7, "channel");
        assert_eq!(
            u32::from_le_bytes(record[44..48].try_into().unwrap()),
            1,
            "scale flag"
        );
        assert_eq!(
            f32::from_le_bytes(record[48..52].try_into().unwrap()),
            360.0,
            "engineering high"
        );
        assert_eq!(
            f32::from_le_bytes(record[52..56].try_into().unwrap()),
            0.0,
            "engineering low"
        );
        assert_eq!(
            f32::from_le_bytes(record[56..60].try_into().unwrap()),
            1.0,
            "slope"
        );
    }

    #[test]
    fn leaves_absent_metadata_unknown_without_guessing() {
        let info_id = 0x0120_0042_u32;
        let mut base_record = vec![0; BASE_RECORD_LEN];
        base_record[0..4].copy_from_slice(&info_id.to_le_bytes());
        base_record[8..14].copy_from_slice(b"PI0042");
        let base = header_and_records(BASE_HEADER_LEN, 8, &[base_record]);

        let catalog = parse_project_bytes(
            &project_cfg(),
            &base,
            None,
            None,
            &UnitCatalog::default(),
            "Data01".into(),
        )
        .unwrap();
        let point = &catalog.points[0];
        assert_eq!(point.value_type, ProjectValueType::Float32);
        assert_eq!(point.comment, None);
        assert_eq!(point.unit, None);
        assert_eq!(point.engineering_low, None);
        assert_eq!(point.module_address, None);
    }

    #[test]
    fn keeps_scaling_but_omits_placeholder_io_for_derived_points() {
        let info_id = 0x0120_0042_u32;
        let mut base_record = vec![0; BASE_RECORD_LEN];
        base_record[0..4].copy_from_slice(&info_id.to_le_bytes());
        base_record[8..14].copy_from_slice(b"PIC042");
        let base = header_and_records(BASE_HEADER_LEN, 8, &[base_record]);

        let mut dev_record = vec![0; DEV_RECORD_LEN];
        dev_record[0..2].copy_from_slice(&0x0042_u16.to_le_bytes());
        dev_record[44..48].copy_from_slice(&1_u32.to_le_bytes());
        dev_record[48..52].copy_from_slice(&100.0_f32.to_le_bytes());
        dev_record[52..56].copy_from_slice(&0.0_f32.to_le_bytes());
        let dev = header_and_records(DEV_HEADER_LEN, 4, &[dev_record]);

        let catalog = parse_project_bytes(
            &project_cfg(),
            &base,
            None,
            Some(&dev),
            &UnitCatalog::default(),
            "Data01".into(),
        )
        .unwrap();
        let point = &catalog.points[0];
        assert_eq!(point.engineering_low, Some(0.0));
        assert_eq!(point.engineering_high, Some(100.0));
        assert_eq!(point.module_address, None);
        assert_eq!(point.channel, None);
    }

    #[test]
    fn rejects_declared_record_count_mismatch() {
        let mut base = vec![0; BASE_HEADER_LEN];
        base[8..12].copy_from_slice(&1_u32.to_le_bytes());
        let error = parse_project_bytes(
            &project_cfg(),
            &base,
            None,
            None,
            &UnitCatalog::default(),
            "Data01".into(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("declares 1 records but contains 0"));
    }
}
