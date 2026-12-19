//! Header parsers for the compiled APU artifacts next to `CtrlPrjSrc.iec`.
//!
//! Three files matter, and all three are read-only inputs:
//!
//! * `ArithID.def` — 16-byte version (`20180807.02`), the project ID bytes at
//!   `0x10`, then `u32 id_count` at `0x18` and `u32 entry_count` at `0x1C`,
//!   32 reserved bytes, and an opaque typed-token payload from `0x40`.
//!   The payload layout is **not** decoded: it only becomes meaningful with the
//!   vendor editor's implementation or the controller's `apu` engine, so this
//!   module exposes the header and the payload size and stops there.
//! * `eng00001.prj` — the controller-side program table. The controller `apu`
//!   process opens exactly this name (`[apu] open eng00001.prj failed`), checks
//!   the `UWinIEC V2.01, FMT20180831` format and the project ID, and keeps the
//!   FBD capacity in the header.
//! * `eng00002.prj(.ext)` — the workstation-side `UWinIEC` container. `.ext`
//!   adds the debug/monitor symbol section (variable names + source paths), so
//!   it is larger while sharing the same header.
//!
//! Cross-file invariants verified on both available projects:
//!
//! ```text
//! ArithID.def 0x18/0x1C      == CtrlPrjSrc.iec record 6 fields 2/12
//! ArithID.def project bytes  == ProjectCfg.cfg plaintext 0x14
//! eng00001/00002 project ID  == ProjectCfg.cfg plaintext 0x14
//! eng00002 0x28              == file length
//! eng00001 0x34              == eng00002 u16@0x2E == structctl.db u32@0x04
//! eng00001 0x38              == CtrlPrjSrc.iec record 6 field 1 (base cycle)
//! ```
//!
//! `structctl.db` itself is `0x48` header bytes followed by
//! `control_structures × 136` records; the count at `u32@0x04` matches the two
//! compiled heads on both projects (1286 and 1323).

use serde::Serialize;
use snet_protocol::{Error, Result};

use crate::arith::ARITH_HEADER as ARITH_HEADER_LEN;
const IEC_CONTAINER_HEADER_LEN: usize = 0x34;
const PROGRAM_TABLE_HEADER_LEN: usize = 0x40;
const STRUCTCTL_HEADER_LEN: usize = 0x48;
const STRUCTCTL_RECORD_LEN: usize = 136;

#[derive(Clone, Debug, Serialize)]
pub struct ArithDefHeader {
    pub version: String,
    pub project_id: Option<u64>,
    pub project_id_hex: Option<String>,
    /// ArithID id count (2686 in CS02, 2532 in CS01).
    pub id_count: u32,
    /// ArithID entry count (3431 / 3366), mirrored by `CtrlPrjSrc.iec` field 12.
    pub entry_count: u32,
    pub payload_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompiledKind {
    /// `eng00001.prj`: the table the controller `apu` process reads.
    ProgramTable,
    /// `eng00002.prj` / `.ext`: the `UWinIEC` container.
    IecContainer,
}

#[derive(Clone, Debug, Serialize)]
pub struct CompiledHead {
    pub kind: CompiledKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Opaque 4 bytes after the format string; exposed because its value differs
    /// between projects (0x74000000 / 0x0F000000 / 0x3000000 observed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format_flags: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared_len: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_bytes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arith_id_count: Option<u32>,
    /// Number of `structctl.db` records the program was built for.
    /// `0xFFFF` in the header of an empty container means "none".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_structures: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_cycle_ms: Option<u32>,
    /// Maximum FBD index (0x4000 observed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fbd_capacity: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trailing_marker: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StructCtlHeader {
    pub count: u32,
    pub record_bytes: usize,
    pub records: usize,
}

/// Parse the `ArithID.def` header. The token payload is intentionally opaque.
pub fn parse_arith_def(bytes: &[u8]) -> Result<ArithDefHeader> {
    if bytes.len() < ARITH_HEADER_LEN {
        return Err(invalid(format!(
            "ArithID.def is {} bytes; need at least {ARITH_HEADER_LEN}",
            bytes.len()
        )));
    }
    let version = read_ascii_z(&bytes[..16], "ArithID.def version")?;
    if !version.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        return Err(invalid(format!(
            "unsupported ArithID.def version {version:?}"
        )));
    }
    let project_id = read_u64(bytes, 0x10);
    Ok(ArithDefHeader {
        version,
        project_id,
        project_id_hex: project_id.map(|id| format!("0x{id:016X}")),
        id_count: read_u32(bytes, 0x18)?,
        entry_count: read_u32(bytes, 0x1C)?,
        payload_bytes: (bytes.len() - ARITH_HEADER_LEN) as u64,
    })
}

/// Parse an `eng00001.prj` / `eng00002.prj` / `.ext` header.
pub fn parse_compiled_head(bytes: &[u8]) -> Result<CompiledHead> {
    if bytes.starts_with(b"UWinIEC") {
        return parse_iec_container(bytes);
    }
    parse_program_table(bytes)
}

fn parse_program_table(bytes: &[u8]) -> Result<CompiledHead> {
    if bytes.len() < PROGRAM_TABLE_HEADER_LEN {
        return Err(invalid(format!(
            "compiled program is {} bytes; need at least {PROGRAM_TABLE_HEADER_LEN}",
            bytes.len()
        )));
    }
    let project_id =
        read_u64(bytes, 4).ok_or_else(|| invalid("compiled program has no project ID"))?;
    if project_id == 0 {
        return Err(invalid(
            "compiled program has a zero project ID; unsupported layout",
        ));
    }
    let raw_arith_id_count = read_u32(bytes, 0x0c)?;
    if raw_arith_id_count > 1_000_000 {
        return Err(invalid(format!(
            "compiled program declares {raw_arith_id_count} ArithID entries"
        )));
    }
    // An empty project stub (Cfg/apu in a real project) carries zero here; the
    // rest of that short header is template garbage, so only the fields that
    // are known to be valid (project ID, base cycle) are reported.
    let stub = raw_arith_id_count == 0;
    let arith_id_count = (raw_arith_id_count > 0).then_some(raw_arith_id_count);
    Ok(CompiledHead {
        kind: CompiledKind::ProgramTable,
        format: None,
        format_flags: None,
        project_id: Some(project_id),
        project_id_hex: Some(format!("0x{project_id:016X}")),
        declared_len: None,
        head_bytes: (!stub).then(|| read_u32(bytes, 0).ok()).flatten(),
        arith_id_count,
        control_structures: (!stub)
            .then(|| read_u32(bytes, 0x34).ok())
            .flatten()
            .filter(|value| *value != 0),
        base_cycle_ms: read_u32(bytes, 0x38).ok().filter(|value| *value != 0),
        fbd_capacity: (!stub)
            .then(|| read_u32(bytes, 0x2c).ok())
            .flatten()
            .filter(|value| *value != 0),
        trailing_marker: (!stub).then(|| read_u32(bytes, 0x3c).ok()).flatten(),
    })
}

fn parse_iec_container(bytes: &[u8]) -> Result<CompiledHead> {
    if bytes.len() < IEC_CONTAINER_HEADER_LEN {
        return Err(invalid(format!(
            "UWinIEC container is {} bytes; need at least {IEC_CONTAINER_HEADER_LEN}",
            bytes.len()
        )));
    }
    let header = &bytes[..IEC_CONTAINER_HEADER_LEN];
    let format = read_ascii_z(header, "UWinIEC format string")?;
    if !format.starts_with("UWinIEC") {
        return Err(invalid(format!(
            "unexpected UWinIEC format string {format:?}"
        )));
    }
    let project_id = read_u64(bytes, 0x20).ok_or_else(|| invalid("container has no project ID"))?;
    if project_id == 0 {
        return Err(invalid("container has a zero project ID"));
    }
    // u16@0x2C is 0 in populated containers and 0xFFFF in the empty stub;
    // u16@0x2E is the structctl count (0x0506 = 1286, 0x052B = 1323).
    let marker = read_u16(bytes, 0x2c);
    let structure_count = read_u16(bytes, 0x2e)
        .map(u32::from)
        .filter(|value| *value != 0 && *value != u32::from(u16::MAX));
    Ok(CompiledHead {
        kind: CompiledKind::IecContainer,
        format: Some(format),
        format_flags: read_u32(bytes, 0x1c).ok(),
        project_id: Some(project_id),
        project_id_hex: Some(format!("0x{project_id:016X}")),
        declared_len: read_u32(bytes, 0x28).ok(),
        head_bytes: None,
        arith_id_count: read_u32(bytes, 0x30).ok().filter(|value| *value != 0),
        control_structures: structure_count.filter(|_| marker != Some(u16::MAX)),
        base_cycle_ms: None,
        fbd_capacity: None,
        trailing_marker: None,
    })
}

/// Parse the `structctl.db` header and verify the fixed 136-byte record grid.
pub fn parse_structctl(bytes: &[u8]) -> Result<StructCtlHeader> {
    if bytes.len() < STRUCTCTL_HEADER_LEN {
        return Err(invalid(format!(
            "structctl.db is {} bytes; need at least {STRUCTCTL_HEADER_LEN}",
            bytes.len()
        )));
    }
    let count = read_u32(bytes, 4)?;
    let payload = bytes.len() - STRUCTCTL_HEADER_LEN;
    if !payload.is_multiple_of(STRUCTCTL_RECORD_LEN) {
        return Err(invalid(format!(
            "structctl.db payload is {payload} bytes; not a multiple of {STRUCTCTL_RECORD_LEN}"
        )));
    }
    let records = payload / STRUCTCTL_RECORD_LEN;
    if records != count as usize {
        return Err(invalid(format!(
            "structctl.db declares {count} records but contains {records}"
        )));
    }
    Ok(StructCtlHeader {
        count,
        record_bytes: STRUCTCTL_RECORD_LEN,
        records,
    })
}

fn read_ascii_z(bytes: &[u8], what: &str) -> Result<String> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    if end == 0 {
        return Err(invalid(format!("{what} is empty")));
    }
    std::str::from_utf8(&bytes[..end])
        .map(str::to_owned)
        .map_err(|_| invalid(format!("{what} is not ASCII")))
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let raw = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let raw = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| invalid(format!("missing u32 at offset 0x{offset:X}")))?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let raw = bytes.get(offset..offset + 8)?;
    Some(u64::from_le_bytes([
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
    ]))
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidArgument(format!("invalid UWin APU artifact: {}", message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arith() -> Vec<u8> {
        let mut bytes = vec![0; ARITH_HEADER_LEN + 64];
        bytes[..12].copy_from_slice(b"20180807.02\0");
        bytes[0x10..0x18].copy_from_slice(&0x0123_4567_89AB_CDEF_u64.to_le_bytes());
        bytes[0x18..0x1c].copy_from_slice(&2686_u32.to_le_bytes());
        bytes[0x1c..0x20].copy_from_slice(&3431_u32.to_le_bytes());
        bytes
    }

    fn container(len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len.max(IEC_CONTAINER_HEADER_LEN)];
        let format = b"UWinIEC V2.01, FMT20180831";
        bytes[..format.len()].copy_from_slice(format);
        bytes[0x1c..0x20].copy_from_slice(&0x7400_0000_u32.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&0x0123_4567_89AB_CDEF_u64.to_le_bytes());
        let len = bytes.len() as u32;
        bytes[0x28..0x2c].copy_from_slice(&len.to_le_bytes());
        bytes[0x2e..0x30].copy_from_slice(&1286_u16.to_le_bytes());
        bytes[0x30..0x34].copy_from_slice(&2686_u32.to_le_bytes());
        bytes
    }

    fn program_table() -> Vec<u8> {
        let mut bytes = vec![0; 0x40];
        bytes[0..4].copy_from_slice(&0x310_u32.to_le_bytes());
        bytes[4..12].copy_from_slice(&0x0123_4567_89AB_CDEF_u64.to_le_bytes());
        bytes[0x0c..0x10].copy_from_slice(&2686_u32.to_le_bytes());
        bytes[0x2c..0x30].copy_from_slice(&0x4000_u32.to_le_bytes());
        bytes[0x34..0x38].copy_from_slice(&1286_u32.to_le_bytes());
        bytes[0x38..0x3c].copy_from_slice(&50_u32.to_le_bytes());
        bytes[0x3c..0x40].copy_from_slice(&0xffff_fffe_u32.to_le_bytes());
        bytes
    }

    #[test]
    fn parses_arith_header_and_keeps_the_payload_opaque() {
        let header = parse_arith_def(&arith()).unwrap();
        assert_eq!(header.version, "20180807.02");
        assert_eq!(header.project_id, Some(0x0123_4567_89AB_CDEF));
        assert_eq!(header.id_count, 2686);
        assert_eq!(header.entry_count, 3431);
        assert_eq!(header.payload_bytes, 64);
    }

    #[test]
    fn parses_both_compiled_heads() {
        let table = parse_compiled_head(&program_table()).unwrap();
        assert_eq!(table.kind, CompiledKind::ProgramTable);
        assert_eq!(table.head_bytes, Some(0x310));
        assert_eq!(table.fbd_capacity, Some(0x4000));
        assert_eq!(table.control_structures, Some(1286));
        assert_eq!(table.base_cycle_ms, Some(50));

        let container = parse_compiled_head(&container(512)).unwrap();
        assert_eq!(container.kind, CompiledKind::IecContainer);
        assert_eq!(
            container.format.as_deref(),
            Some("UWinIEC V2.01, FMT20180831")
        );
        assert_eq!(container.declared_len, Some(512));
        assert_eq!(container.control_structures, Some(1286));
        assert_eq!(container.arith_id_count, Some(2686));
    }

    #[test]
    fn rejects_a_container_with_mismatched_or_absent_fields() {
        let mut bytes = container(128);
        bytes[0x20..0x28].fill(0);
        assert!(parse_compiled_head(&bytes).is_err());
        let mut bytes = container(128);
        bytes[0] = b'X';
        assert!(parse_compiled_head(&bytes).is_err());
    }

    #[test]
    fn parses_the_structctl_grid() {
        let mut bytes = vec![0; STRUCTCTL_HEADER_LEN + 2 * STRUCTCTL_RECORD_LEN];
        bytes[4..8].copy_from_slice(&2_u32.to_le_bytes());
        let header = parse_structctl(&bytes).unwrap();
        assert_eq!(header.count, 2);
        assert_eq!(header.records, 2);
        bytes.extend_from_slice(&[0; 3]);
        assert!(parse_structctl(&bytes).is_err());
    }
}
