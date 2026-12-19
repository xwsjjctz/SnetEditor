use super::error::{Error, Result};
use super::{crc32, decode_large};

pub const HEADER_LEN: usize = 0x18;
pub const FOOTER_LEN: usize = 8;
pub const MIN_DATAGRAM_LEN: usize = HEADER_LEN + FOOTER_LEN;
pub const BLACKBOX_FLAG: u8 = 0x80;
pub const RDB_TYPE: u8 = 2;

const UWIN_LOW_BYTES: [u8; 4] = *b"UWin";
const TECH_HIGH_BYTES: [u8; 4] = *b"Tech";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseOptions {
    /// If set, regular frames must carry this exact 64-bit project ID.
    pub expected_project_id: Option<u64>,
    /// UWin uses the literal `UWin`/`Tech` pair to bypass normal project-ID matching.
    pub allow_special_project_marker: bool,
    pub minimum_version: u8,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            expected_project_id: None,
            allow_special_project_marker: true,
            minimum_version: 3,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnetHeader {
    pub project_id_low: u32,
    pub reserved_04: u32,
    pub payload_len: u32,
    pub raw_type: u8,
    pub subtype1: u8,
    pub subtype2: u8,
    pub reserved_0f: u8,
    pub station: u8,
    pub field_11: u32,
    pub reserved_15: u16,
    pub version: u8,
}

impl SnetHeader {
    pub fn message_type(&self) -> u8 {
        self.raw_type & !BLACKBOX_FLAG
    }

    pub fn is_blackbox_wrapped(&self) -> bool {
        self.raw_type & BLACKBOX_FLAG != 0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SnetFrame<'a> {
    pub header: SnetHeader,
    pub payload: &'a [u8],
    pub crc32: u32,
    pub project_id_high: u32,
    pub uses_special_project_marker: bool,
}

impl<'a> SnetFrame<'a> {
    pub fn parse(datagram: &'a [u8]) -> Result<Self> {
        Self::parse_with_options(datagram, ParseOptions::default())
    }

    pub fn parse_with_options(datagram: &'a [u8], options: ParseOptions) -> Result<Self> {
        if datagram.len() < MIN_DATAGRAM_LEN {
            return Err(Error::DatagramTooShort {
                actual: datagram.len(),
                minimum: MIN_DATAGRAM_LEN,
            });
        }

        let payload_len_u32 = read_u32(datagram, 0x08);
        let payload_len = usize::try_from(payload_len_u32).map_err(|_| Error::LengthOverflow)?;
        let expected_total = HEADER_LEN
            .checked_add(payload_len)
            .and_then(|value| value.checked_add(FOOTER_LEN))
            .ok_or(Error::LengthOverflow)?;
        if datagram.len() != expected_total {
            return Err(Error::LengthMismatch {
                declared_payload: payload_len,
                actual: datagram.len(),
            });
        }

        let header = SnetHeader {
            project_id_low: read_u32(datagram, 0x00),
            reserved_04: read_u32(datagram, 0x04),
            payload_len: payload_len_u32,
            raw_type: datagram[0x0C],
            subtype1: datagram[0x0D],
            subtype2: datagram[0x0E],
            reserved_0f: datagram[0x0F],
            station: datagram[0x10],
            field_11: read_u32(datagram, 0x11),
            reserved_15: read_u16(datagram, 0x15),
            version: datagram[0x17],
        };

        if header.version < options.minimum_version {
            return Err(Error::UnsupportedVersion {
                actual: header.version,
                minimum: options.minimum_version,
            });
        }

        let payload_end = HEADER_LEN + payload_len;
        let stored_crc = read_u32(datagram, payload_end);
        let project_id_high = read_u32(datagram, payload_end + 4);
        let special = datagram[0..4] == UWIN_LOW_BYTES
            && datagram[payload_end + 4..payload_end + 8] == TECH_HIGH_BYTES;
        if special {
            if !options.allow_special_project_marker {
                return Err(Error::SpecialProjectMarkerRejected);
            }
        } else if let Some(expected) = options.expected_project_id {
            let actual = (u64::from(project_id_high) << 32) | u64::from(header.project_id_low);
            if actual != expected {
                return Err(Error::ProjectIdMismatch { expected, actual });
            }
        }

        let mut calculated_crc = crc32::ieee(&datagram[..payload_end]);
        if stored_crc != calculated_crc && header.is_blackbox_wrapped() {
            // Global multicast preserves the checksum of the original plaintext
            // envelope. BlackBox adds 20 bytes and changes Type/DataLen on wire;
            // the receiver must restore those fields before checking that CRC.
            // Also retain support for envelopes whose checksum covers ciphertext.
            let plaintext = decode_large(&datagram[HEADER_LEN..payload_end])?;
            let plaintext_len =
                u32::try_from(plaintext.len()).map_err(|_| Error::LengthOverflow)?;
            let mut restored = datagram[..HEADER_LEN].to_vec();
            restored[0x08..0x0C].copy_from_slice(&plaintext_len.to_le_bytes());
            restored[0x0C] &= !BLACKBOX_FLAG;
            restored.extend_from_slice(&plaintext);
            calculated_crc = crc32::ieee(&restored);
        }
        if stored_crc != calculated_crc {
            return Err(Error::CrcMismatch {
                expected: stored_crc,
                actual: calculated_crc,
            });
        }

        Ok(Self {
            header,
            payload: &datagram[HEADER_LEN..payload_end],
            crc32: stored_crc,
            project_id_high,
            uses_special_project_marker: special,
        })
    }

    pub fn project_id(&self) -> Option<u64> {
        (!self.uses_special_project_marker).then(|| {
            (u64::from(self.project_id_high) << 32) | u64::from(self.header.project_id_low)
        })
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

pub fn build_rdb_datagram(
    raw_type: u8,
    subtype1: u8,
    subtype2: u8,
    station: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut result = vec![0u8; HEADER_LEN + payload.len() + FOOTER_LEN];
    result[0..4].copy_from_slice(&UWIN_LOW_BYTES);
    result[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    result[0x0C] = raw_type;
    result[0x0D] = subtype1;
    result[0x0E] = subtype2;
    result[0x10] = station;
    result[0x17] = 3;
    result[HEADER_LEN..HEADER_LEN + payload.len()].copy_from_slice(payload);
    let payload_end = HEADER_LEN + payload.len();
    let crc = crc32::ieee(&result[..payload_end]);
    result[payload_end..payload_end + 4].copy_from_slice(&crc.to_le_bytes());
    result[payload_end + 4..payload_end + 8].copy_from_slice(&TECH_HIGH_BYTES);
    result
}

#[cfg(test)]
pub(crate) fn build_test_datagram(
    raw_type: u8,
    subtype1: u8,
    subtype2: u8,
    station: u8,
    payload: &[u8],
) -> Vec<u8> {
    build_rdb_datagram(raw_type, subtype1, subtype2, station, payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{encode_large_with_metadata, WireAlgorithm};

    fn plaintext_checked_encrypted_frame() -> Vec<u8> {
        let plaintext = vec![0x31; 1024];
        let original = build_test_datagram(2, 36, 0, 7, &plaintext);
        let wrapped =
            encode_large_with_metadata(&plaintext, WireAlgorithm::Rc6_32_20_16, [11; 20]).unwrap();
        let mut wire = original[..HEADER_LEN].to_vec();
        wire[0x0C] |= BLACKBOX_FLAG;
        wire[8..12].copy_from_slice(&(wrapped.len() as u32).to_le_bytes());
        wire.extend_from_slice(&wrapped);
        wire.extend_from_slice(&original[original.len() - FOOTER_LEN..]);
        wire
    }

    #[test]
    fn parses_and_validates_frame() {
        let bytes = build_test_datagram(2, 36, 0x23, 7, &[1, 2, 3, 4]);
        let frame = SnetFrame::parse(&bytes).unwrap();
        assert_eq!(frame.header.message_type(), 2);
        assert_eq!(frame.header.subtype1, 36);
        assert_eq!(frame.header.subtype2, 0x23);
        assert_eq!(frame.header.station, 7);
        assert_eq!(frame.payload, &[1, 2, 3, 4]);
        assert!(frame.uses_special_project_marker);
        assert_eq!(frame.project_id(), None);
    }

    #[test]
    fn recognizes_blackbox_flag() {
        let bytes = build_test_datagram(0x82, 36, 0, 1, &[0; 20]);
        let frame = SnetFrame::parse(&bytes).unwrap();
        assert_eq!(frame.header.message_type(), RDB_TYPE);
        assert!(frame.header.is_blackbox_wrapped());
    }

    #[test]
    fn rejects_crc_corruption() {
        let mut bytes = build_test_datagram(2, 36, 0, 1, &[1, 2, 3]);
        bytes[HEADER_LEN] ^= 0x80;
        assert!(matches!(
            SnetFrame::parse(&bytes),
            Err(Error::CrcMismatch { .. })
        ));
    }

    #[test]
    fn validates_plaintext_crc_without_mutating_the_wire_envelope() {
        let bytes = plaintext_checked_encrypted_frame();
        let saved = bytes.clone();
        let frame = SnetFrame::parse(&bytes).unwrap();
        assert!(frame.header.is_blackbox_wrapped());
        assert_eq!(frame.header.payload_len, 1044);
        assert_eq!(frame.payload.len(), 1044);
        assert_eq!(frame.header.station, 7);
        assert_eq!(bytes, saved);
    }

    #[test]
    fn plaintext_crc_path_rejects_checksum_and_header_corruption() {
        let original = plaintext_checked_encrypted_frame();
        let mut checksum = original.clone();
        let crc_offset = checksum.len() - FOOTER_LEN;
        checksum[crc_offset] ^= 1;
        assert!(matches!(
            SnetFrame::parse(&checksum),
            Err(Error::CrcMismatch { .. })
        ));
        let mut header = original.clone();
        header[0x10] ^= 1;
        assert!(matches!(
            SnetFrame::parse(&header),
            Err(Error::CrcMismatch { .. })
        ));
        let mut ciphertext = original;
        ciphertext[HEADER_LEN] ^= 1;
        assert!(SnetFrame::parse(&ciphertext).is_err());
    }

    #[test]
    fn validates_encrypted_frame_length_version_and_identity_before_decoding() {
        let original = plaintext_checked_encrypted_frame();
        let mut truncated = original.clone();
        truncated.pop();
        assert!(matches!(
            SnetFrame::parse(&truncated),
            Err(Error::LengthMismatch { .. })
        ));
        let mut version = original.clone();
        version[0x17] = 2;
        assert!(matches!(
            SnetFrame::parse(&version),
            Err(Error::UnsupportedVersion { .. })
        ));
        let options = ParseOptions {
            allow_special_project_marker: false,
            ..ParseOptions::default()
        };
        assert!(matches!(
            SnetFrame::parse_with_options(&original, options),
            Err(Error::SpecialProjectMarkerRejected)
        ));
        let mut project = original;
        project[0] = 1;
        let options = ParseOptions {
            expected_project_id: Some(42),
            ..ParseOptions::default()
        };
        assert!(matches!(
            SnetFrame::parse_with_options(&project, options),
            Err(Error::ProjectIdMismatch { .. })
        ));
    }
}
