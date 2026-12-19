//! SF 写值报文（**会改控制器数据**）：帧构造与回执解析，纯函数、不含 socket。
//!
//! 收发会话 `SfWriter` 在 `snet-web-write`（`session.rs`），只存在于显式开启写能力的进程里。
//!
//! 本模块用点表中的 packed_index 标识记录点，按会话关联回执。
//! 不要从物理通道编号推算点索引。回执端口需独占。
//! 回执和点值读回的区别见 `docs/snet-write-service.md`。

use crate::crc32;

/// SF 主站（工作站）端口，从站把回执发回这里。
pub const SF_MASTER_PORT: u16 = 46601;
/// SF 从站（控制器）端口。
pub const SF_SLAVE_PORT: u16 = 46602;

/// 外层 SF `uchCmd` / `uchDType`。
const SF_CMD: u8 = 0x1E;
const SF_DTYPE: u8 = 0x01;

/// 内层 StatPDO 命令：数据。
pub const STATPDO_CMD: u8 = 4;
/// `dtype=1`：Tag（写值用这个）。
pub const DTYPE_TAG: u8 = 1;
/// `dtype=2`：SpBlk（UWin 的每 10 秒强制刷新用这个）。
pub const DTYPE_SPBLK: u8 = 2;

/// 建链：cmd=1 申请 / cmd=2 确认 connID / cmd=3 进入数据态。
pub const CMD_CONNECT: u8 = 1;
pub const CMD_CONNECT_ACK: u8 = 2;
pub const CMD_CONNECT_DONE: u8 = 3;

/// 记录属性：写当前值（UWin 实际使用的值）。
pub const ATTR_CURRENT_VALUE: u16 = 2;

/// 主站向从站提议的会话号（UWin 第一路用 1，第二路用 2）。
pub const DEFAULT_CONN_ID: u16 = 1;

/// 控制器接受的索引上限。
pub const MAX_WRITE_INDEX: u16 = 0x5FFF;

fn rolling_crc(seed: u32, data: &[u8]) -> u32 {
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

/// 24 字节外层 SF 头 + 载荷 + CRC32 + 工程 ID 高 32 位。
fn wrap(project_id: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 0x18 + payload.len() + 8];
    out[0x00..0x04].copy_from_slice(&(project_id as u32).to_le_bytes());
    out[0x08..0x0C].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    out[0x0C] = SF_CMD;
    out[0x0D] = SF_DTYPE;
    out[0x17] = 3;
    out[0x18..0x18 + payload.len()].copy_from_slice(payload);
    let crc_at = 0x18 + payload.len();
    let crc = crc32::ieee(&out[..crc_at]);
    out[crc_at..crc_at + 4].copy_from_slice(&crc.to_le_bytes());
    out[crc_at + 4..crc_at + 8].copy_from_slice(&((project_id >> 32) as u32).to_le_bytes());
    out
}

/// 内层 StatPDO：16 字节头 + 头 CRC(4) + 每条记录 16 字节 + 链式 CRC(4)。
fn statpdo(records: &[[u8; 16]], dtype: u8, seq: u32, conn_id: u16) -> Vec<u8> {
    let mut header = [0u8; 16];
    header[0x00] = STATPDO_CMD;
    header[0x01] = dtype;
    header[0x02..0x04].copy_from_slice(&((records.len() * 16) as u16).to_le_bytes());
    header[0x04..0x08].copy_from_slice(&seq.to_le_bytes());
    header[0x08..0x0A].copy_from_slice(&conn_id.to_le_bytes());

    let header_crc = rolling_crc(u32::MAX, &header);
    let mut frame = Vec::with_capacity(20 + 20 * records.len());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&header_crc.to_le_bytes());

    let mut seed = header_crc;
    for record in records {
        seed = rolling_crc(seed, record);
        frame.extend_from_slice(record);
        frame.extend_from_slice(&seed.to_le_bytes());
    }
    frame
}

/// 一帧控制报文（cmd=1/2/3）。
pub fn build_control(project_id: u64, cmd: u8, conn_id: u16) -> Vec<u8> {
    let mut body = [0u8; 16];
    body[0x00] = cmd;
    body[0x08..0x0A].copy_from_slice(&conn_id.to_le_bytes());
    let crc = rolling_crc(u32::MAX, &body);
    let mut payload = Vec::with_capacity(20);
    payload.extend_from_slice(&body);
    payload.extend_from_slice(&crc.to_le_bytes());
    wrap(project_id, &payload)
}

/// 写值记录：`index u32 | flags u16 | attr u16 | value f32 | 保留 u32`。
pub fn tag_record(index: u32, flags: u16, attr: u16, value: f32) -> [u8; 16] {
    let mut record = [0u8; 16];
    record[0x00..0x04].copy_from_slice(&index.to_le_bytes());
    record[0x04..0x06].copy_from_slice(&flags.to_le_bytes());
    record[0x06..0x08].copy_from_slice(&attr.to_le_bytes());
    record[0x08..0x0C].copy_from_slice(&value.to_le_bytes());
    record
}

/// 写值数据帧（`dtype=1`）。
pub fn build_value_write(
    project_id: u64,
    index: u16,
    value: f32,
    attr: u16,
    seq: u32,
    conn_id: u16,
) -> Vec<u8> {
    let record = tag_record(u32::from(index), 0, attr, value);
    wrap(project_id, &statpdo(&[record], DTYPE_TAG, seq, conn_id))
}

/// UWin 的强制保持帧（`dtype=2`，每 10 秒一次）。
///
/// `controller_ordinal` 是控制器在站内的序号（第一台 0，第二台 1），出现在
/// 记录的第 2 个字节。
pub fn build_force_refresh(
    project_id: u64,
    controller_ordinal: u8,
    seq: u32,
    conn_id: u16,
) -> Vec<u8> {
    let mut record = [0u8; 16];
    record[0x01] = controller_ordinal;
    record[0x03] = 0xF5;
    record[0x04..0x06].copy_from_slice(&0x8000u16.to_le_bytes());
    record[0x06..0x08].copy_from_slice(&ATTR_CURRENT_VALUE.to_le_bytes());
    record[0x08..0x0C].copy_from_slice(&1u32.to_le_bytes());
    record[0x0C..0x10].copy_from_slice(&1u32.to_le_bytes());
    wrap(project_id, &statpdo(&[record], DTYPE_SPBLK, seq, conn_id))
}

/// 从站回执里我们关心的字段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SfReply {
    pub cmd: u8,
    pub dtype: u8,
    pub record_len: u16,
    pub seq: u32,
    pub conn_id: u16,
    pub status: u8,
}

impl SfReply {
    pub fn is_ok(&self) -> bool {
        self.status == 0
    }

    pub fn status_text(&self) -> &'static str {
        match self.status {
            0 => "OK",
            1 => "uchCmd 不匹配",
            3 => "ushConnID 不匹配",
            4 => "unSeq 与对端计数器不匹配",
            5 => "uchDType / 计数字段非法",
            6 => "记录 CRC 校验失败",
            _ => "未定义状态码",
        }
    }
}

/// 解析一帧 SF 回执；外层 CRC 或工程 ID 不匹配时返回 `None`。
pub fn parse_reply(bytes: &[u8], project_id: u64) -> Option<SfReply> {
    if bytes.len() < 0x18 + 20 + 8 {
        return None;
    }
    let data_len =
        u32::from_le_bytes([bytes[0x08], bytes[0x09], bytes[0x0A], bytes[0x0B]]) as usize;
    let crc_at = 0x18usize.checked_add(data_len)?;
    if crc_at + 8 > bytes.len() || data_len < 20 {
        return None;
    }
    let stored = u32::from_le_bytes([
        bytes[crc_at],
        bytes[crc_at + 1],
        bytes[crc_at + 2],
        bytes[crc_at + 3],
    ]);
    if stored != crc32::ieee(&bytes[..crc_at]) {
        return None;
    }
    let low = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let high = u32::from_le_bytes([
        bytes[crc_at + 4],
        bytes[crc_at + 5],
        bytes[crc_at + 6],
        bytes[crc_at + 7],
    ]);
    if (u64::from(high) << 32 | u64::from(low)) != project_id {
        return None;
    }
    let inner = &bytes[0x18..];
    Some(SfReply {
        cmd: inner[0x00],
        dtype: inner[0x01],
        record_len: u16::from_le_bytes([inner[0x02], inner[0x03]]),
        seq: u32::from_le_bytes([inner[0x04], inner[0x05], inner[0x06], inner[0x07]]),
        conn_id: u16::from_le_bytes([inner[0x08], inner[0x09]]),
        status: inner[0x0A],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT_ID: u64 = 0x0123_4567_89AB_CDEF;

    /// Deterministic golden for a value-write frame (seq=3, connID=1, idx=15, value=33.0),
    /// byte for byte. The layout was confirmed against a real UWin write capture; the golden
    /// here uses the synthetic `PROJECT_ID` so no field value is committed. Any change to the
    /// frame builder breaks this.
    #[test]
    fn value_frame_matches_golden_layout() {
        let frame = build_value_write(PROJECT_ID, 15, 33.0, ATTR_CURRENT_VALUE, 3, 1);
        let expected =
            "efcdab8900000000280000001e010000000000000000000304011000030000000100000000000000\
3832f75c0f000000000002000000044200000000c6b389b5623c0c7767452301";
        assert_eq!(hex(&frame), expected.replace(['\n', ' '], ""));
    }

    /// Check the refresh record and the change in its prefix for a second index.
    #[test]
    fn force_frame_has_expected_record_prefixes() {
        let first = build_force_refresh(PROJECT_ID, 0, 12, 1);
        assert_eq!(hex(&first[0x2C..0x3C]), "000000f5008002000100000001000000");
        let second = build_force_refresh(PROJECT_ID, 1, 1, 2);
        assert_eq!(&hex(&second[0x2C..0x3C])[..8], "000100f5");
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
