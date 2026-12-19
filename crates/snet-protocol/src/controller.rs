//! Type-1 subtype 1: status of one control module of a (redundant) station.
//!
//! The payload is 192 or 448 bytes: the first 192 are a per-controller status
//! record, the rest an extension table. Field names follow the vendor's own
//! names for each payload offset (local notes).
use super::{BlackBoxDecoder, Error, Result, SnetFrame, SnetHeader};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const CONTROLLER_STATUS_SUBTYPE: u8 = 1;
const STATUS_LEN: usize = 0xC0;
const EXTENDED_STATUS_LEN: usize = 0x1C0;
/// Substituted when total memory is zero.
const DEFAULT_MEMORY_TOTAL: u32 = 0x0100_0000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ControllerStatus {
    pub station: u8,
    /// +0x20. Equal to the sender's SNet address in field captures; no vendor
    /// getter reads it, so it only identifies the controller within this tool.
    pub snet_address: u8,
    /// +0x01, hardware version code of the module.
    pub hardware_code: u8,
    /// +0x02 bits 0/1, CNET1STS/CNET2STS.
    pub cnet_ok: [bool; 2],
    /// +0x0C: the project in the controller.
    /// Serialized as `0x` + 16 hex digits; a JSON number would lose precision.
    #[serde(with = "hex_u64")]
    #[schemars(with = "String")]
    pub project_id: u64,
    /// +0x14, RDBVER. Type-2 headers carry the same value at 0x11.
    pub rdb_version: u32,
    /// +0x18, APUVER. Type-3 payload headers carry the same value.
    pub apu_version: u32,
    /// +0x1C, CTLPROG.
    pub program_version: u32,
    /// +0x24, IOVER.
    pub io_version: u32,
    /// +0x21 as received; `main_run` is derived from it.
    pub run_flags: u8,
    /// Main-run rule: bit 0x40 for hardware 0x74/0x76/0x53,
    /// otherwise both bits 0xC0.
    pub main_run: bool,
    /// +0x3C, SYSTIME in seconds; the vendor rejects negative values.
    pub system_time_seconds: Option<u32>,
    /// +0x40, CPUUSAGE.
    pub cpu_usage_percent: u32,
    /// +0xA8 total and +0x44 free memory, MEMUSAGE inputs.
    pub memory_total: u32,
    pub memory_free: u32,
    /// Vendor formula `(total - free) * 100 / total`, truncated. None when
    /// free exceeds total instead of reporting a negative usage.
    pub memory_usage_percent: Option<u32>,
    /// +0xB0/+0xB4. UWin 1.07a shows `raw / 100` as CNET1LOAD/CNET2LOAD, but
    /// field firmware sends monotonically increasing values here, so the parser
    /// keeps them raw rather than presenting them as a load.
    pub cnet_load_raw: [u32; 2],
    /// Complete payload, including the 256-byte extension when present.
    pub raw: Vec<u8>,
}

mod hex_u64 {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("0x{value:016X}"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let text = String::deserialize(deserializer)?;
        let digits = text
            .strip_prefix("0x")
            .ok_or_else(|| D::Error::custom("project ID must start with 0x"))?;
        u64::from_str_radix(digits, 16).map_err(D::Error::custom)
    }
}

pub fn is_controller_status(header: &SnetHeader) -> bool {
    header.message_type() == 1 && header.subtype1 == CONTROLLER_STATUS_SUBTYPE
}

pub fn parse_controller_frame(
    frame: &SnetFrame<'_>,
    decoder: Option<&dyn BlackBoxDecoder>,
) -> Result<Option<ControllerStatus>> {
    if !is_controller_status(&frame.header) {
        return Ok(None);
    }
    if frame.header.is_blackbox_wrapped() {
        let body = decoder
            .ok_or(Error::BlackBoxRequired)?
            .decode(frame.payload)?;
        parse_controller_payload(&frame.header, &body).map(Some)
    } else {
        parse_controller_payload(&frame.header, frame.payload).map(Some)
    }
}

pub fn parse_controller_payload(header: &SnetHeader, body: &[u8]) -> Result<ControllerStatus> {
    if body.len() != STATUS_LEN && body.len() != EXTENDED_STATUS_LEN {
        return Err(Error::InvalidArgument(format!(
            "controller status requires {STATUS_LEN} or {EXTENDED_STATUS_LEN} bytes, got {}",
            body.len()
        )));
    }
    let word = |at: usize| u32::from_le_bytes(body[at..at + 4].try_into().expect("status word"));
    let hardware_code = body[0x01];
    let run_flags = body[0x21];
    let main_run = if matches!(hardware_code, 0x74 | 0x76 | 0x53) {
        run_flags & 0x40 != 0
    } else {
        run_flags & 0xC0 == 0xC0
    };
    let memory_total = word(0xA8);
    let memory_free = word(0x44);
    let divisor = if memory_total == 0 {
        DEFAULT_MEMORY_TOTAL
    } else {
        memory_total
    };
    let memory_usage_percent = divisor
        .checked_sub(memory_free)
        .map(|used| (u64::from(used) * 100 / u64::from(divisor)) as u32);
    let system_time = word(0x3C);
    Ok(ControllerStatus {
        station: header.station,
        snet_address: body[0x20],
        hardware_code,
        cnet_ok: [body[0x02] & 1 != 0, body[0x02] & 2 != 0],
        project_id: u64::from_le_bytes(body[0x0C..0x14].try_into().expect("project id")),
        rdb_version: word(0x14),
        apu_version: word(0x18),
        program_version: word(0x1C),
        io_version: word(0x24),
        run_flags,
        main_run,
        system_time_seconds: i32::try_from(system_time).is_ok().then_some(system_time),
        cpu_usage_percent: word(0x40),
        memory_total,
        memory_free,
        memory_usage_percent,
        cnet_load_raw: [word(0xB0), word(0xB4)],
        raw: body.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::build_test_datagram;

    fn status(hardware: u8, flags: u8) -> Vec<u8> {
        let mut body = vec![0; STATUS_LEN];
        body[0x01] = hardware;
        body[0x02] = 0x02;
        body[0x0C..0x14].copy_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        body[0x14..0x18].copy_from_slice(&80u32.to_le_bytes());
        body[0x18..0x1C].copy_from_slice(&1583u32.to_le_bytes());
        body[0x1C..0x20].copy_from_slice(&20_051_212u32.to_le_bytes());
        body[0x20] = 9;
        body[0x21] = flags;
        body[0x24..0x28].copy_from_slice(&212u32.to_le_bytes());
        body[0x3C..0x40].copy_from_slice(&7683u32.to_le_bytes());
        body[0x40..0x44].copy_from_slice(&27u32.to_le_bytes());
        body[0x44..0x48].copy_from_slice(&768u32.to_le_bytes());
        body[0xA8..0xAC].copy_from_slice(&1024u32.to_le_bytes());
        body[0xB0..0xB4].copy_from_slice(&5u32.to_le_bytes());
        body[0xB4..0xB8].copy_from_slice(&6u32.to_le_bytes());
        body
    }

    fn parse(body: &[u8]) -> Result<Option<ControllerStatus>> {
        let bytes = build_test_datagram(1, CONTROLLER_STATUS_SUBTYPE, 0, 4, body);
        parse_controller_frame(&SnetFrame::parse(&bytes).unwrap(), None)
    }

    #[test]
    fn decodes_vendor_status_fields_from_both_lengths() {
        for len in [STATUS_LEN, EXTENDED_STATUS_LEN] {
            let mut body = status(0x82, 0xC7);
            body.resize(len, 0xEE);
            let status = parse(&body).unwrap().unwrap();
            assert_eq!(status.station, 4);
            assert_eq!(status.snet_address, 9);
            assert_eq!(status.hardware_code, 0x82);
            assert_eq!(status.cnet_ok, [false, true]);
            assert_eq!(status.project_id, 0x0102_0304_0506_0708);
            assert_eq!(
                (
                    status.rdb_version,
                    status.apu_version,
                    status.program_version,
                    status.io_version
                ),
                (80, 1583, 20_051_212, 212)
            );
            assert!(status.main_run);
            assert_eq!(status.system_time_seconds, Some(7683));
            assert_eq!(status.cpu_usage_percent, 27);
            assert_eq!(status.memory_usage_percent, Some(25));
            assert_eq!(status.cnet_load_raw, [5, 6]);
            assert_eq!(status.raw.len(), len);
        }
    }

    #[test]
    fn project_id_round_trips_as_an_exact_hex_string() {
        let mut status = parse(&status(0x82, 0)).unwrap().unwrap();
        status.project_id = 0x1122_3344_5566_7788;
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["project_id"], "0x1122334455667788");
        let back: ControllerStatus = serde_json::from_value(json).unwrap();
        assert_eq!(back, status);
        let mut bad = serde_json::to_value(&status).unwrap();
        bad["project_id"] = serde_json::json!(5);
        assert!(serde_json::from_value::<ControllerStatus>(bad).is_err());
    }

    #[test]
    fn main_run_follows_the_hardware_specific_vendor_rule() {
        let main = |hardware, flags| parse(&status(hardware, flags)).unwrap().unwrap().main_run;
        assert!(!main(0x82, 0x87));
        assert!(!main(0x82, 0x40));
        assert!(main(0x82, 0xC0));
        for hardware in [0x74, 0x76, 0x53] {
            assert!(main(hardware, 0x40));
            assert!(!main(hardware, 0x80));
        }
    }

    #[test]
    fn memory_and_time_edge_cases_never_invent_values() {
        let mut body = status(0x82, 0);
        body[0xA8..0xAC].copy_from_slice(&0u32.to_le_bytes());
        body[0x44..0x48].copy_from_slice(&0x0080_0000u32.to_le_bytes());
        body[0x3C..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        let status = parse(&body).unwrap().unwrap();
        // Zero total uses the vendor's 16 MiB default divisor.
        assert_eq!(status.memory_usage_percent, Some(50));
        assert_eq!(status.system_time_seconds, None);
        body[0xA8..0xAC].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(parse(&body).unwrap().unwrap().memory_usage_percent, None);
    }

    #[test]
    fn rejects_unexpected_lengths_and_ignores_other_subtypes() {
        for len in [0, 191, 193, 447, 449] {
            assert!(parse(&vec![0; len]).is_err());
        }
        for (raw_type, subtype) in [(1, 2), (1, 23), (2, 1), (3, 1)] {
            let bytes = build_test_datagram(raw_type, subtype, 0, 0, &status(0x82, 0));
            assert!(
                parse_controller_frame(&SnetFrame::parse(&bytes).unwrap(), None)
                    .unwrap()
                    .is_none()
            );
        }
    }
}
