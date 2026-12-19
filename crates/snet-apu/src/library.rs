//! Offline block-type dictionaries that ship with UWin, so an APU project can be
//! named without running the vendor editor.
//!
//! Two files are used:
//!
//! * `System/Dodef_0.sfb` (identical to `Dodef_1.sfb`) — the FBD algorithm-block
//!   library. Each definition occupies four 64-byte records:
//!
//!   ```text
//!   +0x00 u32 block type id      (1..=198 observed)
//!   +0x04 u32 parameter count    (19 for DVDRV, 9 for PID1, 2 for ALGFX)
//!   +0x08 u32 flags              (0x00/0x01/0x08/0x09/0x20 observed)
//!   +0x0c ASCII type name        (AND6, MOVE, PID1, ALGFX …)
//!   +0x4c ASCII type name again  (used as the record signature)
//!   +0x8c GBK short name         (逻辑与, 赋值, 无扰PID, 数学函数 …)
//!   +0xcc GBK description        (input/output counts and behaviour)
//!   ```
//!
//! * `System/FBDPlat_<platform>.cnf` — the block-type whitelist for one
//!   controller platform (`100` is the UW500a package). Header is 28 bytes
//!   (`u16 platform` at offset 2), then 4-byte entries `(u16 id, u16 flags)`.
//!
//! Both parsers only read the files and never execute vendor code. Unknown or
//! truncated data is an error, not a guess.

use encoding_rs::GBK;
use serde::Serialize;
use snet_protocol::{Error, Result};
use std::collections::BTreeMap;

const DODEF_RECORD_LEN: usize = 0x40;
const DODEF_NAME2_OFFSET: usize = 0x4c;
const DODEF_NAME_ZH_OFFSET: usize = 0x8c;
const DODEF_DESCRIPTION_OFFSET: usize = 0xcc;
const DODEF_DESCRIPTION_LEN: usize = 0xe0;
const FBD_PLATFORM_HEADER_LEN: usize = 28;

#[derive(Clone, Debug, Serialize)]
pub struct ApuBlockType {
    pub id: u32,
    /// Library "parameter" count. This is the count shown in the block
    /// property dialog, not the pin count (PID1 has 9 parameters and 15 pins).
    pub params: u32,
    pub flags: u32,
    pub name: String,
    pub name_zh: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ApuBlockLibrary {
    /// Block type id -> definition. 150 strict definitions were recovered from
    /// the shipped `Dodef_0.sfb`; the ids used by real projects all resolve.
    pub types: BTreeMap<u32, ApuBlockType>,
    /// Number of record signatures that were skipped as incomplete/duplicated.
    pub skipped: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuPlatformBlocks {
    pub platform: u16,
    /// Block type id -> flags (`0xCC01` / `0xCC02` in the shipped files).
    pub blocks: BTreeMap<u16, u16>,
}

/// Parse `System/Dodef_*.sfb`.
pub fn parse_dodef(bytes: &[u8]) -> Result<ApuBlockLibrary> {
    if bytes.len() < 4 * DODEF_RECORD_LEN {
        return Err(invalid(format!(
            "block library is {} bytes; too short for one definition",
            bytes.len()
        )));
    }
    let mut library = ApuBlockLibrary::default();
    let mut offset = 0;
    while offset + DODEF_DESCRIPTION_OFFSET + DODEF_DESCRIPTION_LEN <= bytes.len() {
        let Some(candidate) = read_definition(bytes, offset) else {
            offset += 1;
            continue;
        };
        let record_end = offset + 4 * DODEF_RECORD_LEN;
        let complete = record_end <= bytes.len();
        match library.types.get(&candidate.id) {
            None if complete => {
                library.types.insert(candidate.id, candidate);
            }
            Some(existing)
                if existing.description.is_empty() && !candidate.description.is_empty() =>
            {
                library.types.insert(candidate.id, candidate);
                library.skipped += 1;
            }
            _ => library.skipped += 1,
        }
        // The signature is unique per definition; step past its first record
        // but keep scanning byte-wise so an off-by-record layout still works.
        offset += 1;
    }
    if library.types.is_empty() {
        return Err(invalid(
            "no algorithm-block definitions found; this is not a UWin Dodef_*.sfb library",
        ));
    }
    Ok(library)
}

fn read_definition(bytes: &[u8], offset: usize) -> Option<ApuBlockType> {
    let id = read_u32(bytes, offset)?;
    if !(1..=4095).contains(&id) {
        return None;
    }
    let params = read_u32(bytes, offset + 4)?;
    let flags = read_u32(bytes, offset + 8)?;
    if params > 64 || flags > 0x1_0000 {
        return None;
    }
    let name = read_ascii(bytes, offset + 0x0c, 16)?;
    if !is_type_name(&name) {
        return None;
    }
    // The same name repeats one record later; this is what makes the scan
    // reliable in a file without an index.
    let name2 = read_ascii(bytes, offset + DODEF_NAME2_OFFSET, 16)?;
    if name != name2 {
        return None;
    }
    let name_zh = read_gbk_z(bytes, offset + DODEF_NAME_ZH_OFFSET, 0x40);
    let description = read_gbk_z(
        bytes,
        offset + DODEF_DESCRIPTION_OFFSET,
        DODEF_DESCRIPTION_LEN,
    );
    if name_zh.is_empty() && description.is_empty() {
        return None;
    }
    Some(ApuBlockType {
        id,
        params,
        flags,
        name,
        name_zh,
        description,
    })
}

fn is_type_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    name.len() <= 16
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && !name.ends_with('_')
}

/// Parse `System/FBDPlat_<platform>.cnf`.
pub fn parse_fbd_platform(bytes: &[u8]) -> Result<ApuPlatformBlocks> {
    if bytes.len() < FBD_PLATFORM_HEADER_LEN + 4 {
        return Err(invalid(format!(
            "FBD platform file is {} bytes; too short",
            bytes.len()
        )));
    }
    let payload = &bytes[FBD_PLATFORM_HEADER_LEN..];
    if !payload.len().is_multiple_of(4) {
        return Err(invalid(format!(
            "FBD platform payload is {} bytes; expected 4-byte entries",
            payload.len()
        )));
    }
    let platform = read_u16(bytes, 2).ok_or_else(|| invalid("FBD platform header is truncated"))?;
    if platform == 0 || platform > 9999 {
        return Err(invalid(format!(
            "FBD platform id {platform} is implausible"
        )));
    }
    let mut blocks = BTreeMap::new();
    for entry in payload.as_chunks::<4>().0 {
        let id = u16::from_le_bytes([entry[0], entry[1]]);
        let flags = u16::from_le_bytes([entry[2], entry[3]]);
        blocks.insert(id, flags);
    }
    if blocks.is_empty() {
        return Err(invalid("FBD platform file lists no block types"));
    }
    Ok(ApuPlatformBlocks { platform, blocks })
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let raw = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let raw = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn read_ascii(bytes: &[u8], offset: usize, max: usize) -> Option<String> {
    let field = bytes.get(offset..offset + max)?;
    let end = field.iter().position(|byte| *byte == 0).unwrap_or(max);
    if end == 0 {
        return None;
    }
    std::str::from_utf8(&field[..end]).ok().map(str::to_owned)
}

/// Decode a NUL-terminated GBK field. Vendor descriptions are sometimes cut at
/// a record boundary, so invalid trailing bytes are replaced instead of failing.
fn read_gbk_z(bytes: &[u8], offset: usize, max: usize) -> String {
    let Some(field) = bytes.get(offset..offset + max) else {
        return String::new();
    };
    let end = field.iter().position(|byte| *byte == 0).unwrap_or(max);
    let (text, _, _) = GBK.decode(&field[..end]);
    text.trim().to_owned()
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidArgument(format!(
        "invalid UWin algorithm library: {}",
        message.into()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dodef() -> Vec<u8> {
        let mut bytes = vec![0; 4 * DODEF_RECORD_LEN];
        // One definition with a deliberately off-record start (offset 4) to
        // exercise the byte-wise scan.
        let offset = 4;
        bytes[offset..offset + 4].copy_from_slice(&168_u32.to_le_bytes());
        bytes[offset + 4..offset + 8].copy_from_slice(&9_u32.to_le_bytes());
        bytes[offset + 8..offset + 12].copy_from_slice(&32_u32.to_le_bytes());
        bytes[offset + 0x0c..offset + 0x0c + 4].copy_from_slice(b"PID1");
        bytes[offset + 0x4c..offset + 0x4c + 4].copy_from_slice(b"PID1");
        bytes[offset + 0x8c..offset + 0x8c + 7]
            .copy_from_slice(&[0xce, 0xde, 0xc8, 0xc5, b'P', b'I', b'D']);
        bytes[offset + 0xcc..offset + 0xcc + 7].copy_from_slice(b"15 pins");
        bytes.resize(offset + 0xcc + DODEF_DESCRIPTION_LEN + 4, 0);
        bytes
    }

    fn platform() -> Vec<u8> {
        let mut bytes = vec![0; FBD_PLATFORM_HEADER_LEN + 8];
        bytes[2..4].copy_from_slice(&100_u16.to_le_bytes());
        bytes[28..30].copy_from_slice(&168_u16.to_le_bytes());
        bytes[30..32].copy_from_slice(&0xcc02_u16.to_le_bytes());
        bytes[32..34].copy_from_slice(&22_u16.to_le_bytes());
        bytes[34..36].copy_from_slice(&0xcc01_u16.to_le_bytes());
        bytes
    }

    #[test]
    fn parses_a_block_library_definition() {
        let library = parse_dodef(&dodef()).unwrap();
        let pid = library.types.get(&168).unwrap();
        assert_eq!(pid.name, "PID1");
        assert_eq!(pid.name_zh, "无扰PID");
        assert_eq!(pid.params, 9);
        assert_eq!(pid.flags, 32);
        assert!(pid.description.starts_with("15 pins"));
    }

    #[test]
    fn rejects_a_file_that_is_not_a_block_library() {
        let error = parse_dodef(&vec![0; 1024]).unwrap_err().to_string();
        assert!(error.contains("not a UWin Dodef"), "{error}");
    }

    #[test]
    fn parses_the_platform_whitelist() {
        let parsed = parse_fbd_platform(&platform()).unwrap();
        assert_eq!(parsed.platform, 100);
        assert_eq!(parsed.blocks.get(&168), Some(&0xcc02));
        assert_eq!(parsed.blocks.get(&22), Some(&0xcc01));
    }

    #[test]
    fn rejects_a_truncated_platform_file() {
        let mut bytes = platform();
        bytes.push(0);
        let error = parse_fbd_platform(&bytes).unwrap_err().to_string();
        assert!(error.contains("4-byte entries"), "{error}");
    }
}
