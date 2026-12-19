//! Local-only validation of the alarm parsers against real project directories.
//!
//! Ignored by default. Point `SNET_ALARM_PROJECTS` at one or more project directories
//! (separated by the platform path separator) and, optionally, `SNET_ALARM_AM_FILES` at
//! `AM_<n>.dat` files, then run:
//!
//! ```text
//! cargo test -p snet-protocol --test alarm_local_projects -- --ignored --nocapture
//! ```
//!
//! Prints counts only (no tags, no paths beyond what you passed in) and fails on any record
//! that does not fit the documented layout.

use snet_protocol::alarm_config::{
    parse_alarm_db, value_type_from_base_flags, AlarmLevel, AlarmSettings,
};
use snet_protocol::alarm_events::parse_am_file;
use snet_protocol::project::ProjectValueType;
use std::collections::BTreeMap;
use std::path::PathBuf;

const BASE_HEADER: usize = 76;
const BASE_RECORD: usize = 52;

fn paths_from_env(name: &str) -> Vec<PathBuf> {
    std::env::var_os(name)
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

#[test]
#[ignore = "needs SNET_ALARM_PROJECTS"]
fn alarm_db_of_local_projects_fits_the_layout() {
    let projects = paths_from_env("SNET_ALARM_PROJECTS");
    if projects.is_empty() {
        eprintln!("SNET_ALARM_PROJECTS not set; nothing to validate");
        return;
    }
    let mut files = 0;
    let mut records = 0;
    let mut tool_default = 0;
    let mut by_type: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_level: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_mask: BTreeMap<String, usize> = BTreeMap::new();
    let mut misfits: Vec<String> = Vec::new();

    for project in projects {
        let Ok(entries) = std::fs::read_dir(&project) else {
            eprintln!("cannot read {}", project.display());
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("Data") {
                continue;
            }
            let rdb = entry.path().join("rdb");
            let Ok(alarm_bytes) = std::fs::read(rdb.join("alarm.db")) else {
                continue;
            };
            files += 1;
            let alarm = match parse_alarm_db(&alarm_bytes) {
                Ok(alarm) => alarm,
                Err(error) => {
                    misfits.push(format!("{name}: {error:#}"));
                    continue;
                }
            };
            // base.db gives the value type of each point; absent for Data63-style folders.
            let base: BTreeMap<u16, u16> = std::fs::read(rdb.join("base.db"))
                .map(|bytes| {
                    bytes[BASE_HEADER.min(bytes.len())..]
                        .chunks_exact(BASE_RECORD)
                        .map(|r| {
                            (
                                u16::from_le_bytes([r[0], r[1]]),
                                u16::from_le_bytes([r[2], r[3]]),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            for record in &alarm.records {
                records += 1;
                if record.is_tool_default() {
                    tool_default += 1;
                }
                *by_level
                    .entry(
                        AlarmLevel::from_code(record.level_word as u8)
                            .name_zh()
                            .to_owned(),
                    )
                    .or_default() += 1;
                *by_mask.entry(format!("{:#06x}", record.mask)).or_default() += 1;
                if record.reserved_02 != 0
                    || record.reserved_08 != 0
                    || record.reserved_0a != 0
                    || record.reserved_24 != 0
                    || record.level_word > 3
                {
                    misfits.push(format!(
                        "{name}: record {:#06x} has non-zero reserved or level bits",
                        record.index
                    ));
                }
                if record.system || base.is_empty() {
                    *by_type
                        .entry("(no base.db / system)".to_owned())
                        .or_default() += 1;
                    continue;
                }
                let Some(flags) = base.get(&record.index) else {
                    misfits.push(format!(
                        "{name}: alarm record {:#06x} has no base.db point",
                        record.index
                    ));
                    continue;
                };
                let value_type = value_type_from_base_flags(*flags);
                *by_type.entry(format!("{value_type:?}")).or_default() += 1;
                match record.settings(value_type) {
                    AlarmSettings::Analog(analog) => {
                        if !analog.limits_ordered() {
                            misfits.push(format!(
                                "{name}: analog record {:#06x} limits not ordered",
                                record.index
                            ));
                        }
                    }
                    AlarmSettings::Switch(_) => {}
                    AlarmSettings::Other => {
                        if value_type != ProjectValueType::Unknown {
                            misfits.push(format!("{name}: unexpected type {value_type:?}"));
                        }
                    }
                }
            }
        }
    }
    println!("alarm.db files {files}, records {records}, tool-default records {tool_default}");
    println!("by value type {by_type:?}");
    println!("by level {by_level:?}");
    println!("by mask {by_mask:?}");
    println!("misfits {}: {misfits:#?}", misfits.len());
    assert!(misfits.is_empty(), "records that do not fit the layout");
}

#[test]
#[ignore = "needs SNET_ALARM_AM_FILES"]
fn am_files_of_local_projects_fit_the_layout() {
    let files = paths_from_env("SNET_ALARM_AM_FILES");
    if files.is_empty() {
        eprintln!("SNET_ALARM_AM_FILES not set; nothing to validate");
        return;
    }
    for path in files {
        let bytes = std::fs::read(&path).expect("read AM file");
        let records = parse_am_file(bytes).expect("AM file parses");
        let mut kinds: BTreeMap<u8, usize> = BTreeMap::new();
        let mut levels: BTreeMap<u8, usize> = BTreeMap::new();
        let mut nonempty_steps = 0;
        let mut unknown_kind = 0;
        for record in &records {
            *kinds.entry(record.kind_code).or_default() += 1;
            *levels.entry(record.level).or_default() += 1;
            nonempty_steps += record.steps.iter().filter(|s| !s.is_empty()).count();
            if record.kind().is_none() {
                unknown_kind += 1;
            }
        }
        println!(
            "AM file: {} records, kinds {kinds:?}, levels {levels:?}, non-empty follow-up steps {nonempty_steps}, unknown kind {unknown_kind}",
            records.len()
        );
        assert_eq!(unknown_kind, 0);
    }
}
