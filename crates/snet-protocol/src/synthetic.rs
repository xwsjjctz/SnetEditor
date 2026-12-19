//! Synthetic SNet datagrams: an invented demo cabinet for tests, examples and docs.
//!
//! Every value here is made up — node addresses, signal types, raw values, project ID,
//! counters. Nothing comes from a field capture, so these frames can be published and
//! used by any test that must run on a clean checkout. Regressions against real
//! captures live in local-only fixtures and skip when those files are absent.
//!
//! The builders follow the same layouts the parsers in [`crate::io`] and
//! [`crate::controller`] read, so a frame built here round-trips through
//! [`crate::parse_data_frame`].

use crate::controller::CONTROLLER_STATUS_SUBTYPE;
use crate::frame::{build_rdb_datagram, BLACKBOX_FLAG, FOOTER_LEN, HEADER_LEN};
use crate::io::{IO_COMM_ROWS, IO_COMM_SUBTYPE};
use crate::{encode_large_with_metadata, Result, WireAlgorithm};

/// Type-1 (I/O and controller) message type.
const IO_TYPE: u8 = 1;
/// Bytes per module record; one scan frame carries two.
const MODULE_LEN: usize = 512;
/// First analog channel record and the stride between channel records.
const ANALOG_FIRST: usize = 64;
const ANALOG_STRIDE: usize = 28;
/// Module-online bit at record +0x2C.
const ONLINE_BIT: u8 = 0x40;

/// One analog channel of a synthetic module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnalogChannel {
    /// Record +0x01: kind bits (`0x20` AI, `0x40` AO) plus the signal type in the low 5 bits.
    pub signal_type: u8,
    /// Record +0x04: the raw 16-bit value.
    pub raw: u16,
    /// Record +0x02: diagnostic bits (`0x00` normal, `0x10` abnormal, `0x20` overflow,
    /// `0x30` underflow, `0x50` jump).
    pub status: u8,
}

/// One synthetic module slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleSpec {
    /// An all-zero slot (nothing installed).
    Empty,
    /// An analog board (`board_type` 1..=6) with up to 16 channels.
    Analog {
        node_address: u8,
        board_type: u8,
        channels: Vec<AnalogChannel>,
    },
    /// A digital board: `0x41` (32 inputs) or `0x46` (16 outputs).
    Digital {
        node_address: u8,
        board_type: u8,
        /// Bit N = channel N value.
        values: u32,
        /// Bit N = channel N abnormal.
        abnormal: u32,
    },
}

impl ModuleSpec {
    /// The 512-byte module record the scan parser reads.
    pub fn record(&self) -> [u8; MODULE_LEN] {
        let mut raw = [0u8; MODULE_LEN];
        match self {
            Self::Empty => {}
            Self::Analog {
                node_address,
                board_type,
                channels,
            } => {
                raw[0] = *node_address;
                raw[1] = *board_type;
                raw[0x2C] = ONLINE_BIT;
                for (index, channel) in channels.iter().take(16).enumerate() {
                    let at = ANALOG_FIRST + index * ANALOG_STRIDE;
                    raw[at + 1] = channel.signal_type;
                    raw[at + 2] = channel.status;
                    raw[at + 4..at + 6].copy_from_slice(&channel.raw.to_le_bytes());
                }
            }
            Self::Digital {
                node_address,
                board_type,
                values,
                abnormal,
            } => {
                raw[0] = *node_address;
                raw[1] = *board_type;
                raw[0x2C] = ONLINE_BIT;
                raw[0x04..0x08].copy_from_slice(&values.to_le_bytes());
                raw[0x10..0x14].copy_from_slice(&abnormal.to_le_bytes());
            }
        }
        raw
    }
}

/// A plaintext Type-1 I/O scan frame (subtype 3..=18 or 60..=75) carrying two module slots.
pub fn io_scan_datagram(
    station: u8,
    subtype: u8,
    first: &ModuleSpec,
    second: &ModuleSpec,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(2 * MODULE_LEN);
    payload.extend_from_slice(&first.record());
    payload.extend_from_slice(&second.record());
    build_rdb_datagram(IO_TYPE, subtype, 0, station, &payload)
}

/// Fields of a synthetic controller status record (Type-1 subtype 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControllerStatusSpec {
    pub snet_address: u8,
    pub hardware_code: u8,
    pub cnet_ok: [bool; 2],
    pub project_id: u64,
    pub rdb_version: u32,
    pub apu_version: u32,
    pub program_version: u32,
    pub io_version: u32,
    pub run_flags: u8,
    pub system_time_seconds: u32,
    pub cpu_usage_percent: u32,
    pub memory_total: u32,
    pub memory_free: u32,
    pub cnet_load_raw: [u32; 2],
    /// `true` builds the 448-byte form (status + extension table), `false` the 192-byte one.
    pub extended: bool,
}

/// A plaintext controller status frame.
pub fn controller_status_datagram(station: u8, spec: &ControllerStatusSpec) -> Vec<u8> {
    let mut body = vec![0u8; if spec.extended { 0x1C0 } else { 0xC0 }];
    let put = |body: &mut Vec<u8>, at: usize, value: u32| {
        body[at..at + 4].copy_from_slice(&value.to_le_bytes())
    };
    body[0x01] = spec.hardware_code;
    body[0x02] = u8::from(spec.cnet_ok[0]) | (u8::from(spec.cnet_ok[1]) << 1);
    body[0x0C..0x14].copy_from_slice(&spec.project_id.to_le_bytes());
    put(&mut body, 0x14, spec.rdb_version);
    put(&mut body, 0x18, spec.apu_version);
    put(&mut body, 0x1C, spec.program_version);
    body[0x20] = spec.snet_address;
    body[0x21] = spec.run_flags;
    put(&mut body, 0x24, spec.io_version);
    put(&mut body, 0x3C, spec.system_time_seconds);
    put(&mut body, 0x40, spec.cpu_usage_percent);
    put(&mut body, 0x44, spec.memory_free);
    put(&mut body, 0xA8, spec.memory_total);
    put(&mut body, 0xB0, spec.cnet_load_raw[0]);
    put(&mut body, 0xB4, spec.cnet_load_raw[1]);
    build_rdb_datagram(IO_TYPE, CONTROLLER_STATUS_SUBTYPE, 0, station, &body)
}

/// A plaintext module communication-counter frame (Type-1 subtype 23). Missing rows are zero.
pub fn io_comm_datagram(station: u8, counters: &[[u32; 4]]) -> Vec<u8> {
    let mut body = vec![0u8; IO_COMM_ROWS * 16];
    for (row, values) in counters.iter().take(IO_COMM_ROWS).enumerate() {
        for (column, value) in values.iter().enumerate() {
            let at = row * 16 + column * 4;
            body[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    build_rdb_datagram(IO_TYPE, IO_COMM_SUBTYPE, 0, station, &body)
}

/// Wrap a plaintext datagram the way the network does: BlackBox-encrypt the payload, set
/// the encryption flag, keep the header fields and the original footer (CRC over the
/// plaintext frame).
pub fn blackbox_wrap(datagram: &[u8], algorithm: WireAlgorithm) -> Result<Vec<u8>> {
    let payload = &datagram[HEADER_LEN..datagram.len() - FOOTER_LEN];
    let wrapped = encode_large_with_metadata(payload, algorithm, [0x5A; 20])?;
    let mut wire = datagram[..HEADER_LEN].to_vec();
    wire[0x0C] |= BLACKBOX_FLAG;
    wire[8..12].copy_from_slice(&(wrapped.len() as u32).to_le_bytes());
    wire.extend_from_slice(&wrapped);
    wire.extend_from_slice(&datagram[datagram.len() - FOOTER_LEN..]);
    Ok(wire)
}

/// Station of the demo cabinet.
pub const DEMO_STATION: u8 = 0;
/// Project ID the demo controllers report.
pub const DEMO_PROJECT_ID: u64 = 0x0123_4567_89AB_CDEF;

/// The six module slots of the demo cabinet, in slot order 0..=5 (slots 6, 7 are empty):
///
/// | slot | board | content |
/// |---|---|---|
/// | 0 | `0x01` AI | 16 × 4–20 mA, raw `ch * 4096`; ch 15 abnormal |
/// | 1 | `0x02` AI | 16 × Pt100, `20 + ch` ℃; ch 3 underflow (decoded −200 ℃) |
/// | 2 | `0x04` AO | 16 × 4–20 mA, raw `ch * 4096` |
/// | 3 | `0x41` DI | 32 inputs, value bits `0x0000_F0F0`; ch 31 abnormal |
/// | 4 | `0x46` DO | 16 outputs, value bits `0x00FF` |
/// | 5 | — | empty |
pub fn demo_modules() -> Vec<ModuleSpec> {
    let ma_ai = (0..16u16)
        .map(|ch| AnalogChannel {
            signal_type: 0x20 | 9,
            raw: ch * 4096,
            status: if ch == 15 { 0x10 } else { 0 },
        })
        .collect();
    let pt100 = (0..16u16)
        .map(|ch| AnalogChannel {
            signal_type: 0x20 | 14,
            raw: if ch == 3 { 1600 } else { (270 + ch) * 32 },
            status: if ch == 3 { 0x30 } else { 0 },
        })
        .collect();
    let ma_ao = (0..16u16)
        .map(|ch| AnalogChannel {
            signal_type: 0x40 | 2,
            raw: ch * 4096,
            status: 0,
        })
        .collect();
    vec![
        ModuleSpec::Analog {
            node_address: 0x21,
            board_type: 0x01,
            channels: ma_ai,
        },
        ModuleSpec::Analog {
            node_address: 0x22,
            board_type: 0x02,
            channels: pt100,
        },
        ModuleSpec::Analog {
            node_address: 0x23,
            board_type: 0x04,
            channels: ma_ao,
        },
        ModuleSpec::Digital {
            node_address: 0x24,
            board_type: 0x41,
            values: 0x0000_F0F0,
            abnormal: 1 << 31,
        },
        ModuleSpec::Digital {
            node_address: 0x25,
            board_type: 0x46,
            values: 0x00FF,
            abnormal: 0,
        },
        ModuleSpec::Empty,
    ]
}

/// The demo cabinet's four scan frames (subtypes 3..=6, slots 0..=7). Subtype 4 (slots 2, 3)
/// is BlackBox-encrypted with AES, like part of the real broadcast; the rest are plaintext.
pub fn demo_io_datagrams() -> Vec<Vec<u8>> {
    let mut slots = demo_modules();
    slots.resize(8, ModuleSpec::Empty);
    slots
        .chunks(2)
        .enumerate()
        .map(|(index, pair)| {
            let subtype = 3 + index as u8;
            let plain = io_scan_datagram(DEMO_STATION, subtype, &pair[0], &pair[1]);
            if subtype == 4 {
                blackbox_wrap(&plain, WireAlgorithm::Aes128).expect("encrypt demo frame")
            } else {
                plain
            }
        })
        .collect()
}

/// The demo cabinet's redundant controller pair: main (SNet address 2) and standby (3).
pub fn demo_controller_specs() -> [ControllerStatusSpec; 2] {
    let main = ControllerStatusSpec {
        snet_address: 2,
        hardware_code: 0x82,
        cnet_ok: [true, true],
        project_id: DEMO_PROJECT_ID,
        rdb_version: 80,
        apu_version: 1583,
        program_version: 20_260_101,
        io_version: 212,
        run_flags: 0xC7,
        system_time_seconds: 3600,
        cpu_usage_percent: 12,
        memory_total: 512 * 1024 * 1024,
        memory_free: 480 * 1024 * 1024,
        cnet_load_raw: [1000, 2000],
        extended: true,
    };
    let standby = ControllerStatusSpec {
        snet_address: 3,
        run_flags: 0x87,
        cpu_usage_percent: 27,
        ..main
    };
    [main, standby]
}

/// Two communication-counter snapshots of the demo cabinet, taken
/// [`DEMO_COMM_WINDOW_MILLIS`] apart: slots 0..=4 answer every poll, slots 5..=63 are
/// polled but never answer.
pub fn demo_comm_counters() -> [Vec<[u32; 4]>; 2] {
    let snapshot = |polls: u32| {
        (0..IO_COMM_ROWS)
            .map(|slot| {
                if slot < 5 {
                    [polls, polls - 1, polls, polls - 1]
                } else {
                    [polls / 80, polls / 80, 0, 0]
                }
            })
            .collect::<Vec<_>>()
    };
    [snapshot(100_000), snapshot(103_000)]
}

/// Time between the two [`demo_comm_counters`] snapshots.
pub const DEMO_COMM_WINDOW_MILLIS: i64 = 30_000;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        assess_io_comm, parse_data_frame, IoCommState, IoDiagnostic, IoKind, PureRustBlackBox,
        SnetDataBlock, SnetFrame,
    };

    fn decode(bytes: &[u8]) -> SnetDataBlock {
        parse_data_frame(&SnetFrame::parse(bytes).unwrap(), Some(&PureRustBlackBox))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn demo_scans_round_trip_through_the_parser() {
        let frames = demo_io_datagrams();
        assert_eq!(frames.len(), 4);
        let modules: Vec<_> = frames
            .iter()
            .flat_map(|bytes| match decode(bytes) {
                SnetDataBlock::Io(block) => block.modules,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            modules.iter().map(|m| m.module_index).collect::<Vec<_>>(),
            (0..8).collect::<Vec<_>>()
        );
        let count = |kind| {
            modules
                .iter()
                .flat_map(|m| &m.samples)
                .filter(|s| s.kind == kind)
                .count()
        };
        assert_eq!(
            [
                count(IoKind::Ai),
                count(IoKind::Ao),
                count(IoKind::Di),
                count(IoKind::Do)
            ],
            [32, 16, 32, 16]
        );
        let pt100 = &modules[1].samples;
        assert_eq!(pt100[0].unit.as_deref(), Some("℃"));
        assert!((pt100[0].value.unwrap() - 20.0).abs() < 1e-9);
        assert_eq!(pt100[3].diagnostic, IoDiagnostic::Underflow);
        assert_eq!(pt100[3].value, None);
        assert_eq!(pt100[3].decoded_value, Some(-200.0));
        let ma = &modules[0].samples;
        assert!((ma[4].value.unwrap() - (4.0 + 16.0 * 16384.0 / 65536.0)).abs() < 1e-3);
        assert_eq!(ma[15].diagnostic, IoDiagnostic::ChannelAbnormal);
        assert_eq!(modules[3].samples[4].value, Some(1.0));
        assert_eq!(modules[3].samples[0].value, Some(0.0));
        assert_eq!(
            modules[3].samples[31].diagnostic,
            IoDiagnostic::ChannelAbnormal
        );
        assert!(modules[5].samples.is_empty() && !modules[5].online);
    }

    #[test]
    fn the_encrypted_demo_frame_needs_the_decoder() {
        let frames = demo_io_datagrams();
        let frame = SnetFrame::parse(&frames[1]).unwrap();
        assert!(frame.header.is_blackbox_wrapped());
        assert!(parse_data_frame(&frame, None).is_err());
        let plain = SnetFrame::parse(&frames[0]).unwrap();
        assert!(!plain.header.is_blackbox_wrapped());
    }

    #[test]
    fn demo_controllers_and_counters_round_trip() {
        for spec in demo_controller_specs() {
            let SnetDataBlock::Controller(status) =
                decode(&controller_status_datagram(DEMO_STATION, &spec))
            else {
                panic!("not a controller block");
            };
            assert_eq!(status.snet_address, spec.snet_address);
            assert_eq!(status.project_id, DEMO_PROJECT_ID);
            assert_eq!(status.raw.len(), 448);
            assert_eq!(status.memory_usage_percent, Some(6));
            assert_eq!(status.main_run, spec.snet_address == 2);
        }
        let [before, after] = demo_comm_counters();
        let SnetDataBlock::IoComm(first) = decode(&io_comm_datagram(DEMO_STATION, &before)) else {
            panic!("not a comm block");
        };
        assert_eq!(first.counters.len(), IO_COMM_ROWS);
        for slot in 0..IO_COMM_ROWS {
            let (_, state) = assess_io_comm(before[slot], after[slot]);
            let expected = if slot < 5 {
                IoCommState::Normal
            } else {
                IoCommState::NoResponse
            };
            assert_eq!(state, expected, "slot {slot}");
        }
    }
}
