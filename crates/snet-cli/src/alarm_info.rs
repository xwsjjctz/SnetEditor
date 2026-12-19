//! `snet project alarms`: the record points' alarm configuration (`DataNN/rdb/alarm.db`),
//! read-only.

use crate::output::{print_json, print_text_details, print_text_table, OutputFormat};
use anyhow::{bail, Context, Result};
use serde_json::json;
use snet_protocol::alarm_config::{read_alarm_db, AlarmSettings, AnalogAlarm};
use snet_protocol::{parse_project_directory, ProjectPoint, ProjectValueType};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

/// `DataNN` folder holding `rdb/alarm.db`: the requested one, else `Data01`, else the first.
fn locate(project: &Path, wanted: Option<&str>) -> Result<(String, PathBuf)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(project).with_context(|| format!("reading {}", project.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path().join("rdb").join("alarm.db");
        if name.starts_with("Data") && path.is_file() {
            found.push((name, path));
        }
    }
    found.sort();
    if let Some(wanted) = wanted {
        return found
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
            .with_context(|| format!("{wanted}/rdb/alarm.db not found in {}", project.display()));
    }
    if let Some(at) = found.iter().position(|(name, _)| name == "Data01") {
        return Ok(found.swap_remove(at));
    }
    match found.into_iter().next() {
        Some(first) => Ok(first),
        None => bail!("no DataNN/rdb/alarm.db in {}", project.display()),
    }
}

fn limits_text(analog: &AnalogAlarm) -> String {
    let mut parts = Vec::new();
    for (name, value) in [
        ("HH", analog.high_high),
        ("H", analog.high),
        ("L", analog.low),
        ("LL", analog.low_low),
        ("变差", analog.deviation),
    ] {
        if let Some(value) = value {
            parts.push(format!("{name} {value}"));
        }
    }
    if parts.is_empty() {
        return "（没有使能的限值）".into();
    }
    parts.push(format!("死区 {}", analog.deadband));
    parts.join(", ")
}

pub fn show_alarms(
    project: &Path,
    data_directory: Option<&str>,
    output: OutputFormat,
) -> Result<()> {
    let (folder, path) = locate(project, data_directory)?;
    let db = read_alarm_db(&path)?;
    let points: HashMap<u16, ProjectPoint> = match parse_project_directory(project, None) {
        Ok(catalog) => catalog
            .points
            .into_iter()
            .map(|point| (point.packed_index, point))
            .collect(),
        Err(error) => {
            eprintln!("warning: point table unavailable ({error}); showing point numbers only");
            HashMap::new()
        }
    };
    let mut rows = Vec::new();
    let mut unordered = Vec::new();
    for record in db.records.iter().filter(|r| !r.system) {
        let point = points.get(&record.index);
        let value_type = point.map_or(ProjectValueType::Float32, |p| p.value_type);
        let (kind, detail) = match record.settings(value_type) {
            AlarmSettings::Switch(Some(kind)) => ("开关量", kind.name_zh().to_owned()),
            AlarmSettings::Switch(None) => ("开关量", "（未选报警类型）".to_owned()),
            AlarmSettings::Analog(analog) => {
                if !analog.limits_ordered() {
                    unordered.push(
                        point.map_or_else(|| format!("点#{}", record.index), |p| p.tag.clone()),
                    );
                }
                ("模拟量", limits_text(&analog))
            }
            AlarmSettings::Other => ("其它", format!("掩码 0x{:04X}", record.mask)),
        };
        rows.push(json!({
            "index": record.index,
            "tag": point.map(|p| p.tag.clone()),
            "comment": point.and_then(|p| p.comment.clone()),
            "kind": kind,
            "level": record.level().name_zh(),
            "alarm": detail,
            "tool_default": record.is_tool_default(),
            "record": record,
        }));
    }
    let system = db.records.iter().filter(|r| r.system).count();
    match output {
        OutputFormat::Json => print_json(&json!({
            "data_directory": folder,
            "header": db.header,
            "points": rows,
            "system_records": system,
            "limits_out_of_order": unordered,
        })),
        OutputFormat::Text => {
            let mut by_kind: std::collections::BTreeMap<String, usize> = Default::default();
            for row in &rows {
                *by_kind
                    .entry(format!(
                        "{} {} {}",
                        row["kind"].as_str().unwrap_or(""),
                        row["alarm"].as_str().unwrap_or(""),
                        row["level"].as_str().unwrap_or("")
                    ))
                    .or_default() += 1;
            }
            print_text_details([
                ("file", format!("{folder}/rdb/alarm.db")),
                ("project ID", format!("0x{:016X}", db.header.project_id)),
                ("points with alarms", rows.len().to_string()),
                ("system-attribute records", system.to_string()),
                (
                    "summary",
                    by_kind
                        .iter()
                        .map(|(k, n)| format!("{k} ×{n}"))
                        .collect::<Vec<_>>()
                        .join("; "),
                ),
            ]);
            print_text_table(
                &["tag", "comment", "kind", "level", "alarm"],
                rows.iter().map(|row| {
                    vec![
                        row["tag"]
                            .as_str()
                            .map_or_else(|| format!("点#{}", row["index"]), str::to_owned),
                        row["comment"].as_str().unwrap_or("").to_owned(),
                        row["kind"].as_str().unwrap_or("").to_owned(),
                        row["level"].as_str().unwrap_or("").to_owned(),
                        row["alarm"].as_str().unwrap_or("").to_owned(),
                    ]
                }),
            );
            if !unordered.is_empty() {
                println!(
                    "warning: enabled limits not in LL < L < H < HH order: {}",
                    unordered.join(", ")
                );
            }
            Ok(())
        }
    }
}
