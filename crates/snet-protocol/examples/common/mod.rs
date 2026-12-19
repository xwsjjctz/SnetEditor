//! Shared SF/PDO framing and hex helpers for the SNet example tools.
//!
//! This module contains no socket code. `snet_sf_verify` uses it for read-only
//! capture analysis; `snet_ao_write_example` uses it to build a datagram that it
//! may send only after its explicit write guard is enabled.
//!
//! The framing below matches UWin's own SF traffic byte for byte (local notes).
#![allow(dead_code)]

use anyhow::{bail, Result};
use snet_protocol::crc32;

/// SF outer: workstation-side SFMaster port, used as the source port.
pub const SF_MASTER_PORT: u16 = 46601;
/// SF outer: controller-side SFSlave port, the destination port.
pub const SF_SLAVE_PORT: u16 = 46602;

/// Field controller project ID from the 2026-10-20 capture. A regular SF frame
/// must match the target controller, so `--project-id` is required to send.
pub const DEFAULT_PROJECT_ID: u64 = 0x1122_3344_5566_7788;

/// StatPDO header `uchCmd` / `uchDType` for a Tag batch.
pub const STATPDO_CMD: u8 = 4;
pub const STATPDO_DTYPE_TAG: u8 = 1;
pub const STATPDO_DTYPE_SPBLK: u8 = 2;
pub const STATPDO_DTYPE_BLOCK: u8 = 3;

/// SF connection state machine (inner `uchCmd`).
///
/// Master side: cmd=1, 2, 3 set up the session, cmd=4 carries data, cmd=5 is the
/// heartbeat. The slave answers each state with the matching ack.
pub const SF_CMD_CONNECT: u8 = 1;
pub const SF_CMD_CONNECT_ACK: u8 = 2;
pub const SF_CMD_CONNECT_DONE: u8 = 3;
pub const SF_CMD_HEARTBEAT: u8 = 5;

/// Human-readable meaning of the StatPDO status byte (inner body offset 0x0A).
pub fn status_text(code: u8) -> &'static str {
    match code {
        0 => "OK",
        1 => "uchCmd 不匹配",
        3 => "ushConnID 不匹配",
        4 => "unSeq 与对端计数器不匹配",
        5 => "uchDType / 计数字段非法",
        6 => "记录 CRC 校验失败",
        _ => "未知状态码",
    }
}

/// SF outer `uchCmd` / `uchDType`.
pub const SF_CMD: u8 = 0x1E;
pub const SF_DTYPE: u8 = 0x01;

/// Tag record attribute (offset 0x06). The slave only accepts records whose
/// low nibble is 1 (`(record[6] & 0xf) == 1`); everything else is
/// dropped and the ack reports `SFLen = 0`. Confirmed against a live controller
/// on 2026-10-29. 2 / 0x0D are the value-report / check attributes seen in
/// UWin's own write frames.
pub const ATTR_WRITE_VALUE: u16 = 1;
pub const ATTR_VALUE_REPORT: u16 = 2;
pub const ATTR_CHECK_VALUE: u16 = 0x0D;

/// Everything needed to build one AO write datagram.
pub struct WriteRequest {
    pub project_id: u64,
    pub info_id: u32,
    /// Tag record offset 0x04: low two bits are the value type
    /// (0 = float32, 1 = int32); bits 2..3 of the low byte carry operation
    /// flags. The observed write path passes 0x0C for force and 0x04 for unforce.
    pub flags: u16,
    pub attribute: u16,
    /// Raw point value: float32 or int32 in little-endian order.
    pub value_bytes: [u8; 4],
    pub seq: u32,
    pub conn_id: u16,
    /// SpBlk (dtype=2) writes use the plain packed index in +0x00 instead of an InfoID.
    pub spblk: bool,
    /// Optional raw 16-byte record override (experiments).
    pub record: Option<[u8; 16]>,
    /// Optional dtype override.
    pub dtype: Option<u8>,
}

/// Assemble a complete datagram: SF outer header + [StatPDO frame] + CRC32 +
/// 4-byte project-ID high trailer.
pub fn build_ao_write_datagram(request: &WriteRequest) -> Vec<u8> {
    let tag_record = request.record.unwrap_or_else(|| build_tag_record(request));
    let dtype = request.dtype.unwrap_or(if request.spblk {
        STATPDO_DTYPE_SPBLK
    } else {
        STATPDO_DTYPE_TAG
    });
    let inner = build_statpdo_frame(&tag_record, dtype, request.seq, request.conn_id);
    wrap_sf_payload(request.project_id, &inner)
}

/// Build one 20-byte control frame (cmd=1/2/3/5) for the SF connection
/// state machine. The body is 16 bytes plus its own rolling CRC; `unSeq` stays
/// zero for control frames and `ushConnID` sits at body offset 0x08.
pub fn build_sf_control(project_id: u64, cmd: u8, conn_id: u16) -> Vec<u8> {
    let mut body = [0u8; 16];
    body[0x00] = cmd;
    body[0x08..0x0A].copy_from_slice(&conn_id.to_le_bytes());
    wrap_sf_payload(project_id, &build_sf_control_frame(&body))
}

/// Wrap any inner StatPDO/control payload in the 24-byte SF outer frame plus the
/// CRC32 and the 4-byte project-ID high trailer.
pub fn wrap_sf_payload(project_id: u64, payload: &[u8]) -> Vec<u8> {
    let payload_len = payload.len();
    let mut out = vec![0u8; 0x18 + payload_len + 8];

    // 0x00: project ID low 32 bits (regular frame).
    out[0x00..0x04].copy_from_slice(&(project_id as u32).to_le_bytes());
    // 0x04: constructed as zero.
    // 0x08: DataLen = payload length L.
    out[0x08..0x0C].copy_from_slice(&(payload_len as u32).to_le_bytes());
    // 0x0C: SF uchCmd / 0x0D: uchDType.
    out[0x0C] = SF_CMD;
    out[0x0D] = SF_DTYPE;
    // 0x0E, 0x0F, 0x10: zero.
    // 0x11: outer sequence field — the vendor always writes 0; the live
    //       `unSeq`/`ushConnID` live in the inner body (outer 0x1C / 0x20).
    // 0x15: outer connection-ID field — likewise always 0 for SF.
    // 0x17: SF header version (>= 3).
    out[0x17] = 3;
    // 0x18: payload.
    out[0x18..0x18 + payload_len].copy_from_slice(payload);

    // CRC32 covers offset 0 through the end of the payload.
    let crc_at = 0x18 + payload_len;
    let crc = crc32::ieee(&out[..crc_at]);
    out[crc_at..crc_at + 4].copy_from_slice(&crc.to_le_bytes());
    // Project ID high 32 bits trailer.
    out[crc_at + 4..crc_at + 8].copy_from_slice(&((project_id >> 32) as u32).to_le_bytes());
    out
}

/// Build a 20-byte inner control frame from a 16-byte body: header CRC over the
/// body with seed `0xFFFFFFFF`, then the body itself.
fn build_sf_control_frame(body: &[u8; 16]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(20);
    let crc = rolling_crc(u32::MAX, body);
    frame.extend_from_slice(body);
    frame.extend_from_slice(&crc.to_le_bytes());
    frame
}

/// 16-byte SF/PDO Tag record (the write-value path).
fn build_tag_record(request: &WriteRequest) -> [u8; 16] {
    let mut record = [0u8; 16];
    record[0x00..0x04].copy_from_slice(&request.info_id.to_le_bytes());
    record[0x04..0x06].copy_from_slice(&request.flags.to_le_bytes());
    record[0x06..0x08].copy_from_slice(&request.attribute.to_le_bytes());
    // 0x08 onward is an 8-byte data area; the write path only uses the first 4.
    record[0x08..0x0C].copy_from_slice(&request.value_bytes);
    record
}

/// Inner StatPDO batch frame: header (20) + each [record (16) + rolling CRC (4)].
fn build_statpdo_frame(record: &[u8; 16], dtype: u8, seq: u32, conn_id: u16) -> Vec<u8> {
    let record_count: u16 = 1;
    let mut frame = Vec::with_capacity(20 + 20 * record_count as usize);

    let mut header = [0u8; 20];
    header[0x00] = STATPDO_CMD;
    header[0x01] = dtype;
    header[0x02..0x04].copy_from_slice(&(record_count * 16).to_le_bytes()); // SFLen
    header[0x04..0x08].copy_from_slice(&seq.to_le_bytes()); // unSeq
    header[0x08..0x0A].copy_from_slice(&conn_id.to_le_bytes()); // ushConnID
                                                                // 0x0A..0x10 reserved, zero.
                                                                // Header checksum over the first 16 bytes, seed 0xFFFFFFFF.
    let header_crc = rolling_crc(u32::MAX, &header[..0x10]);
    header[0x10..0x14].copy_from_slice(&header_crc.to_le_bytes());
    frame.extend_from_slice(&header);

    // Record + chained rolling checksum: the previous value seeds the next block.
    let mut seed = header_crc;
    seed = rolling_crc(seed, record);
    frame.extend_from_slice(record);
    frame.extend_from_slice(&seed.to_le_bytes());

    frame
}

/// Chained CRC32 (inferred from captures, **not verified against every vendor
/// code path**).
///
/// The seed is used directly as the CRC register; the function returns the final
/// inverted value, which seeds the next block. Calling it with seed `0xFFFFFFFF`
/// is identical to standard CRC-32/ISO-HDLC.
pub fn rolling_crc(seed: u32, data: &[u8]) -> u32 {
    const POLY: u32 = 0xEDB8_8320;
    let mut crc = seed;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (POLY & mask);
        }
    }
    !crc
}

/// Parse a captured hex string (spaces / colons / newlines / `0x` prefix allowed).
pub fn decode_hex(text: &str) -> Result<Vec<u8>> {
    let cleaned: String = text
        .trim_start_matches("0x")
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    if !cleaned.len().is_multiple_of(2) {
        bail!("hex 字符数为奇数");
    }
    let mut bytes = Vec::with_capacity(cleaned.len() / 2);
    for i in (0..cleaned.len()).step_by(2) {
        bytes.push(u8::from_str_radix(&cleaned[i..i + 2], 16)?);
    }
    Ok(bytes)
}

/// Decode one captured SF write datagram: check both CRCs, judge whether the
/// payload is plaintext SF/PDO or likely encrypted, and print each Tag field.
/// The input should be the complete UDP payload (SF datagram, from project-ID
/// low bytes through the `Tech` trailer).
pub fn verify(bytes: &[u8]) {
    let u16le = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32le = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);

    println!("== 报文总长 {} 字节 ==", bytes.len());
    if bytes.len() < 0x20 {
        println!("! 太短，不足一个 SF 外层帧（0x18 头 + 8 尾）。");
        return;
    }

    // ---- Outer SF frame ----
    let proj_low = u32le(bytes, 0x00);
    let data_len = u32le(bytes, 0x08) as usize;
    let uch_cmd = bytes[0x0C];
    let uch_dtype = bytes[0x0D];
    let version = bytes[0x17];
    println!("[外层 SF]");
    println!("  工程ID低位 = 0x{proj_low:08X}");
    println!("  DataLen(L) = {data_len}（声明）");
    println!(
        "  uchCmd=0x{uch_cmd:02X}{}  uchDType=0x{uch_dtype:02X}{}  版本={version}",
        if uch_cmd == SF_CMD {
            "(SF ✓)"
        } else {
            "(≠0x1E!)"
        },
        if uch_dtype == SF_DTYPE {
            "(✓)"
        } else {
            "(≠0x01!)"
        },
    );

    let declared_total = 0x18 + data_len + 8;
    if declared_total != bytes.len() {
        println!(
            "  ! 长度不一致：按 L 应为 {declared_total} 字节，实际 {}。只解析能解析的部分。",
            bytes.len()
        );
    }
    let crc_at = 0x18 + data_len;
    if crc_at + 8 <= bytes.len() {
        let stored = u32le(bytes, crc_at);
        let calc = crc32::ieee(&bytes[..crc_at]);
        let proj_high = u32le(bytes, crc_at + 4);
        println!(
            "  外层CRC32 存={stored:08X} 算={calc:08X} {}",
            if stored == calc {
                "✓ 匹配"
            } else {
                "✗ 不匹配"
            }
        );
        println!(
            "  工程ID高位 = 0x{proj_high:08X}（完整工程ID 0x{:016X}）",
            ((proj_high as u64) << 32) | proj_low as u64
        );
    }

    // ---- Inner StatPDO frame ----
    let end = (0x18 + data_len).min(bytes.len());
    if end < 0x18 + 20 {
        println!("[内层] 载荷不足一个 StatPDO 头，无法继续。");
        return;
    }
    let p = &bytes[0x18..end];
    let in_cmd = p[0];
    let in_dtype = p[1];
    let sf_len = u16le(p, 2) as usize;
    let seq = u32le(p, 4);
    let conn = u16le(p, 8);
    let hdr_crc_stored = u32le(p, 16);
    let hdr_crc_calc = rolling_crc(u32::MAX, &p[..16]);

    let plausible = uch_cmd == SF_CMD
        && in_cmd == STATPDO_CMD
        && (1..=3).contains(&in_dtype)
        && sf_len.is_multiple_of(16)
        && hdr_crc_stored == hdr_crc_calc;
    println!("[内层 StatPDO]");
    println!(
        "  uchCmd={in_cmd}  uchDType={in_dtype}({})  SFLen={sf_len}  unSeq={seq}  ushConnID={conn}  status={}",
        match in_dtype {
            1 => "Tag",
            2 => "SpBlk",
            3 => "Block",
            _ => "-",
        },
        p[10]
    );
    if in_cmd != STATPDO_CMD {
        // 控制帧（cmd=1/2/3/5）：没有记录，只有 connID 与状态码。
        println!(
            "  判定：SF 控制帧 cmd={} （{}），status={}（{}）",
            in_cmd,
            match in_cmd {
                1 => "建链请求/回执",
                2 => "connID 确认",
                3 => "进入数据态",
                5 => "心跳",
                _ => "未知控制命令",
            },
            p[10],
            status_text(p[10])
        );
        println!(
            "  头CRC 存={hdr_crc_stored:08X} 算={hdr_crc_calc:08X} {}",
            if hdr_crc_stored == hdr_crc_calc {
                "✓"
            } else {
                "✗（种子/链式算法可能不同）"
            }
        );
        if uch_cmd != SF_CMD || uch_dtype != SF_DTYPE {
            println!("  ! 外层不是 SF 帧（uchCmd/uchDType 不符）。");
        }
        return;
    }
    println!(
        "  判定：{}",
        if plausible {
            "结构吻合，载荷看起来是**明文** SF/PDO ✓"
        } else {
            "头部不符合明文 StatPDO——载荷可能是 **BlackBox 加密** 或别的帧结构 ⚠"
        }
    );
    println!(
        "  头CRC 存={hdr_crc_stored:08X} 算={hdr_crc_calc:08X} {}",
        if hdr_crc_stored == hdr_crc_calc {
            "✓"
        } else {
            "✗（种子/链式算法可能不同）"
        }
    );

    // ---- Records (Tag batches only) ----
    if in_dtype != 1 {
        println!("  （非 Tag 批，跳过逐字段解码。）");
        return;
    }
    let count = sf_len / 16;
    let mut seed = hdr_crc_calc; // the chain starts at the header result
    for i in 0..count {
        let base = 20 + i * 20;
        if base + 20 > p.len() {
            println!("  ! 记录 {i} 越界，载荷被截断。");
            break;
        }
        let rec = &p[base..base + 16];
        let rec_crc_stored = u32le(p, base + 16);
        seed = rolling_crc(seed, rec);
        let info_id = u32le(rec, 0);
        let flags = u16le(rec, 4);
        let attr = u16le(rec, 6);
        let value_f32 = f32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
        let value_i32 = i32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
        let vtype = flags & 0x3;
        println!(
            "  记录{i}: InfoID=0x{info_id:08X} flags=0x{flags:04X}(值类型={} 低字节=0x{:02X}) 属性={attr}",
            if vtype == 0 {
                "f32"
            } else if vtype == 1 {
                "i32"
            } else {
                "?"
            },
            flags & 0xFF,
        );
        println!(
            "          值: f32={value_f32}  i32={value_i32}   记录CRC 存={rec_crc_stored:08X} 算={seed:08X} {}",
            if rec_crc_stored == seed { "✓" } else { "✗" }
        );
    }
}

/// Parsed inner StatPDO frame: command/type/length/seq/connID/status, as both the
/// slave and the master's ack handling lay them out.
pub struct ParsedStatPdo {
    pub cmd: u8,
    pub dtype: u8,
    /// `SFLen` for cmd=4 (bytes of records, 16 per record); zero otherwise.
    pub field: u16,
    pub seq: u32,
    pub conn_id: u16,
    pub status: u8,
    pub header_crc_ok: bool,
    /// `None` when the frame carries no records; otherwise whether every
    /// chained record CRC matched.
    pub records_ok: Option<bool>,
}

/// Parsed view of a complete SF datagram (request or reply).
pub struct ParsedSf {
    pub project_id_low: u32,
    pub project_id: Option<u64>,
    pub data_len: usize,
    pub cmd: u8,
    pub dtype: u8,
    pub version: u8,
    pub outer_crc_ok: bool,
    pub inner: Option<ParsedStatPdo>,
}

/// Decode one SF datagram without any assumption about direction. Used by the
/// handshake scaffold to check what a controller actually answers.
pub fn parse_sf_datagram(bytes: &[u8]) -> Result<ParsedSf> {
    if bytes.len() < 0x20 {
        bail!("报文只有 {} 字节，不足一个 SF 外层帧", bytes.len());
    }
    let u16le = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32le = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);

    let data_len = u32le(bytes, 0x08) as usize;
    let crc_at = 0x18 + data_len;
    let outer_crc_ok =
        crc_at + 4 <= bytes.len() && u32le(bytes, crc_at) == crc32::ieee(&bytes[..crc_at]);
    let project_id = if crc_at + 8 <= bytes.len() {
        Some(((u32le(bytes, crc_at + 4) as u64) << 32) | u32le(bytes, 0x00) as u64)
    } else {
        None
    };

    let end = crc_at.min(bytes.len());
    let inner = if end >= 0x18 + 20 {
        let p = &bytes[0x18..end];
        let header_crc_ok = u32le(p, 16) == rolling_crc(u32::MAX, &p[..16]);
        let cmd = p[0];
        let field = u16le(p, 2);
        let mut seed = u32le(p, 16);
        let mut records_ok = None;
        if cmd == STATPDO_CMD && field % 16 == 0 && field > 0 {
            let count = field as usize / 16;
            let mut ok = header_crc_ok;
            for i in 0..count {
                let base = 20 + i * 20;
                if base + 20 > p.len() {
                    ok = false;
                    break;
                }
                seed = rolling_crc(seed, &p[base..base + 16]);
                ok &= u32le(p, base + 16) == seed;
            }
            records_ok = Some(ok);
        }
        Some(ParsedStatPdo {
            cmd,
            dtype: p[1],
            field,
            seq: u32le(p, 4),
            conn_id: u16le(p, 8),
            status: p[10],
            header_crc_ok,
            records_ok,
        })
    } else {
        None
    };

    Ok(ParsedSf {
        project_id_low: u32le(bytes, 0x00),
        project_id,
        data_len,
        cmd: bytes[0x0C],
        dtype: bytes[0x0D],
        version: bytes[0x17],
        outer_crc_ok,
        inner,
    })
}
