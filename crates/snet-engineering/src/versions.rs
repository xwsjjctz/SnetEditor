//! Read-only discovery of project copies and observations in a capture.
use serde_json::{json, Value};
use snet_protocol::{
    capture::read_capture, frame::SnetFrame, parse_controller_frame, project_config::ProjectConfig,
    project_files::plain_of,
};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const MAX_DEPTH: usize = 8;
const MAX_DIRS: usize = 10_000;

fn discover(root: &Path) -> Result<(Vec<Value>, Vec<String>, bool), String> {
    if !root.is_dir() {
        return Err(format!("not a directory: {}", root.display()));
    }
    let canonical = root
        .canonicalize()
        .map_err(|e| format!("{}: {e}", root.display()))?;
    let mut pending = vec![(canonical, 0)];
    let mut projects = Vec::new();
    let mut warnings = Vec::new();
    let mut visited = 0;
    let mut truncated = false;
    while let Some((dir, depth)) = pending.pop() {
        if visited == MAX_DIRS {
            truncated = true;
            break;
        }
        visited += 1;
        let cfg = dir.join("ProjectCfg.cfg");
        if cfg.is_file() {
            let parsed = fs::read(&cfg)
                .map_err(|e| e.to_string())
                .and_then(|b| plain_of(&b).map_err(|e| e.to_string()))
                .and_then(|b| ProjectConfig::parse(&b).map_err(|e| e.to_string()));
            match parsed {
                Ok(c) => {
                    let station_versions: Vec<Value> = c.stations.iter().map(|s| {
                        let rdb = dir.join(&s.data_directory).join("rdb");
                        let version = fs::read(rdb.join("base.db")).ok().and_then(|bytes| {
                            let plain = plain_of(&bytes).ok()?;
                            let parsed = snet_protocol::rdb_files::parse_base_db(&plain).ok()?;
                            let header = &parsed.header;
                            let station = u32::from_le_bytes(header[0..4].try_into().ok()?);
                            let project = u64::from_le_bytes(header[12..20].try_into().ok()?);
                            if station != s.id as u32 || project != c.project_id { return None; }
                            Some(snet_protocol::rdb_files::base_header_version(header))
                        });
                        let curinfo_modified = fs::metadata(rdb.join("curinfo.db")).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs());
                        json!({"station":s.id, "directory":s.data_directory, "rdb_version":version, "curinfo_modified_unix":curinfo_modified})
                    }).collect();
                    projects.push(json!({"path": dir.to_string_lossy(), "project_id": c.project_id_hex, "name": c.name, "save_counter": c.save_counter, "modified": c.modified, "saved_path": c.saved_path, "stations": c.stations, "station_versions":station_versions}));
                }
                Err(e) => warnings.push(format!("{}: {e}", cfg.display())),
            }
            // A project is a discovery leaf; its internal files are not other projects.
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(v) => v,
            Err(e) => {
                warnings.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        let mut children = Vec::<PathBuf>::new();
        for entry in entries {
            match entry {
                Ok(entry) => match entry.file_type() {
                    Ok(t) if t.is_dir() && !t.is_symlink() => children.push(entry.path()),
                    Err(e) => warnings.push(format!("{}: {e}", entry.path().display())),
                    _ => (),
                },
                Err(e) => warnings.push(format!("{}: {e}", dir.display())),
            }
        }
        children.sort();
        if depth == MAX_DEPTH {
            if !children.is_empty() {
                truncated = true;
            }
        } else {
            pending.extend(children.into_iter().rev().map(|p| (p, depth + 1)));
        }
    }
    projects.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok((projects, warnings, truncated))
}

pub fn versions(root: &Path) -> Result<Value, String> {
    let (projects, warnings, truncated) = discover(root)?;
    Ok(
        json!({"root": root.to_string_lossy(), "projects": projects, "warnings": warnings, "truncated": truncated}),
    )
}

pub fn current(root: &Path) -> Result<Value, String> {
    current_with_list(root, None)
}

fn normalized_path(path: &str) -> String {
    let replaced = path.replace('/', "\\");
    replaced
        .strip_prefix("\\\\?\\")
        .unwrap_or(&replaced)
        .trim_end_matches('\\')
        .to_lowercase()
}

fn list_contains(text: &str, path: &str) -> bool {
    let text = normalized_path(text);
    let path = normalized_path(path);
    if path.is_empty() {
        return false;
    }
    text.match_indices(&path).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + path.len()..].chars().next();
        let delimiter = |c: char| {
            c == '\0' || c.is_control() || matches!(c, '"' | '\'' | '|' | ';' | ',' | '\t')
        };
        before.is_none_or(delimiter) && after.is_none_or(delimiter)
    })
}

fn list_matches(bytes: &[u8], path: &str) -> bool {
    let ascii = String::from_utf8_lossy(bytes);
    if list_contains(&ascii, path) {
        return true;
    }
    (0..=1).any(|offset| {
        let units: Vec<u16> = bytes[offset.min(bytes.len())..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        list_contains(&String::from_utf16_lossy(&units), path)
    })
}

fn candidate_lists() -> Vec<PathBuf> {
    let Some(system) = std::env::var_os("SNET_UWIN_SYSTEM") else {
        return Vec::new();
    };
    let system = PathBuf::from(system);
    let Some(parent) = system.parent() else {
        return Vec::new();
    };
    vec![
        parent.join("Setting/ProjectList.dat"),
        parent.join("System/ProjectList.dat"),
        parent.join("ProjectList.dat"),
        parent.parent().unwrap_or(parent).join("ProjectList.dat"),
    ]
}

pub fn current_with_list(root: &Path, list: Option<&Path>) -> Result<Value, String> {
    let (projects, warnings, truncated) = discover(root)?;
    let latest = projects.iter().filter_map(|p| p["modified"].as_i64()).max();
    let latest_paths: Vec<_> = projects
        .iter()
        .filter(|p| latest.is_some() && p["modified"].as_i64() == latest)
        .map(|p| p["path"].clone())
        .collect();
    let recent_activity = projects.iter().flat_map(|p| p["station_versions"].as_array().into_iter().flatten().filter_map(move |s| s["curinfo_modified_unix"].as_u64().map(|t| json!({"path":p["path"],"station":s["station"],"curinfo_modified_unix":t})))).collect::<Vec<_>>();
    let lists = if let Some(path) = list {
        vec![path.to_path_buf()]
    } else {
        candidate_lists()
            .into_iter()
            .filter(|p| p.is_file())
            .collect()
    };
    let mut list_warnings = Vec::new();
    let mut matched = BTreeSet::<usize>::new();
    for path in &lists {
        match fs::read(path) {
            Ok(bytes) => {
                for (i, p) in projects.iter().enumerate() {
                    if p["path"].as_str().is_some_and(|s| list_matches(&bytes, s)) {
                        matched.insert(i);
                    }
                }
            }
            Err(e) => list_warnings.push(format!("{}: {e}", path.display())),
        }
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_secs())
        .unwrap_or(0);
    let fresh: BTreeSet<usize> = projects
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            p["station_versions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s["curinfo_modified_unix"].as_u64())
                .any(|t| t <= now && now - t <= 300)
                .then_some(i)
        })
        .collect();
    let selected = if !truncated
        && list_warnings.is_empty()
        && matched.len() == 1
        && fresh.len() == 1
        && matched == fresh
    {
        matched.iter().next().copied()
    } else {
        None
    };
    let selected_project = selected.map(|i| projects[i].clone());
    let list_matches: Vec<_> = matched
        .iter()
        .map(|i| projects[*i]["path"].clone())
        .collect();
    Ok(
        json!({"projects": projects, "current": selected_project, "confidence": if selected.is_some() {"medium"} else {"unknown"}, "reason": if selected.is_some() {"One listed project also has the only cache modified in the last 300 seconds; this is evidence of activity, not proof of controller state."} else {"No unique agreement between project list and recent cache activity; running project is unknown."}, "project_lists": lists, "list_matches": list_matches, "list_warnings":list_warnings, "activity_window_seconds":300, "recently_edited_candidates": latest_paths, "recently_edited_basis": "maximum ProjectCfg modified timestamp; timestamps may be copied or inaccurate", "runtime_cache_activity":recent_activity, "runtime_cache_activity_basis":"curinfo.db filesystem modification time is supporting evidence only; copying or other programs can change it", "running": null, "warnings": warnings, "truncated": truncated}),
    )
}

pub fn match_capture(root: &Path, capture: &Path) -> Result<Value, String> {
    let (projects, warnings, truncated) = discover(root)?;
    let records = read_capture(capture).map_err(|e| e.to_string())?;
    let mut observed =
        BTreeMap::<(String, u8, u8, u64, u32, u32, u32, u32), (i64, i64, u64)>::new();
    let mut invalid = 0u64;
    let mut status_errors = 0u64;
    let mut frame_ids = BTreeSet::new();
    for record in records {
        let frame = match SnetFrame::parse(&record.datagram) {
            Ok(f) => f,
            Err(_) => {
                invalid += 1;
                continue;
            }
        };
        if let Some(id) = frame.project_id() {
            frame_ids.insert(format!("0x{id:016X}"));
        }
        match parse_controller_frame(&frame, Some(&snet_protocol::PureRustBlackBox)) {
            Ok(Some(s)) => {
                let key = (
                    record.sender.to_string(),
                    s.station,
                    s.snet_address,
                    s.project_id,
                    s.rdb_version,
                    s.apu_version,
                    s.program_version,
                    s.io_version,
                );
                let entry = observed.entry(key).or_insert((
                    record.observed_millis,
                    record.observed_millis,
                    0,
                ));
                entry.0 = entry.0.min(record.observed_millis);
                entry.1 = entry.1.max(record.observed_millis);
                entry.2 += 1;
            }
            Ok(None) => (),
            Err(_) => status_errors += 1,
        }
    }
    let controllers: Vec<Value> = observed.into_iter().map(|((sender, station, address, id, rdb, apu, program, io), (first,last,count))| {
        let id_hex = format!("0x{id:016X}");
        let comparisons: Vec<Value> = projects.iter().map(|p| {
            let matches = p["project_id"].as_str() == Some(id_hex.as_str());
            let local = p["station_versions"].as_array().and_then(|ss| ss.iter().find(|s| s["station"].as_i64() == Some(i64::from(station)))).and_then(|s| s["rdb_version"].as_u64());
            let rdb_match = match local { Some(v) if v == u64::from(rdb) => "equal", Some(_) => "different", None => "unknown" };
            json!({"path":p["path"], "project_id":if matches {"match"} else {"different"}, "rdb_version":rdb_match, "project_rdb_version":local, "other_versions":"unknown", "reason":"equal counters and project ID do not prove identical content"})
        }).collect();
        json!({"sender":sender,"station":station,"snet_address":address,"project_id":id_hex,"rdb_version":rdb,"apu_version":apu,"program_version":program,"io_version":io,"first_observed_millis":first,"last_observed_millis":last,"records":count,"comparisons":comparisons})
    }).collect();
    Ok(
        json!({"projects":projects,"controllers":controllers,"frame_project_ids":frame_ids,"invalid_frames":invalid,"status_parse_errors":status_errors,"warnings":warnings,"truncated":truncated}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::{
        capture::{write_capture, CaptureRecord},
        project_files::{ProjectCfgFile, StationRecord},
        synthetic::{controller_status_datagram, demo_controller_specs, DEMO_PROJECT_ID},
    };
    use std::{
        net::{Ipv4Addr, SocketAddrV4},
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn project_copies_and_controller_observations_are_kept_distinct() {
        let temp = std::env::temp_dir().join(format!(
            "snet-versions-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (name, id, modified, rdb_version) in [
            ("a", DEMO_PROJECT_ID, 100, 80u32),
            ("b", DEMO_PROJECT_ID, 200, 81u32),
            ("c", 123, 150, 80u32),
        ] {
            let path = temp.join(name);
            fs::create_dir_all(path.join("Data01/rdb")).unwrap();
            let mut cfg = ProjectCfgFile::new_project(name, "", 0, id, modified, "").unwrap();
            cfg.set_station(&StationRecord::new(0, 100, "CS01", "", 2, 2).unwrap())
                .unwrap();
            fs::write(path.join("ProjectCfg.cfg"), cfg.to_bytes()).unwrap();
            let mut base = vec![0u8; 76];
            base[4..8].copy_from_slice(&rdb_version.to_le_bytes());
            base[12..20].copy_from_slice(&id.to_le_bytes());
            let base = if name == "a" {
                snet_protocol::project_files::new_container(
                    &base,
                    &mut snet_protocol::project_files::SeededRandom(7),
                )
                .unwrap()
            } else {
                base
            };
            fs::write(path.join("Data01/rdb/base.db"), base).unwrap();
            fs::write(path.join("Data01/rdb/curinfo.db"), [0u8; 76]).unwrap();
        }
        let capture = temp.join("demo.snetcap");
        let records: Vec<_> = demo_controller_specs()
            .iter()
            .enumerate()
            .map(|(i, spec)| CaptureRecord {
                observed_millis: i as i64,
                sender: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1000 + i as u16),
                datagram: if i == 0 {
                    snet_protocol::synthetic::blackbox_wrap(
                        &controller_status_datagram(0, spec),
                        snet_protocol::WireAlgorithm::Aes128,
                    )
                    .unwrap()
                } else {
                    controller_status_datagram(0, spec)
                },
            })
            .collect();
        write_capture(&capture, &records).unwrap();
        let report = match_capture(&temp, &capture).unwrap();
        assert_eq!(report["controllers"].as_array().unwrap().len(), 2);
        let comparisons = report["controllers"][0]["comparisons"].as_array().unwrap();
        assert_eq!(comparisons[0]["project_id"], "match");
        assert_eq!(comparisons[0]["rdb_version"], "equal");
        assert_eq!(comparisons[1]["rdb_version"], "different");
        assert_eq!(comparisons[2]["project_id"], "different");
        let current = current(&temp).unwrap();
        assert!(current["current"].is_null());
        assert_eq!(
            current["recently_edited_candidates"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            current["runtime_cache_activity"].as_array().unwrap().len(),
            3
        );
        fs::remove_file(temp.join("b/Data01/rdb/curinfo.db")).unwrap();
        fs::remove_file(temp.join("c/Data01/rdb/curinfo.db")).unwrap();
        let list = temp.join("ProjectList.dat");
        let path_a = temp.join("a").to_string_lossy().into_owned();
        let utf16: Vec<u8> = path_a
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        fs::write(&list, utf16).unwrap();
        let selected = current_with_list(&temp, Some(&list)).unwrap();
        assert_eq!(selected["confidence"], "medium");
        assert_eq!(selected["current"]["name"], "a");
        fs::write(&list, format!("{}\0{}\0", path_a, temp.join("b").display())).unwrap();
        assert!(current_with_list(&temp, Some(&list)).unwrap()["current"].is_null());
        fs::write(&list, format!("{}suffix\0", path_a)).unwrap();
        assert!(current_with_list(&temp, Some(&list)).unwrap()["current"].is_null());
        fs::remove_dir_all(temp).unwrap();
    }
}
