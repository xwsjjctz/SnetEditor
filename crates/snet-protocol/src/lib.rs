//! Pure-Rust parser for the UWin SNet wire format.
//!
//! This crate deliberately contains no socket, event, storage, or notification
//! logic: it turns datagrams, captures and UWin project directories into typed
//! Rust values and nothing else. The runtime integration lives in `snet-collect`
//! (multicast receive and persistence), `snet-store` (SQLite) and `snet-web`
//! (read-only console). Keeping the parser free of I/O is what allows every
//! decoded block to be replayed and unit-tested offline.

pub mod alarm_config;
pub mod alarm_events;
pub mod blackbox;
pub mod capture;
pub mod cfg_pos;
pub mod commissioning;
pub mod controller;
pub mod crc32;
pub mod dedup;
pub mod error;
pub mod events;
pub mod expression;
pub mod frame;
pub mod history;
pub mod history_config;
pub mod io;
pub mod io_config;
pub mod io_config_project;
pub mod io_design;
pub mod picture;
pub mod picture_edit;
pub mod picture_names;
pub mod picture_project;
pub mod picture_runtime;
pub mod project;
pub mod project_config;
pub mod project_files;
pub mod project_mapping;
pub mod project_ops;
pub mod project_points;
pub mod project_range;
pub mod project_station;
pub mod rdb;
pub mod rdb_files;
pub mod sf_write;
pub mod synthetic;
pub mod table;

pub use blackbox::{
    decode_large, decode_project_file, encode_large_with_metadata, encode_project_file,
    inspect_project_file, project_file_block_algorithms, recover_large, reencode_project_file,
    reencode_project_file_resized, BlackBoxDecoder, NoBlackBoxDecoder, PureRustBlackBox,
    RecoveredLarge, UwinProjectFileInfo, WireAlgorithm,
};
pub use capture::{read_capture, write_capture, CaptureRecord};
pub use commissioning::{
    analyze_commissioning_capture, render_commissioning_report, CommissioningBlockKind,
    CommissioningBlockReport, CommissioningCheck, CommissioningCheckStatus, CommissioningCriteria,
    CommissioningPointGap, CommissioningReport, CommissioningStationReport, CommissioningVerdict,
};
pub use controller::{parse_controller_frame, parse_controller_payload, ControllerStatus};
pub use dedup::DatagramDeduplicator;
pub use error::{Error, Result};
pub use frame::{build_rdb_datagram, ParseOptions, SnetFrame, SnetHeader};
pub use io::{
    assess_io_comm, parse_io_comm_frame, parse_io_frame, parse_io_payload, IoCommBlock,
    IoCommState, IoDiagnostic, IoKind, IoModule, IoSample, IoScanBlock,
};
pub use project::{
    parse_project_directory, ProjectCatalog, ProjectPoint, ProjectValueType, UnitCatalog,
};
pub use rdb::{
    parse_rdb_frame, parse_rdb_payload, CurrentBlock, CurrentSample, PointAddress, RdbBlock,
    StatusBlock, StatusKind, StatusSample,
};
pub use sf_write::{
    build_control, build_force_refresh, build_value_write, parse_reply, tag_record, SfReply,
    ATTR_CURRENT_VALUE, DEFAULT_CONN_ID, DTYPE_SPBLK, DTYPE_TAG, MAX_WRITE_INDEX, SF_MASTER_PORT,
    SF_SLAVE_PORT,
};

#[derive(Clone, Debug, PartialEq)]
pub enum SnetDataBlock {
    Rdb(RdbBlock),
    Io(IoScanBlock),
    Controller(ControllerStatus),
    IoComm(IoCommBlock),
}

/// Shared dispatch for live receive and offline replay. Unknown Type-1
/// subtypes are ignored, never reinterpreted as RDB or guessed I/O.
pub fn parse_data_frame(
    frame: &SnetFrame<'_>,
    decoder: Option<&dyn BlackBoxDecoder>,
) -> Result<Option<SnetDataBlock>> {
    if frame.header.message_type() == frame::RDB_TYPE {
        return parse_rdb_frame(frame, decoder).map(|b| Some(SnetDataBlock::Rdb(b)));
    }
    if let Some(status) = parse_controller_frame(frame, decoder)? {
        return Ok(Some(SnetDataBlock::Controller(status)));
    }
    if let Some(block) = parse_io_comm_frame(frame, decoder)? {
        return Ok(Some(SnetDataBlock::IoComm(block)));
    }
    parse_io_frame(frame, decoder).map(|b| b.map(SnetDataBlock::Io))
}

/// Local-only field fixtures under the workspace `tests/fixtures/`.
///
/// Real captures stay on the machine that recorded them and are never committed, so
/// every test that needs one skips on a clean checkout (the always-run coverage uses
/// [`synthetic`] frames instead). With `SNET_REQUIRE_FIXTURES` set to anything but
/// empty or `0`, a missing fixture is a failure: run that way where the captures
/// exist, so a moved or renamed file cannot turn the field regressions into silent
/// skips. Test support only; not part of the toolkit's API.
#[doc(hidden)]
pub mod fixtures {
    use std::path::PathBuf;

    /// `<workspace>/tests/fixtures/<relative>`. Resolved from this crate's manifest
    /// directory (`<workspace>/crates/snet-protocol`), so it works from any crate.
    pub fn path(relative: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join(relative)
    }

    /// Whether a `SNET_REQUIRE_FIXTURES` value makes missing fixtures fatal.
    pub fn required(value: Option<&str>) -> bool {
        matches!(value, Some(value) if !value.trim().is_empty() && value.trim() != "0")
    }

    /// The fixture's bytes, or `None` (with a note on stderr) when it is absent and
    /// fixtures are not required. Any other I/O error panics.
    pub fn local(relative: &str) -> Option<Vec<u8>> {
        let path = path(relative);
        match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                assert!(
                    !required(std::env::var("SNET_REQUIRE_FIXTURES").ok().as_deref()),
                    "SNET_REQUIRE_FIXTURES is set but fixture {} is absent",
                    path.display()
                );
                eprintln!(
                    "skipping field fixture assertion: {} is absent",
                    path.display()
                );
                None
            }
            Err(error) => panic!("cannot read fixture {}: {error}", path.display()),
        }
    }

    /// [`local`] for a UTF-8 JSON fixture, parsed.
    pub fn local_json(relative: &str) -> Option<serde_json::Value> {
        local(relative).map(|bytes| {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|error| panic!("fixture {relative} is not JSON: {error}"))
        })
    }

    /// Decode the `datagram_hex` strings the JSON fixtures carry.
    pub fn hex(text: &str) -> Vec<u8> {
        assert_eq!(text.len() % 2, 0, "odd-length hex");
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex digit"))
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::required;

        #[test]
        fn only_a_non_zero_value_makes_fixtures_mandatory() {
            assert!(!required(None));
            assert!(!required(Some("")));
            assert!(!required(Some(" ")));
            assert!(!required(Some("0")));
            assert!(required(Some("1")));
            assert!(required(Some("yes")));
        }
    }
}

/// [`fixtures::local`] for this crate's unit tests.
#[cfg(test)]
pub(crate) fn field_fixture(relative: &str) -> Option<Vec<u8>> {
    fixtures::local(relative)
}
