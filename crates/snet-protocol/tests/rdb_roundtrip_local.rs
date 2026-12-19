//! Round trip of every rdb file of real local projects: parse, serialize, compare the plaintext.
//!
//! Ignored by default (needs real projects, which are never committed). Run with
//! `SNET_RDB_PROJECTS` set to project directories separated by `;`:
//!
//! ```powershell
//! $env:SNET_RDB_PROJECTS = "C:\...\CS01;C:\...\CS02"
//! cargo test -p snet-protocol --test rdb_roundtrip_local -- --ignored --nocapture
//! ```
//!
//! Read-only: nothing is written, only compared in memory.
use snet_protocol::rdb_files::{verify_rdb_roundtrip, CrcState};
use std::path::PathBuf;

#[test]
#[ignore = "needs real local projects: set SNET_RDB_PROJECTS"]
fn every_rdb_file_of_the_local_projects_round_trips() {
    let Ok(list) = std::env::var("SNET_RDB_PROJECTS") else {
        eprintln!("SNET_RDB_PROJECTS is not set; nothing to check");
        return;
    };
    let mut files = 0;
    for project in list.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let project = PathBuf::from(project);
        let mut stations = 0;
        for entry in std::fs::read_dir(&project).expect("project directory") {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let rdb = entry.path().join("rdb");
            if !name.starts_with("Data") || !rdb.is_dir() {
                continue;
            }
            stations += 1;
            for file in verify_rdb_roundtrip(&rdb).expect("parse rdb directory") {
                println!(
                    "{}/{name}/{}: {} bytes, identical={}, crc={:?}",
                    project.file_name().unwrap().to_string_lossy(),
                    file.name,
                    file.plain_len,
                    file.identical,
                    file.crc
                );
                assert!(
                    file.identical,
                    "{name}/{} differs after parse + serialize at byte {:?}",
                    file.name, file.first_difference
                );
                assert!(
                    matches!(file.crc, CrcState::Matches | CrcState::NotApplicable),
                    "{name}/{}: checksum side file {:?}",
                    file.name,
                    file.crc
                );
                files += 1;
            }
        }
        assert!(stations > 0, "{} has no DataNN/rdb", project.display());
    }
    assert!(files > 0, "no rdb files found");
}
