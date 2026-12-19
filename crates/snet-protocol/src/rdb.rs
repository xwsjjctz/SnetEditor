use super::blackbox::BlackBoxDecoder;
use super::error::{Error, Result};
use super::frame::{SnetFrame, SnetHeader, RDB_TYPE};

pub const RDB_BLOCK_LEN: usize = 1024;
pub const SUBTYPE_ALARM_STATUS: u8 = 35;
pub const SUBTYPE_CURRENT_VALUE: u8 = 36;
pub const SUBTYPE_QUALITY_STATUS: u8 = 37;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PointAddress {
    pub station: u8,
    pub packed_index: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurrentSample {
    pub address: PointAddress,
    pub raw: u32,
}

impl CurrentSample {
    pub fn as_f32(self) -> f32 {
        f32::from_bits(self.raw)
    }

    pub fn as_i32(self) -> i32 {
        self.raw as i32
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StatusKind {
    Quality,
    Alarm,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusSample {
    pub address: PointAddress,
    pub raw: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CurrentBlock {
    pub station: u8,
    pub group: u8,
    pub chunk: u8,
    pub samples: Vec<CurrentSample>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatusBlock {
    pub station: u8,
    pub group: u8,
    pub chunk: u8,
    pub kind: StatusKind,
    pub samples: Vec<StatusSample>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RdbBlock {
    Current(CurrentBlock),
    Status(StatusBlock),
}

impl RdbBlock {
    pub fn station(&self) -> u8 {
        match self {
            Self::Current(block) => block.station,
            Self::Status(block) => block.station,
        }
    }

    pub fn sample_count(&self) -> usize {
        match self {
            Self::Current(block) => block.samples.len(),
            Self::Status(block) => block.samples.len(),
        }
    }
}

pub fn parse_rdb_frame(
    frame: &SnetFrame<'_>,
    decoder: Option<&dyn BlackBoxDecoder>,
) -> Result<RdbBlock> {
    if frame.header.message_type() != RDB_TYPE {
        return Err(Error::NotRdbType(frame.header.message_type()));
    }

    if frame.header.is_blackbox_wrapped() {
        let decoder = decoder.ok_or(Error::BlackBoxRequired)?;
        let plaintext = decoder.decode(frame.payload)?;
        parse_rdb_payload(&frame.header, &plaintext)
    } else {
        parse_rdb_payload(&frame.header, frame.payload)
    }
}

pub fn parse_rdb_payload(header: &SnetHeader, payload: &[u8]) -> Result<RdbBlock> {
    if payload.len() != RDB_BLOCK_LEN {
        return Err(Error::RdbPayloadLength {
            subtype: header.subtype1,
            expected: RDB_BLOCK_LEN,
            actual: payload.len(),
        });
    }

    match header.subtype1 {
        // Older controllers encode the chunk in subtype1, ignoring subtype2.
        // The vendor copies 256 u32 values at ((subtype1 - 1) & 15) * 1024
        // and the quality u16 array at (16 + ((subtype1 - 23) & 7)) * 1024.
        1..=16 => {
            let mut legacy = *header;
            legacy.subtype2 = header.subtype1 - 1;
            parse_current(&legacy, payload)
        }
        23..=30 => {
            let mut legacy = *header;
            legacy.subtype2 = header.subtype1 - 23;
            parse_status(&legacy, payload, StatusKind::Quality)
        }
        SUBTYPE_CURRENT_VALUE => parse_current(header, payload),
        SUBTYPE_QUALITY_STATUS => parse_status(header, payload, StatusKind::Quality),
        SUBTYPE_ALARM_STATUS => parse_status(header, payload, StatusKind::Alarm),
        subtype => Err(Error::UnsupportedRdbSubtype(subtype)),
    }
}

fn parse_current(header: &SnetHeader, payload: &[u8]) -> Result<RdbBlock> {
    let group = header.subtype2 >> 4;
    let chunk = header.subtype2 & 0x0F;
    let base_index = (u16::from(group) << 12) | (u16::from(chunk) << 8);
    let mut samples = Vec::with_capacity(256);
    for (index, bytes) in payload.as_chunks::<4>().0.iter().enumerate() {
        let raw = u32::from_le_bytes(*bytes);
        samples.push(CurrentSample {
            address: PointAddress {
                station: header.station,
                packed_index: base_index | index as u16,
            },
            raw,
        });
    }
    Ok(RdbBlock::Current(CurrentBlock {
        station: header.station,
        group,
        chunk,
        samples,
    }))
}

fn parse_status(header: &SnetHeader, payload: &[u8], kind: StatusKind) -> Result<RdbBlock> {
    let group = header.subtype2 >> 3;
    let chunk = header.subtype2 & 0x07;
    let base_index = (u16::from(group) << 12) | (u16::from(chunk) << 9);
    let mut samples = Vec::with_capacity(512);
    for (index, bytes) in payload.as_chunks::<2>().0.iter().enumerate() {
        let raw = u16::from_le_bytes(*bytes);
        samples.push(StatusSample {
            address: PointAddress {
                station: header.station,
                packed_index: base_index | index as u16,
            },
            raw,
        });
    }
    Ok(RdbBlock::Status(StatusBlock {
        station: header.station,
        group,
        chunk,
        kind,
        samples,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::blackbox::{encode_large_with_metadata, PureRustBlackBox, WireAlgorithm};
    use super::super::frame::{build_test_datagram, SnetFrame};
    use super::*;
    use crate::field_fixture;

    #[test]
    fn maps_current_value_indices() {
        let mut payload = vec![0u8; RDB_BLOCK_LEN];
        payload[0..4].copy_from_slice(&12.5f32.to_bits().to_le_bytes());
        payload[1020..1024].copy_from_slice(&(-7i32).to_le_bytes());
        let datagram = build_test_datagram(2, 36, 0x23, 9, &payload);
        let frame = SnetFrame::parse(&datagram).unwrap();
        let RdbBlock::Current(block) = parse_rdb_frame(&frame, None).unwrap() else {
            panic!("expected current block")
        };
        assert_eq!((block.group, block.chunk), (2, 3));
        assert_eq!(block.samples.len(), 256);
        assert_eq!(block.samples[0].address.packed_index, 0x2300);
        assert_eq!(block.samples[255].address.packed_index, 0x23FF);
        assert_eq!(block.samples[0].as_f32(), 12.5);
        assert_eq!(block.samples[255].as_i32(), -7);
    }

    #[test]
    fn maps_quality_status_indices() {
        let mut payload = vec![0u8; RDB_BLOCK_LEN];
        payload[0..2].copy_from_slice(&0x1234u16.to_le_bytes());
        let datagram = build_test_datagram(2, 37, 0x13, 4, &payload);
        let frame = SnetFrame::parse(&datagram).unwrap();
        let RdbBlock::Status(block) = parse_rdb_frame(&frame, None).unwrap() else {
            panic!("expected status block")
        };
        assert_eq!(block.kind, StatusKind::Quality);
        assert_eq!((block.group, block.chunk), (2, 3));
        assert_eq!(block.samples.len(), 512);
        assert_eq!(block.samples[0].address.packed_index, 0x2600);
        assert_eq!(block.samples[511].address.packed_index, 0x27FF);
        assert_eq!(block.samples[0].raw, 0x1234);
    }

    #[test]
    fn maps_every_legacy_current_chunk_and_preserves_header_station() {
        let payload = vec![0u8; RDB_BLOCK_LEN];
        for subtype in 1..=16 {
            // subtype2 and the sender/source byte at 0x0f do not encode the
            // legacy chunk or logical station.
            let datagram = build_test_datagram(2, subtype, 0xff, 0, &payload);
            let frame = SnetFrame::parse(&datagram).unwrap();
            let mut header = frame.header;
            header.reserved_0f = 2;
            let RdbBlock::Current(block) = parse_rdb_payload(&header, &payload).unwrap() else {
                panic!("expected current block")
            };
            let start = u16::from(subtype - 1) * 256;
            assert_eq!(
                (block.group, block.chunk, block.station),
                (0, subtype - 1, 0)
            );
            assert_eq!(block.samples.len(), 256);
            assert_eq!(
                block.samples[0].address,
                PointAddress {
                    station: 0,
                    packed_index: start
                }
            );
            assert_eq!(block.samples[255].address.packed_index, start + 255);
        }
    }

    #[test]
    fn maps_every_legacy_quality_chunk() {
        let payload = vec![0x44u8; RDB_BLOCK_LEN];
        for subtype in 23..=30 {
            let datagram = build_test_datagram(2, subtype, 0xff, 7, &payload);
            let frame = SnetFrame::parse(&datagram).unwrap();
            let RdbBlock::Status(block) = parse_rdb_frame(&frame, None).unwrap() else {
                panic!("expected status block")
            };
            let start = u16::from(subtype - 23) * 512;
            assert_eq!(
                (block.group, block.chunk, block.station),
                (0, subtype - 23, 7)
            );
            assert_eq!(block.kind, StatusKind::Quality);
            assert_eq!(block.samples.len(), 512);
            assert_eq!(block.samples[0].address.packed_index, start);
            assert_eq!(block.samples[511].address.packed_index, start + 511);
            assert_eq!(block.samples[511].raw, 0x4444);
        }
    }

    #[test]
    fn rejects_malformed_legacy_lengths_and_unassigned_subtypes() {
        for subtype in [1, 16, 23, 30] {
            for length in [0, 1023, 1025] {
                let payload = vec![0u8; length];
                let datagram = build_test_datagram(2, subtype, 0, 0, &payload);
                let frame = SnetFrame::parse(&datagram).unwrap();
                assert!(matches!(
                    parse_rdb_frame(&frame, None),
                    Err(Error::RdbPayloadLength { .. })
                ));
            }
        }
        let payload = vec![0u8; RDB_BLOCK_LEN];
        for subtype in [0, 17, 18, 19, 22, 31, 34, 38, 255] {
            let datagram = build_test_datagram(2, subtype, 0, 0, &payload);
            let frame = SnetFrame::parse(&datagram).unwrap();
            assert!(
                matches!(parse_rdb_frame(&frame, None), Err(Error::UnsupportedRdbSubtype(s)) if s == subtype)
            );
        }
    }

    #[test]
    fn decodes_field_capture_legacy_current_quality_and_alarm_values() {
        // The legacy capture fixtures are local field evidence kept out of Git;
        // skip instead of failing on a checkout that does not contain them.
        let Some(current) = field_fixture("snet-legacy/legacy-2.bin") else {
            return;
        };
        let frame = SnetFrame::parse(&current).unwrap();
        assert_eq!((frame.header.reserved_0f, frame.header.station), (2, 0));
        let RdbBlock::Current(block) = parse_rdb_frame(&frame, None).unwrap() else {
            panic!("expected current block")
        };
        assert_eq!(
            block.samples[2].address,
            PointAddress {
                station: 0,
                packed_index: 258
            }
        );
        assert_eq!(block.samples[2].raw, 0x41900000);
        assert_eq!(block.samples[2].as_f32(), 18.0);

        for (name, first_index, first_value) in [
            ("snet-legacy/legacy-23.bin", 0u16, 0x0040u16),
            ("snet-legacy/legacy-24.bin", 512, 0x0344),
        ] {
            let Some(bytes) = field_fixture(name) else {
                continue;
            };
            let frame = SnetFrame::parse(&bytes).unwrap();
            let RdbBlock::Status(block) = parse_rdb_frame(&frame, None).unwrap() else {
                panic!("expected quality block")
            };
            assert_eq!(block.kind, StatusKind::Quality);
            assert_eq!(
                block.samples[0].address,
                PointAddress {
                    station: 0,
                    packed_index: first_index
                }
            );
            assert_eq!(block.samples[0].raw, first_value);
        }
        for (name, first_index) in [
            ("snet-legacy/legacy-1.bin", 0u16),
            ("snet-legacy/legacy-3.bin", 512),
        ] {
            let Some(bytes) = field_fixture(name) else {
                continue;
            };
            let frame = SnetFrame::parse(&bytes).unwrap();
            let RdbBlock::Current(block) = parse_rdb_frame(&frame, None).unwrap() else {
                panic!("expected current block")
            };
            assert_eq!(block.samples[0].address.packed_index, first_index);
        }
        let Some(bytes) = field_fixture("snet-legacy/legacy-35.bin") else {
            return;
        };
        let frame = SnetFrame::parse(&bytes).unwrap();
        let RdbBlock::Status(block) = parse_rdb_frame(&frame, None).unwrap() else {
            panic!("expected alarm block")
        };
        assert_eq!(block.kind, StatusKind::Alarm);
        assert_eq!(block.samples[2].raw, 0x8000);
    }

    #[test]
    fn uses_injected_blackbox_decoder() {
        let plaintext = vec![0u8; RDB_BLOCK_LEN];
        let mut wrapped = vec![0xAA; 20];
        wrapped.extend_from_slice(&plaintext);
        let datagram = build_test_datagram(0x82, 35, 0, 1, &wrapped);
        let frame = SnetFrame::parse(&datagram).unwrap();
        let decoder = |input: &[u8]| Ok(input[20..].to_vec());
        let block = parse_rdb_frame(&frame, Some(&decoder)).unwrap();
        assert_eq!(block.sample_count(), 512);
    }

    #[test]
    fn parses_blackbox_wrapped_current_values_end_to_end() {
        let mut plaintext = vec![0u8; RDB_BLOCK_LEN];
        plaintext[..4].copy_from_slice(&42.25f32.to_bits().to_le_bytes());
        let metadata = [
            0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA, 0xCB, 0xDC, 0xED,
            0xFE, 0x0F, 0, 0xA5, 0x5A, 0xC3,
        ];
        let wrapped =
            encode_large_with_metadata(&plaintext, WireAlgorithm::Camellia128, metadata).unwrap();
        let datagram = build_test_datagram(0x82, 36, 0x23, 9, &wrapped);
        let frame = SnetFrame::parse(&datagram).unwrap();
        let RdbBlock::Current(block) = parse_rdb_frame(&frame, Some(&PureRustBlackBox)).unwrap()
        else {
            panic!("expected current block")
        };
        assert_eq!(block.samples[0].as_f32(), 42.25);
        assert_eq!(block.samples[0].address.packed_index, 0x2300);
    }
}
