//! `snet project config`: the project header and station table from `ProjectCfg.cfg`
//! (read-only).

use crate::history::local;
use crate::output::{print_json, print_text_details, print_text_table, OutputFormat};
use anyhow::{Context, Result};
use serde_json::json;
use snet_protocol::decode_project_file;
use snet_protocol::project_config::{snet_mode_names, station_type_names, ProjectConfig};
use std::{collections::HashMap, fs, path::Path};

pub fn show_project_config(
    project: &Path,
    system_dir: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let path = project.join("ProjectCfg.cfg");
    let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let plain = if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
        decode_project_file(&bytes)?
    } else {
        bytes
    };
    let config = ProjectConfig::parse(&plain).with_context(|| path.display().to_string())?;

    let (types, modes): (HashMap<i32, String>, HashMap<u8, String>) = match system_dir {
        Some(dir) => {
            let info = dir.join("Info0.ini");
            let language = dir
                .parent()
                .map(|p| p.join("Language").join("0").join("0.ini"))
                .context("--system-dir has no parent folder")?;
            (
                station_type_names(
                    &fs::read(&info).with_context(|| format!("reading {}", info.display()))?,
                )
                .into_iter()
                .collect(),
                snet_mode_names(
                    &fs::read(&language)
                        .with_context(|| format!("reading {}", language.display()))?,
                )
                .into_iter()
                .collect(),
            )
        }
        None => (HashMap::new(), HashMap::new()),
    };
    let type_name = |code: i32| {
        if code == snet_protocol::project_config::OPERATOR_STATION {
            "operator station".to_owned()
        } else {
            types
                .get(&code)
                .map_or_else(|| format!("control station {code}"), Clone::clone)
        }
    };
    let mode_name = |mode: u8| {
        modes
            .get(&mode)
            .map_or_else(|| mode.to_string(), |name| format!("{mode} {name}"))
    };

    match output {
        OutputFormat::Json => print_json(&json!({
            "config": config,
            "station_types": config.stations.iter().map(|s| type_name(s.station_type)).collect::<Vec<_>>(),
            "snet_modes": config.stations.iter().map(|s| mode_name(s.snet_mode)).collect::<Vec<_>>(),
        })),
        OutputFormat::Text => {
            print_text_details([
                ("name", config.name.clone()),
                ("comment", config.comment.clone()),
                ("project ID", config.project_id_hex.clone()),
                ("created", local(config.created)),
                ("modified", local(config.modified)),
                ("save counter", config.save_counter.to_string()),
                ("saved at path", config.saved_path.clone()),
                (
                    "GPS clock server",
                    config
                        .gps_clock_server
                        .map_or_else(|| "off".to_owned(), |a| format!("SNet address {a}")),
                ),
                (
                    "user accounts",
                    config.user_file_bytes.map_or_else(
                        || "none".to_owned(),
                        |n| format!("{n} bytes (masked; not decoded)"),
                    ),
                ),
            ]);
            print_text_table(
                &[
                    "station",
                    "folder",
                    "name",
                    "type",
                    "SNet addr",
                    "controllers",
                    "SNet mode",
                    "comment",
                ],
                config.stations.iter().map(|s| {
                    vec![
                        s.id.to_string(),
                        s.data_directory.clone(),
                        s.name.clone(),
                        type_name(s.station_type),
                        if s.is_operator() {
                            "-".to_owned()
                        } else {
                            s.snet_address.to_string()
                        },
                        if s.is_operator() {
                            "-".to_owned()
                        } else {
                            s.controllers.to_string()
                        },
                        mode_name(s.snet_mode),
                        s.comment.clone(),
                    ]
                }),
            );
            Ok(())
        }
    }
}
