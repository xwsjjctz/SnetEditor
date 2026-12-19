use serde_json::{json, Value};
use snet_protocol::{
    parse_data_frame, read_capture, IoKind, PureRustBlackBox, SnetDataBlock, SnetFrame,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Default)]
struct Group {
    first: i64,
    last: i64,
    records: usize,
    counts: BTreeMap<String, usize>,
    types: BTreeMap<String, usize>,
    first_status: Option<Value>,
    last_status: Option<Value>,
    version_changes: usize,
    role_changes: usize,
    status_changes: Vec<Value>,
    io: BTreeSet<(u8, u8)>,
    rdb: BTreeSet<(String, u8, u8)>,
}

pub fn summary(path: &Path) -> Result<Value, String> {
    let mut records = read_capture(path)
        .map_err(|e| e.to_string().replace(&*path.to_string_lossy(), "<capture>"))?;
    records.sort_by_key(|r| r.observed_millis);
    let mut groups = BTreeMap::<(String, u8, Option<u64>, Option<(u8, u64)>), Group>::new();
    let mut errors = BTreeMap::<String, usize>::new();
    for r in &records {
        let frame = match SnetFrame::parse(&r.datagram) {
            Ok(f) => f,
            Err(e) => {
                *errors.entry(e.to_string()).or_default() += 1;
                continue;
            }
        };
        let decoded = parse_data_frame(&frame, Some(&PureRustBlackBox));
        // Special frame markers do not carry a project ID. Keep the status
        // identity separate and never compare alternating controllers.
        let controller = match &decoded {
            Ok(Some(SnetDataBlock::Controller(c))) => Some((c.snet_address, c.project_id)),
            _ => None,
        };
        let g = groups
            .entry((
                r.sender.to_string(),
                frame.header.station,
                frame.project_id(),
                controller,
            ))
            .or_default();
        if g.records == 0 {
            g.first = r.observed_millis;
        }
        g.last = r.observed_millis;
        g.records += 1;
        *g.types
            .entry(format!(
                "{}:{}:{}",
                frame.header.message_type(),
                frame.header.subtype1,
                frame.header.subtype2
            ))
            .or_default() += 1;
        let kind = match decoded {
            Ok(Some(SnetDataBlock::Rdb(b))) => {
                let (kind, group, chunk) = match b {
                    snet_protocol::RdbBlock::Current(b) => ("current", b.group, b.chunk),
                    snet_protocol::RdbBlock::Status(b) => (
                        match b.kind {
                            snet_protocol::StatusKind::Alarm => "alarm",
                            snet_protocol::StatusKind::Quality => "quality",
                        },
                        b.group,
                        b.chunk,
                    ),
                };
                g.rdb.insert((kind.into(), group, chunk));
                kind
            }
            Ok(Some(SnetDataBlock::Io(b))) => {
                for m in b.modules {
                    g.io.insert((b.station, m.module_index));
                }
                "io"
            }
            Ok(Some(SnetDataBlock::Controller(c))) => {
                let state = json!({"observed_ms":r.observed_millis,"snet_address":c.snet_address,"project_id":format!("0x{:016X}",c.project_id),"hardware_code":c.hardware_code,"rdb_version":c.rdb_version,"apu_version":c.apu_version,"program_version":c.program_version,"io_version":c.io_version,"main_run":c.main_run,"run_flags":c.run_flags});
                if let Some(prev) = &g.last_status {
                    let version_changed = [
                        "rdb_version",
                        "apu_version",
                        "program_version",
                        "io_version",
                    ]
                    .iter()
                    .any(|k| prev[*k] != state[*k]);
                    let role_changed = prev["main_run"] != state["main_run"];
                    g.version_changes += usize::from(version_changed);
                    g.role_changes += usize::from(role_changed);
                    if (version_changed || role_changed) && g.status_changes.len() < 250 {
                        g.status_changes.push(state.clone());
                    }
                } else {
                    g.first_status = Some(state.clone());
                }
                g.last_status = Some(state);
                "controller"
            }
            Ok(_) => "other",
            Err(e) => {
                *errors.entry(e.to_string()).or_default() += 1;
                "errors"
            }
        };
        *g.counts.entry(kind.into()).or_default() += 1;
    }
    let sources: Vec<_> = groups.into_iter().map(|((sender,station,project,controller),g)| json!({
        "sender":sender,"station":station,"project_id":project.map(|id|format!("0x{id:016X}")),
        "controller_project_id":controller.map(|(_,id)|format!("0x{id:016X}")),
        "snet_address":controller.map(|(address,_)|address),
        "identity_status":if project.is_some() {"frame_project_id"} else if controller.is_some() {"controller_status"} else {"unconfirmed"},
        "records":g.records,"first_ms":g.first,"last_ms":g.last,"counts":g.counts,"message_types":g.types,
        "first_controller_status":g.first_status,"last_controller_status":g.last_status,
        "version_changes":g.version_changes,"main_run_changes":g.role_changes,"first_250_changes":g.status_changes,
        "role_note":"main_run is reported by the controller status; it does not establish redundancy pairing",
        "io_module_coverage":g.io,"rdb_coverage":g.rdb
    })).collect();
    Ok(
        json!({"records":records.len(),"first_ms":records.first().map(|r|r.observed_millis),"last_ms":records.last().map(|r|r.observed_millis),"time_unit":"unix milliseconds","sources":sources,"errors":errors}),
    )
}
pub fn channels(
    path: &Path,
    station: u8,
    selected: &[(u8, u8)],
    from_ms: i64,
    to_ms: i64,
) -> Result<Value, String> {
    if from_ms > to_ms {
        return Err("from_ms must not exceed to_ms".into());
    }
    let mut records = read_capture(path)
        .map_err(|e| e.to_string().replace(&*path.to_string_lossy(), "<capture>"))?;
    records.sort_by_key(|r| r.observed_millis);
    let mut samples = BTreeMap::<(String, Option<u64>, u8, u8), Vec<Value>>::new();
    let mut errors = 0usize;
    for r in &records {
        let Ok(f) = SnetFrame::parse(&r.datagram) else {
            continue;
        };
        if f.header.station != station {
            continue;
        }
        match snet_protocol::parse_io_frame(&f, Some(&PureRustBlackBox)) {
            Ok(Some(b)) => {
                for m in b.modules {
                    for s in m.samples {
                        let key = (m.module_index, s.channel);
                        if selected.contains(&key)
                            && matches!(s.kind, IoKind::Di | IoKind::Do)
                            && r.observed_millis <= to_ms
                        {
                            samples.entry((r.sender.to_string(), f.project_id(), key.0, key.1)).or_default().push(json!({"observed_ms":r.observed_millis,"value":s.value,"decoded_value":s.decoded_value,"diagnostic":s.diagnostic,"kind":s.kind,"status_raw":s.status_raw}));
                        }
                    }
                }
            }
            Err(_) => errors += 1,
            _ => {}
        }
    }
    let mut out = Vec::new();
    for ((sender, project, module, channel), all) in samples {
        let before = all
            .iter()
            .filter(|v| v["observed_ms"].as_i64().unwrap() < from_ms)
            .last()
            .cloned();
        let within: Vec<_> = all
            .iter()
            .filter(|v| v["observed_ms"].as_i64().unwrap() >= from_ms)
            .cloned()
            .collect();
        let first = within.first().cloned();
        let last = within.last().cloned();
        let mut changes = Vec::new();
        let mut previous = before.clone();
        for v in &within {
            if previous
                .as_ref()
                .map(|p| (&p["value"], &p["diagnostic"], &p["kind"]))
                != Some((&v["value"], &v["diagnostic"], &v["kind"]))
            {
                changes.push(v.clone());
            }
            previous = Some(v.clone());
        }
        let times: Vec<i64> = within
            .iter()
            .filter_map(|v| v["observed_ms"].as_i64())
            .collect();
        let max_gap_ms = times.windows(2).map(|w| w[1].saturating_sub(w[0])).max();
        let changes_total = changes.len();
        changes.truncate(10000);
        out.push(json!({"sender":sender,"project_id":project.map(|id| format!("0x{id:016X}")),"identity_status":if project.is_some() { "frame_project_id" } else { "unconfirmed" },"module_index":module,"channel":channel,"before_range":before,"first_observation":first,"last_observation":last,"changes":changes,"changes_total":changes_total,"changes_truncated":changes_total > 10000,"observations":within.len(),"window_has_observations":!within.is_empty(),"leading_unobserved_ms":times.first().map(|t|t.saturating_sub(from_ms)),"trailing_unobserved_ms":times.last().map(|t|to_ms.saturating_sub(*t)),"max_inter_observation_gap_ms":max_gap_ms}));
    }
    let missing: Vec<_> = selected
        .iter()
        .filter(|(m, c)| {
            !out.iter().any(|v| {
                v["module_index"] == *m
                    && v["channel"] == *c
                    && v["window_has_observations"] == true
            })
        })
        .map(|(m, c)| json!({"module_index":m,"channel":c}))
        .collect();
    Ok(
        json!({"missing_in_window":missing,"station":station,"requested_from_ms":from_ms,"requested_to_ms":to_ms,"time_unit":"unix milliseconds","value_unit":"digital state (0 or 1)","decode_errors":errors,"channels":out}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::{
        synthetic::{io_scan_datagram, ModuleSpec},
        write_capture, CaptureRecord,
    };
    #[test]
    fn detects_controller_version_and_role_changes_in_time_order() {
        use snet_protocol::synthetic::{controller_status_datagram, demo_controller_specs};
        let path = std::env::temp_dir().join(format!("snet-roles-{}.snetcap", std::process::id()));
        let [mut spec, other] = demo_controller_specs();
        let mut record = |observed_millis, flags| {
            spec.run_flags = flags;
            spec.apu_version = observed_millis as u32;
            CaptureRecord {
                observed_millis,
                sender: "192.0.2.3:1".parse().unwrap(),
                datagram: controller_status_datagram(0, &spec),
            }
        };
        let flags = demo_controller_specs()[0].run_flags;
        write_capture(&path, &[record(200, other.run_flags), record(100, flags)]).unwrap();
        let report = summary(&path).unwrap();
        let source = &report["sources"][0];
        assert_eq!(source["main_run_changes"], 1);
        assert_eq!(source["version_changes"], 1);
        assert_eq!(source["first_controller_status"]["main_run"], true);
        assert_eq!(source["last_controller_status"]["apu_version"], 200);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn controller_changes_require_the_same_address_and_status_project() {
        use snet_protocol::synthetic::{controller_status_datagram, demo_controller_specs};
        let path = std::env::temp_dir().join(format!("{}.snetcap", uuid::Uuid::new_v4()));
        let mut spec = demo_controller_specs()[0].clone();
        let records = [(1, 7), (2, 7), (1, 8)]
            .into_iter()
            .enumerate()
            .map(|(i, (address, id))| {
                spec.snet_address = address;
                spec.project_id = id;
                spec.apu_version = i as u32;
                CaptureRecord {
                    observed_millis: i as i64,
                    sender: "192.0.2.3:1".parse().unwrap(),
                    datagram: controller_status_datagram(0, &spec),
                }
            })
            .collect::<Vec<_>>();
        write_capture(&path, &records).unwrap();
        let report = summary(&path).unwrap();
        let sources = report["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 3);
        assert!(sources.iter().all(|s| s["version_changes"] == 0));
        assert_eq!(sources[0]["controller_project_id"], "0x0000000000000007");
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn observations_separate_sources_and_report_gaps() {
        let path =
            std::env::temp_dir().join(format!("snet-observations-{}.snetcap", std::process::id()));
        let mk = |time, sender: &str, value| CaptureRecord {
            observed_millis: time,
            sender: sender.parse().unwrap(),
            datagram: io_scan_datagram(
                2,
                3,
                &ModuleSpec::Digital {
                    node_address: 1,
                    board_type: 0x41,
                    values: value,
                    abnormal: 0,
                },
                &ModuleSpec::Empty,
            ),
        };
        write_capture(
            &path,
            &[
                mk(100, "192.0.2.1:1", 0),
                mk(200, "192.0.2.1:1", 1),
                mk(150, "192.0.2.2:1", 1),
            ],
        )
        .unwrap();
        let report = channels(&path, 2, &[(0, 0)], 50, 250).unwrap();
        assert_eq!(report["channels"].as_array().unwrap().len(), 2);
        assert_eq!(report["channels"][0]["identity_status"], "unconfirmed");
        assert_eq!(report["channels"][0]["leading_unobserved_ms"], 50);
        assert_eq!(report["channels"][0]["trailing_unobserved_ms"], 50);
        assert_eq!(
            report["channels"][0]["changes"].as_array().unwrap().len(),
            2
        );
        let overview = summary(&path).unwrap();
        assert_eq!(overview["records"], 3);
        assert_eq!(overview["sources"].as_array().unwrap().len(), 2);
        assert_eq!(overview["sources"][0]["counts"]["io"], 2);
        let empty = channels(&path, 2, &[(0, 0), (0, 31)], 300, 400).unwrap();
        assert_eq!(empty["missing_in_window"].as_array().unwrap().len(), 2);
        std::fs::remove_file(path).unwrap();
    }
}
