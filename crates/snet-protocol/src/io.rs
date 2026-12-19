//! Physical I/O scans, independent of engineering catalogues and RDB indices.
//!
//! Layout verified against field captures and the vendor's own conversion
//! results (`tests/fixtures/snet-io`); details in local notes.
use super::{BlackBoxDecoder, Error, Result, SnetFrame, SnetHeader};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IoKind {
    Ai,
    Ao,
    Di,
    Do,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IoDiagnostic {
    Normal,
    ChannelAbnormal,
    Overflow,
    Underflow,
    Jump,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IoSample {
    pub channel: u8,
    pub kind: IoKind,
    /// Zero for digital channels; their direction comes from the board type.
    pub signal_type: u8,
    pub signal_name: Option<String>,
    pub raw_value: Option<u32>,
    /// Analog status word; for digital channels a four-bit summary of the
    /// value / abnormal-1 / abnormal-2 / jump bitmaps, in that order.
    pub status_raw: u16,
    /// Channel-local diagnostic only. No engineering configuration comparison
    /// or station liveness assessment is implied by `normal`.
    pub diagnostic: IoDiagnostic,
    /// Conversion retained for diagnosis even when the sample is abnormal.
    pub decoded_value: Option<f64>,
    /// Usable only when the channel diagnostic is normal and format known.
    pub value: Option<f64>,
    pub unit: Option<String>,
    pub raw_record: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IoModule {
    pub module_index: u8,
    /// Bus address carried by the module. Not a cabinet slot or terminal ID.
    pub node_address: u8,
    pub board_type: u8,
    pub board_name: Option<String>,
    /// Vendor module-online rule for a live station: board type
    /// 0x73/0x74 is never online; otherwise +0x2C bit 0x40 or a non-zero
    /// board type. Absent from rows stored before this field existed.
    #[serde(default)]
    pub online: bool,
    /// Complete module retained, including unknown layouts and empty slots.
    pub raw: Vec<u8>,
    pub samples: Vec<IoSample>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IoScanBlock {
    pub station: u8,
    pub subtype: u8,
    pub modules: Vec<IoModule>,
}

pub fn parse_io_frame(
    frame: &SnetFrame<'_>,
    decoder: Option<&dyn BlackBoxDecoder>,
) -> Result<Option<IoScanBlock>> {
    if !is_scan(&frame.header) {
        return Ok(None);
    }
    if frame.header.is_blackbox_wrapped() {
        let body = decoder
            .ok_or(Error::BlackBoxRequired)?
            .decode(frame.payload)?;
        parse_io_payload(&frame.header, &body)
    } else {
        parse_io_payload(&frame.header, frame.payload)
    }
}

/// Type-1 subtype ranges that carry module records, and the first module slot of
/// each range. Every frame carries two 512-byte module records, so one range of
/// 16 subtypes covers 32 slots.
///
/// Live captures from both the `0x0131F50C` and the `0x017E17AA` controller
/// firmware broadcast sub types 3..=18 (slots 0..=31) and 60..=75 (slots
/// 32..=63). Slots beyond the installed rack stay all-zero, which is why the
/// second range is usually empty on a single-rack cabinet.
pub const IO_SCAN_SUBTYPE_RANGES: &[(u8, u8, u8)] = &[(3, 18, 0), (60, 75, 32)];

fn scan_slot_layout(subtype: u8) -> Option<(u8, u8)> {
    IO_SCAN_SUBTYPE_RANGES
        .iter()
        .find(|(low, high, _)| (*low..=*high).contains(&subtype))
        .map(|(low, _, base)| (*low, *base))
}

fn is_scan(header: &SnetHeader) -> bool {
    header.message_type() == 1
        && header.subtype2 == 0
        && scan_slot_layout(header.subtype1).is_some()
}

/// Whether a header addresses physical I/O scan records, independent of whether
/// the body can be unwrapped. Used by capture analysis to tell "no scans seen"
/// apart from "scans seen but undecodable".
pub fn is_scan_candidate(header: &SnetHeader) -> bool {
    is_scan(header)
}

pub fn parse_io_payload(header: &SnetHeader, body: &[u8]) -> Result<Option<IoScanBlock>> {
    let Some((subtype_low, slot_base)) = scan_slot_layout(header.subtype1) else {
        return Ok(None);
    };
    if !is_scan(header) {
        return Ok(None);
    }
    if body.len() != 1024 {
        return Err(Error::InvalidArgument(format!(
            "I/O subtype {} requires 1024 bytes, got {}",
            header.subtype1,
            body.len()
        )));
    }
    let modules = body
        .as_chunks::<512>()
        .0
        .iter()
        .enumerate()
        .map(|(half, raw)| {
            let board_type = raw[1];
            let mut module = IoModule {
                module_index: slot_base + 2 * (header.subtype1 - subtype_low) + half as u8,
                node_address: raw[0],
                board_type,
                board_name: board_name(board_type).map(str::to_owned),
                online: module_online(raw),
                raw: raw.to_vec(),
                samples: Vec::new(),
            };
            match board_type {
                // Only standard UW500 analog layouts verified in the vendor
                // board-kind table. Special 0x75 and other families stay opaque.
                1..=6 => {
                    for channel in 0..16 {
                        let at = 64 + usize::from(channel) * 28;
                        module
                            .samples
                            .push(analog_sample(channel, &raw[at..at + 28]));
                    }
                }
                0x41 | 0x46 => {
                    for channel in 0..if board_type == 0x46 { 16 } else { 32 } {
                        module
                            .samples
                            .push(digital_sample(channel, board_type, raw));
                    }
                }
                _ => {}
            }
            module
        })
        .collect();
    Ok(Some(IoScanBlock {
        station: header.station,
        subtype: header.subtype1,
        modules,
    }))
}

fn module_online(raw: &[u8]) -> bool {
    let board_type = raw[1];
    !matches!(board_type, 0x73 | 0x74) && (raw[0x2C] & 0x40 != 0 || board_type != 0)
}

pub const IO_COMM_SUBTYPE: u8 = 23;
pub const IO_COMM_ROWS: usize = 64;

/// Type-1 subtype 23: four u32 counters per module index (64 rows).
///
/// The vendor runtime copies the 1024 bytes into shared memory as-is; no
/// vendor reader interprets the columns. Field captures show
/// row N tracks module N (module header +0x20/+0x22 are the low 16 bits of
/// columns 0/1), present modules keep column 2 == 0 and 3 == 1, and empty
/// slots advance columns 0/1 only. The parser therefore treats columns 0/1 as polls
/// and 2/3 as replies on two paths: an inference (local notes).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IoCommBlock {
    pub station: u8,
    pub counters: Vec<[u32; 4]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IoCommState {
    /// No earlier observation to compare with yet.
    Pending,
    /// Every poll on both paths was answered.
    Normal,
    /// Some polls were answered, some were not.
    Partial,
    /// Polls advanced but nothing was answered.
    NoResponse,
    /// No counter moved inside the window.
    Stalled,
    /// A counter went backwards, e.g. after a controller restart.
    Reset,
}

/// Compare two observations of one module's counters. Returns the deltas
/// unless a counter decreased.
pub fn assess_io_comm(before: [u32; 4], after: [u32; 4]) -> (Option<[u32; 4]>, IoCommState) {
    if before.iter().zip(&after).any(|(b, a)| a < b) {
        return (None, IoCommState::Reset);
    }
    let delta = [0, 1, 2, 3].map(|i| after[i] - before[i]);
    let state = if delta.iter().all(|d| *d == 0) {
        IoCommState::Stalled
    } else if delta[2] == 0 && delta[3] == 0 {
        IoCommState::NoResponse
    } else if delta[2] == delta[0] && delta[3] == delta[1] {
        IoCommState::Normal
    } else {
        IoCommState::Partial
    };
    (Some(delta), state)
}

pub fn parse_io_comm_frame(
    frame: &SnetFrame<'_>,
    decoder: Option<&dyn BlackBoxDecoder>,
) -> Result<Option<IoCommBlock>> {
    let header = &frame.header;
    if header.message_type() != 1 || header.subtype1 != IO_COMM_SUBTYPE {
        return Ok(None);
    }
    let decoded;
    let body = if header.is_blackbox_wrapped() {
        decoded = decoder
            .ok_or(Error::BlackBoxRequired)?
            .decode(frame.payload)?;
        &decoded[..]
    } else {
        frame.payload
    };
    if body.len() != IO_COMM_ROWS * 16 {
        return Err(Error::InvalidArgument(format!(
            "I/O communication counters require {} bytes, got {}",
            IO_COMM_ROWS * 16,
            body.len()
        )));
    }
    Ok(Some(IoCommBlock {
        station: header.station,
        counters: body
            .as_chunks::<16>()
            .0
            .iter()
            .map(|row| [0, 4, 8, 12].map(|at| word(row, at)))
            .collect(),
    }))
}

fn board_name(board: u8) -> Option<&'static str> {
    match board {
        1 => Some("UW5211"),
        2 => Some("UW5212"),
        3 => Some("UW5221"),
        4 => Some("UW5231"),
        5 => Some("UW5213"),
        6 => Some("UW5214"),
        0x41 => Some("UW5311"),
        0x46 => Some("UW5322"),
        _ => None,
    }
}

fn analog_sample(channel: u8, record: &[u8]) -> IoSample {
    let signal_type = record[1];
    let kind = match signal_type & 0xe0 {
        0x20 => IoKind::Ai,
        0x40 => IoKind::Ao,
        _ => IoKind::Unknown,
    };
    let raw = u16::from_le_bytes([record[4], record[5]]);
    let status_raw = u16::from_le_bytes([record[2], record[3]]);
    let diagnostic = if kind == IoKind::Unknown {
        IoDiagnostic::Unknown
    } else {
        match record[2] & 0x70 {
            0x10 | 0x40 => IoDiagnostic::ChannelAbnormal,
            0x20 => IoDiagnostic::Overflow,
            0x30 => IoDiagnostic::Underflow,
            0x50 => IoDiagnostic::Jump,
            _ => IoDiagnostic::Normal,
        }
    };
    let format = analog_format(kind, signal_type, raw);
    IoSample {
        channel,
        kind,
        signal_type,
        signal_name: format.as_ref().map(|f| f.0.to_owned()),
        raw_value: Some(u32::from(raw)),
        status_raw,
        diagnostic,
        decoded_value: format.as_ref().map(|f| f.2),
        value: format
            .as_ref()
            .and_then(|f| (diagnostic == IoDiagnostic::Normal).then_some(f.2)),
        unit: format.as_ref().map(|f| f.1.to_owned()),
        raw_record: record.to_vec(),
    }
}

fn word(raw: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(raw[at..at + 4].try_into().expect("module word"))
}

fn digital_sample(channel: u8, board: u8, raw: &[u8]) -> IoSample {
    let bit = 1u32 << channel;
    let bits = [4, 0x10, 0x28, 0x60].map(|at| word(raw, at) & bit != 0);
    let status_raw = bits
        .iter()
        .enumerate()
        .fold(0, |sum, (i, set)| sum | (u16::from(*set) << i));
    let diagnostic = if bits[1] || bits[2] {
        IoDiagnostic::ChannelAbnormal
    } else if bits[3] {
        IoDiagnostic::Jump
    } else {
        IoDiagnostic::Normal
    };
    let value = f64::from(u8::from(bits[0]));
    IoSample {
        channel,
        kind: if board == 0x41 {
            IoKind::Di
        } else {
            IoKind::Do
        },
        signal_type: 0,
        signal_name: None,
        raw_value: Some(u32::from(bits[0])),
        status_raw,
        diagnostic,
        decoded_value: Some(value),
        value: (diagnostic == IoDiagnostic::Normal).then_some(value),
        unit: None,
        raw_record: [4, 0x10, 0x28, 0x60]
            .into_iter()
            .flat_map(|at| raw[at..at + 4].iter().copied())
            .collect(),
    }
}

/// Values are electrical units, never a guessed process engineering range.
/// Round the scale to f32 before promotion. Compare boundary results in `io_capture`.
pub fn analog_format(
    kind: IoKind,
    signal_type: u8,
    raw: u16,
) -> Option<(&'static str, &'static str, f64)> {
    let r = f64::from(raw);
    let n = r * f64::from(f32::from_bits(0x37800080));
    let t = signal_type & 31;
    let (name, unit, value) = match kind {
        IoKind::Ai => match t {
            0..=7 | 16 | 21 => (
                [
                    "B型热电偶",
                    "E型热电偶",
                    "J型热电偶",
                    "K型热电偶",
                    "S型热电偶",
                    "T型热电偶",
                    "Pt100X热电阻",
                    "Cu50热电阻",
                ]
                .get(usize::from(t))
                .copied()
                .unwrap_or(if t == 16 {
                    "R型热电偶"
                } else {
                    "Pt100A热电阻"
                }),
                "℃",
                r / 32.0 - 148.0,
            ),
            8 => ("0～10mA电流", "mA", n * 10.0),
            9 | 26 => ("4～20mA电流", "mA", n * 16.0 + 4.0),
            10 => ("0～5V电压", "V", n * 5.0),
            11 => ("1～5V电压", "V", n * 4.0 + 1.0),
            12 => ("0～20mV电压", "mV", n * 20.0),
            13 => ("0～100mV电压", "mV", n * 100.0),
            14 => ("Pt100热电阻", "℃", r / 32.0 - 250.0),
            15 => ("N型热电偶", "℃", r / 32.0 - 250.0),
            17 => ("±20mV电压", "mV", n * 40.0 - 20.0),
            18 => ("±100mV电压", "mV", n * 200.0 - 100.0),
            19 => ("±5V电压", "V", n * 10.0 - 5.0),
            20 => ("±10V电压", "V", n * 20.0 - 10.0),
            22 => ("电阻0～400Ω", "Ω", n * 400.0),
            23 => ("0～20mA电流", "mA", n * 20.0),
            24 => ("0～10V电压", "V", n * 10.0),
            _ => return None,
        },
        IoKind::Ao => match t {
            0 => ("0～10mA电流", "mA", n * 10.0),
            1 => ("0～20mA电流", "mA", n * 20.0),
            2 | 28 => ("4～20mA电流", "mA", n * 16.0 + 4.0),
            3 => ("±40mA电流", "mA", n * 80.0 - 40.0),
            4 => ("±10mA电流", "mA", n * 20.0 - 10.0),
            5 => ("20～160mA电流", "mA", n * 140.0 + 20.0),
            6..=13 | 20 | 24 => ("温度模拟输出", "℃", r / 32.0 - 148.0),
            14 => ("0～5V电压", "V", n * 5.0),
            15 => ("1～5V电压", "V", n * 4.0 + 1.0),
            16 => ("0～20mV电压", "mV", n * 20.0),
            17 => ("0～100mV电压", "mV", n * 100.0),
            18 | 19 => ("温度模拟输出", "℃", r / 32.0 - 250.0),
            21 => ("±20mV电压", "mV", n * 40.0 - 20.0),
            22 => ("±100mV电压", "mV", n * 200.0 - 100.0),
            23 => ("±5V电压", "V", n * 10.0 - 5.0),
            25 => ("电阻0～400Ω", "Ω", n * 400.0),
            26 => ("0～10V电压", "V", n * 10.0),
            _ => return None,
        },
        _ => return None,
    };
    Some((name, unit, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::build_test_datagram;

    fn scan(body: &[u8], subtype: u8, secondary: u8) -> Vec<u8> {
        build_test_datagram(1, subtype, secondary, 7, body)
    }

    #[test]
    fn scan_envelopes_reject_truncation_and_ignore_other_layouts() {
        for size in [0, 511, 1023, 1025] {
            let bytes = scan(&vec![0; size], 3, 0);
            assert!(parse_io_frame(&SnetFrame::parse(&bytes).unwrap(), None).is_err());
        }
        for (sub, secondary) in [(2, 0), (19, 0), (23, 0), (59, 0), (76, 0), (3, 1)] {
            let bytes = scan(&[0; 1024], sub, secondary);
            assert!(parse_io_frame(&SnetFrame::parse(&bytes).unwrap(), None)
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn module_and_channel_addressing_has_no_engineering_dependency() {
        let mut body = [0; 1024];
        body[0] = 43;
        body[1] = 6;
        body[513] = 0xff;
        for ch in 0..16 {
            let at = 64 + ch * 28;
            body[at + 1] = 0x2e;
            body[at + 4..at + 6].copy_from_slice(&9000u16.to_le_bytes());
        }
        let bytes = scan(&body, 18, 0);
        let block = parse_io_frame(&SnetFrame::parse(&bytes).unwrap(), None)
            .unwrap()
            .unwrap();
        assert_eq!(block.station, 7);
        assert_eq!(block.modules[0].module_index, 30);
        assert_eq!(block.modules[0].node_address, 43);
        assert_eq!(block.modules[0].samples.len(), 16);
        assert_eq!(block.modules[0].samples[15].value, Some(31.25));
        assert_eq!(block.modules[1].module_index, 31);
        assert_eq!(block.modules[1].raw.len(), 512);
        assert!(block.modules[1].samples.is_empty());
    }

    #[test]
    fn second_slot_range_continues_the_module_index() {
        let mut body = [0; 1024];
        body[0] = 71;
        body[1] = 4;
        body[512] = 72;
        body[513] = 0x41;
        for (subtype, expected) in [(60, (32, 33)), (75, (62, 63))] {
            let bytes = scan(&body, subtype, 0);
            let block = parse_io_frame(&SnetFrame::parse(&bytes).unwrap(), None)
                .unwrap()
                .unwrap();
            assert_eq!(block.subtype, subtype);
            assert_eq!(block.modules[0].module_index, expected.0);
            assert_eq!(block.modules[1].module_index, expected.1);
            assert_eq!(block.modules[0].node_address, 71);
            assert_eq!(block.modules[1].node_address, 72);
        }
    }

    #[test]
    fn diagnostic_prevents_fault_and_unknown_formats_becoming_measurements() {
        let mut rec = [0; 28];
        rec[1] = 0x2e;
        rec[4..6].copy_from_slice(&1600u16.to_le_bytes());
        for (status, expected) in [
            (0x10, IoDiagnostic::ChannelAbnormal),
            (0x40, IoDiagnostic::ChannelAbnormal),
            (0x20, IoDiagnostic::Overflow),
            (0x30, IoDiagnostic::Underflow),
            (0x50, IoDiagnostic::Jump),
        ] {
            rec[2] = status;
            let sample = analog_sample(0, &rec);
            assert_eq!(sample.diagnostic, expected);
            assert_eq!(sample.decoded_value, Some(-200.0));
            assert_eq!(sample.value, None);
        }
        rec[2] = 0;
        rec[1] = 0x39; // Named Pt1000, but this vendor converter has no implementation.
        let unknown = analog_sample(0, &rec);
        assert_eq!(unknown.kind, IoKind::Ai);
        assert_eq!(unknown.value, None);
        assert_eq!(unknown.unit, None);
        rec[1] = 0xa0;
        assert_eq!(analog_sample(0, &rec).diagnostic, IoDiagnostic::Unknown);
    }

    #[test]
    fn digital_maps_bits_31_and_15_and_prioritizes_abnormal_over_jump() {
        let mut body = [0; 512];
        body[1] = 0x41;
        body[4..8].copy_from_slice(&0x80000001u32.to_le_bytes());
        assert_eq!(digital_sample(31, 0x41, &body).value, Some(1.0));
        assert_eq!(digital_sample(30, 0x41, &body).value, Some(0.0));
        body[0x60..0x64].copy_from_slice(&0x80000000u32.to_le_bytes());
        assert_eq!(
            digital_sample(31, 0x41, &body).diagnostic,
            IoDiagnostic::Jump
        );
        body[0x28..0x2c].copy_from_slice(&0x80000000u32.to_le_bytes());
        let fault = digital_sample(31, 0x41, &body);
        assert_eq!(fault.diagnostic, IoDiagnostic::ChannelAbnormal);
        assert_eq!(fault.value, None);
        let mut payload = [0; 1024];
        payload[1] = 0x46;
        payload[5] = 0x80;
        let bytes = scan(&payload, 3, 0);
        let block = parse_io_frame(&SnetFrame::parse(&bytes).unwrap(), None)
            .unwrap()
            .unwrap();
        assert_eq!(block.modules[0].samples.len(), 16);
        assert_eq!(block.modules[0].samples[15].kind, IoKind::Do);
        assert_eq!(block.modules[0].samples[15].value, Some(1.0));
    }

    #[test]
    fn module_online_follows_vendor_flag_and_board_type_rule() {
        let mut raw = [0u8; 512];
        assert!(!module_online(&raw));
        raw[0x2C] = 0x80; // empty-slot marker seen in the field
        assert!(!module_online(&raw));
        raw[0x2C] = 0x40;
        assert!(module_online(&raw));
        raw[0x2C] = 0;
        raw[1] = 0x41;
        assert!(module_online(&raw));
        for special in [0x73, 0x74] {
            raw[1] = special;
            raw[0x2C] = 0xF0;
            assert!(!module_online(&raw));
        }
        let mut body = [0u8; 1024];
        body[1] = 4;
        body[0x2C] = 0xF0;
        body[512 + 0x2C] = 0x80;
        let block = parse_io_payload(&build_header(3), &body).unwrap().unwrap();
        assert!(block.modules[0].online);
        assert!(!block.modules[1].online);
    }

    fn build_header(subtype: u8) -> SnetHeader {
        SnetFrame::parse(&scan(&[0; 1024], subtype, 0))
            .unwrap()
            .header
    }

    #[test]
    fn comm_counters_map_rows_to_module_indices() {
        let mut body = vec![0u8; 1024];
        for row in 0..64u32 {
            for col in 0..4u32 {
                let at = (row * 16 + col * 4) as usize;
                body[at..at + 4].copy_from_slice(&(row * 10 + col).to_le_bytes());
            }
        }
        let bytes = scan(&body, IO_COMM_SUBTYPE, 0);
        let block = parse_io_comm_frame(&SnetFrame::parse(&bytes).unwrap(), None)
            .unwrap()
            .unwrap();
        assert_eq!(block.station, 7);
        assert_eq!(block.counters.len(), 64);
        assert_eq!(block.counters[0], [0, 1, 2, 3]);
        assert_eq!(block.counters[63], [630, 631, 632, 633]);
        for size in [0, 1023, 1025] {
            let bytes = scan(&vec![0; size], IO_COMM_SUBTYPE, 0);
            assert!(parse_io_comm_frame(&SnetFrame::parse(&bytes).unwrap(), None).is_err());
        }
        let scan_frame = scan(&[0; 1024], 3, 0);
        assert!(
            parse_io_comm_frame(&SnetFrame::parse(&scan_frame).unwrap(), None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn comm_assessment_distinguishes_answered_unanswered_and_reset() {
        let base = [100, 100, 100, 100];
        assert_eq!(
            assess_io_comm(base, [150, 140, 150, 140]),
            (Some([50, 40, 50, 40]), IoCommState::Normal)
        );
        assert_eq!(
            assess_io_comm([10, 10, 0, 0], [12, 12, 0, 0]),
            (Some([2, 2, 0, 0]), IoCommState::NoResponse)
        );
        assert_eq!(
            assess_io_comm(base, [150, 150, 120, 150]).1,
            IoCommState::Partial
        );
        assert_eq!(
            assess_io_comm(base, base),
            (Some([0; 4]), IoCommState::Stalled)
        );
        assert_eq!(
            assess_io_comm(base, [5, 150, 150, 150]),
            (None, IoCommState::Reset)
        );
    }
}
