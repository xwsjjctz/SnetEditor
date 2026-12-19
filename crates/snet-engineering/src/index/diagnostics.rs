//! Offline evidence from station cache, operation logs and history.
use super::*;
use history_analysis::Options;
use snet_protocol::{
    events::{EventFile, OpEvent, OP_RECORD},
    history::{load_hdb_series, query_grid},
    rdb_files::{base_header_opt_version, base_header_version, parse_base_db, CurInfoDb},
    ProjectValueType,
};
use std::time::UNIX_EPOCH;
mod motor;
mod pid;

type Num = Option<f64>;
type Samples = BTreeMap<String, Vec<Num>>;
fn at(grid: &Samples, pin: &str, i: usize) -> Num {
    grid.get(pin)?.get(i).copied().flatten()
}

// Some records identify a point by its one-based station and point number
// only. An object number alone can also designate a user, so require both.
fn numbered_point(text: &str, target: i32) -> Option<Key> {
    let index = u16::try_from(target).ok()?;
    let (prefix, tail) = text.split_once("号站")?;
    let station = prefix
        .rsplit(|c: char| !c.is_ascii_digit())
        .next()?
        .parse::<u8>()
        .ok()?
        .checked_sub(1)?;
    let point = tail.split_once("号记录点")?.0.parse::<u32>().ok()?;
    (point == u32::from(index) + 1).then_some((station, index))
}

fn operations(
    root: &Path,
    from: i64,
    to: i64,
    tags: &BTreeSet<String>,
    points: &BTreeMap<Key, String>,
    warnings: &mut Vec<String>,
) -> Vec<Value> {
    let mut selected = BTreeSet::new();
    let Ok(dirs) = fs::read_dir(root.join("Event")) else {
        warnings.push("No operation log directory".into());
        return vec![];
    };
    let mut files = 0;
    for dir in dirs.flatten() {
        if !dir.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir.path()) else {
            warnings.push("Unreadable event folder".into());
            continue;
        };
        for file in entries.flatten() {
            let name = file.file_name().to_string_lossy().to_ascii_uppercase();
            if !(name.starts_with("OP_") && name.ends_with(".DAT")) {
                continue;
            }
            files += 1;
            let Some(log) = fs::read(file.path())
                .ok()
                .and_then(|b| EventFile::parse(b, OP_RECORD).ok())
            else {
                warnings.push(format!("Cannot read operation log {name}"));
                continue;
            };
            for bytes in log.records() {
                let Ok(op) = OpEvent::parse(bytes) else {
                    continue;
                };
                if !(from..=to).contains(&op.time) {
                    continue;
                }
                let upper = key_name(&op.text);
                let mut hits = BTreeSet::new();
                if let Some(key) = numbered_point(&upper, op.target) {
                    if let Some(name) = points.get(&key) {
                        hits.insert(name.clone());
                    }
                } else if !(upper.contains("号站") && upper.contains("号记录点")) {
                    // An inconsistent numbered record cannot be attributed by tag alone.
                    let identifier = |c: char| c.is_ascii_alphanumeric() || c == '_';
                    for name in tags.iter().filter(|s| !s.is_empty()) {
                        if upper.match_indices(name).any(|(i, _)| {
                            !upper[..i].chars().next_back().is_some_and(identifier)
                                && !upper[i + name.len()..]
                                    .chars()
                                    .next()
                                    .is_some_and(identifier)
                        }) {
                            hits.insert(name.clone());
                        }
                    }
                }
                if !hits.is_empty() {
                    selected.insert((
                        op.time * 1000 + i64::from(op.millis),
                        op.text,
                        hits,
                        op.user,
                        op.operation,
                    ));
                    if selected.len() > 2000 {
                        selected.pop_first();
                        if !warnings
                            .iter()
                            .any(|s| s == "Only latest 2000 matching operations retained")
                        {
                            warnings.push("Only latest 2000 matching operations retained".into())
                        }
                    }
                }
            }
        }
    }
    if files == 0 {
        warnings.push("No OP logs found".into())
    }
    selected.into_iter().map(|(time_ms,label,tags,user,operation)|json!({"time_ms":time_ms,"label":label,"tags":tags,"user":user,"operation":operation})).collect()
}

impl ProjectIndex {
    fn select_points(&self, tags: &[String], station: Option<u8>) -> Result<Vec<Key>, String> {
        let mut result = Vec::new();
        for tag in tags {
            let keys: Vec<_> = self
                .names
                .get(&key_name(tag))
                .into_iter()
                .flatten()
                .filter(|k| station.is_none_or(|s| s == k.0))
                .copied()
                .collect();
            match keys.as_slice() {
                [k] => {
                    if !result.contains(k) {
                        result.push(*k)
                    }
                }
                [] => return Err(format!("Unknown point {tag}")),
                _ => return Err(format!("Ambiguous point {tag}; select a station")),
            }
        }
        Ok(result)
    }

    pub fn plot(&self, root: &Path, tags: &[String], options: &Options) -> Result<Value, String> {
        if tags.is_empty() || tags.len() > 32 {
            return Err("select 1..32 points".into());
        }
        let keys = self.select_points(tags, options.station)?;
        let (_, from, to) = history_analysis::window(root, options)?;
        if to <= from {
            return Err("plot requires a nonempty time window".into());
        }
        let series: Vec<_> = keys
            .iter()
            .map(|k| {
                let p = &self.entries[k].point;
                (k.0, k.1, p.tag.clone(), p.unit.clone().unwrap_or_default())
            })
            .collect();
        let mut warnings = Vec::new();
        let events = operations(
            root,
            from,
            to,
            &tags.iter().map(|s| key_name(s)).collect(),
            &self.event_points(&keys),
            &mut warnings,
        );
        let mut report =
            crate::trend::plot(root, &series, from, to, options.data.as_deref(), &events)?;
        report["warnings"] = json!(warnings);
        Ok(report)
    }

    fn event_points(&self, keys: &[Key]) -> BTreeMap<Key, String> {
        keys.iter()
            .map(|key| (*key, key_name(&self.entries[key].point.tag)))
            .collect()
    }

    /// Runtime cache, never considered proof of the current controller state.
    pub fn snapshot(
        &self,
        root: &Path,
        tags: &[String],
        station: Option<u8>,
    ) -> Result<Value, String> {
        let keys = if tags.is_empty() {
            self.entries
                .keys()
                .filter(|k| station.is_none_or(|s| s == k.0))
                .copied()
                .collect()
        } else {
            self.select_points(tags, station)?
        };
        if keys.is_empty() {
            return Err("No points for selected station".into());
        }
        Ok(self.cache_values(root, &keys))
    }

    fn cache_values(&self, root: &Path, keys: &[Key]) -> Value {
        let mut stations = Vec::new();
        for s in keys.iter().map(|k| k.0).collect::<BTreeSet<_>>() {
            let folder = format!("Data{:02}/rdb", s + 1);
            let path = root.join(&folder).join("curinfo.db");
            let stamp = || {
                fs::metadata(&path)
                    .ok()?
                    .modified()
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_millis() as u64)
            };
            let before = stamp();
            let Some(db) = fs::read(&path)
                .ok()
                .and_then(|b| plain_of(&b).ok())
                .and_then(|b| CurInfoDb::parse(&b).ok())
            else {
                stations.push(json!({"station":s,"source":format!("{folder}/curinfo.db"),"available":false,"warning":"missing or invalid runtime cache"}));
                continue;
            };
            let modified = stamp();
            let expected = fs::read(root.join(&folder).join("base.db"))
                .ok()
                .and_then(|b| plain_of(&b).ok())
                .and_then(|b| parse_base_db(&b).ok())
                .map(|b| base_header_opt_version(&b.header));
            let observed = base_header_version(&db.header);
            let rows:Vec<_>=keys.iter().filter(|k|k.0==s).map(|k|{
                let p=&self.entries[k].point;
                let raw=db.slots.get(usize::from(k.1)).copied();
                let value=raw.and_then(|b|match p.value_type{
                    ProjectValueType::Float32=>Some(f64::from(f32::from_le_bytes(b))).filter(|n|n.is_finite()),
                    ProjectValueType::Int32=>Some(f64::from(i32::from_le_bytes(b))),
                    _=>None
                });
                json!({"tag":p.tag,"packed_index":k.1,"type":p.value_type,"unit":p.unit,"raw":raw.map(u32::from_le_bytes),"value":value})
            }).collect();
            stations.push(json!({"station":s,"available":true,"source":format!("{folder}/curinfo.db"),"modified_ms":modified,"changed_during_read":before!=modified,"option_version":observed,"expected_option_version":expected,"version_matches":expected.map(|v|v==observed),"points":rows}));
        }
        json!({"source":"operator_cache","live_verified":false,"stations":stations})
    }

    pub fn pid(&self, root: &Path, tag: &str, opts: &Options) -> Result<Value, String> {
        self.diagnose(root, tag, opts, true, None)
    }
    pub fn motor(
        &self,
        root: &Path,
        tag: &str,
        opts: &Options,
        capture: Option<&Path>,
    ) -> Result<Value, String> {
        self.diagnose(root, tag, opts, false, capture)
    }
    fn target(
        &self,
        tag: &str,
        station: Option<u8>,
        pid: bool,
    ) -> Result<&(u8, FaceplateTarget), String> {
        let name = key_name(tag);
        if name.is_empty() {
            return Err("tag is required".into());
        }
        let ids = self
            .matches(&name, station)
            .map(|keys| self.related(&keys).1)
            .unwrap_or_default();
        let candidates: Vec<_> = self
            .loops
            .iter()
            .enumerate()
            .filter(|(i, (s, t))| {
                station.is_none_or(|n| *s == n)
                    && (ids.contains(i) || symbol(*s, t) == name)
                    && if pid {
                        t.kind == TargetKind::Pid1
                    } else {
                        matches!(
                            t.kind,
                            TargetKind::MotorBlock | TargetKind::Mvdrv | TargetKind::Dvdrv
                        )
                    }
            })
            .map(|(_, t)| t)
            .collect();
        match candidates.as_slice() {
            [one] => Ok(*one),
            [] => Err("no matching control block; check tag, station and System library".into()),
            _ => Err(format!(
                "ambiguous tag, select a block symbol: {}",
                candidates
                    .iter()
                    .map(|(s, t)| symbol(*s, t))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    fn diagnose(
        &self,
        root: &Path,
        tag: &str,
        opts: &Options,
        is_pid: bool,
        capture: Option<&Path>,
    ) -> Result<Value, String> {
        let (station, t) = self.target(tag, opts.station, is_pid)?;
        let mut options = opts.clone();
        if options.from.is_none() && options.last.is_none() && options.days.is_none() {
            options.last = Some("30m".into())
        }
        history_analysis::validate_selection(&options)?;
        let location = snet_protocol::history::locate_hdb_optional(root, options.data.as_deref())
            .map_err(|e| e.to_string().replace(&*root.to_string_lossy(), "<project>"))?;
        if location.is_none() && options.data.is_some() {
            return Err("selected history folder unavailable".into());
        }
        let mut tags = BTreeSet::from([symbol(*station, t), key_name(tag)]);
        let mut keys = BTreeSet::new();
        let mut channels = BTreeSet::new();
        let mut sources = Vec::new();
        let mut warnings = self.warnings.clone();
        for p in &t.pins {
            if let Some(key) = point_binding(&p.binding).map(|i| (*station, i)) {
                if let Some(e) = self.entries.get(&key) {
                    keys.insert(key);
                    tags.insert(key_name(&e.point.tag));
                    if let (Some(m), Some(c)) = (e.point.module_address, e.point.channel) {
                        channels.insert((m, c));
                    }
                    sources.push(json!({"pin":p.name,"tag":e.point.tag,"packed_index":key.1,"module":e.point.module_address,"channel":e.point.channel,"unit":e.point.unit,"negated":p.negated}));
                }
            }
        }
        let keys: Vec<_> = keys.into_iter().collect();
        let cache = self.cache_values(root, &keys);
        let latest = location.as_ref().and_then(history_analysis::latest);
        let (end, end_source) = if let Some(to) = options.to {
            (Some(to), "explicit")
        } else if latest.is_some() {
            (latest, "history")
        } else if let Some(path) = capture {
            let end = snet_protocol::read_capture(path)
                .map_err(|_| "cannot read capture")?
                .iter()
                .map(|r| r.observed_millis.div_euclid(1000))
                .max();
            (end, "capture")
        } else {
            (None, "unavailable")
        };
        if latest.is_none() {
            warnings.push("No readable history timestamps. Cache values are separate from historical samples.".into())
        }
        let Some(to) = end else {
            // Validate duration syntax even when no clock is available.
            let anchor = options.from.unwrap_or(0);
            if anchor - history_analysis::window_start(&options, anchor)? > 86400 {
                return Err("device window exceeds 24h".into());
            }
            return Ok(
                json!({"schema_version":1,"tag":tag,"station":station,"block":symbol(*station,t),"program":t.program,
                "from":null,"to":null,"end_source":end_source,"pins":sources,"coverage":{},"analysis":null,
                "operator_cache":cache,"operations":[],"warnings":warnings}),
            );
        };
        let from = history_analysis::window_start(&options, to)?;
        if to - from > 86400 {
            return Err("device window exceeds 24h; select a shorter window".into());
        }
        let files = location.as_ref().map_or(&[][..], |l| l.files.as_slice());
        let loaded = load_hdb_series(files, Some(&keys), Some(from), Some(to));
        if !loaded.skipped.is_empty() {
            warnings.push(format!("{} history files skipped", loaded.skipped.len()))
        }
        if !loaded.truncated.is_empty() {
            warnings.push(format!(
                "{} truncated history series",
                loaded.truncated.len()
            ))
        }
        let len = (to - from + 1) as usize;
        let mut grid = Samples::new();
        let mut coverage = BTreeMap::new();
        for p in &t.pins {
            let mut row = vec![None; len];
            let mut basis = "unresolved";
            let mut quality = BTreeMap::<u16, usize>::new();
            let mut unknown_quality = 0;
            if let PinBinding::Constant { value: Some(value) } = &p.binding {
                row.fill(Some(*value));
                basis = "configured_constant";
            } else if let Some(i) = point_binding(&p.binding) {
                basis = "no_history";
                if let Some(series) = loaded.series.get(&(*station, i)) {
                    basis = "history";
                    for sample in query_grid(series, from, to, 1, len).map_err(|e| e.to_string())? {
                        if sample.value.is_finite() {
                            if let Some(q) = sample.qs {
                                *quality.entry(q).or_default() += 1
                            } else {
                                unknown_quality += 1
                            }
                            row[(sample.time - from) as usize] = Some(sample.value)
                        }
                    }
                }
            }
            if p.negated {
                for v in row.iter_mut().flatten() {
                    *v = if *v == 0.0 { 1.0 } else { 0.0 }
                }
            }
            coverage.insert(
                p.name.clone(),
                json!({"source":basis,"available":row.iter().flatten().count(),"total":len,
                "raw_qs_counts":quality,"without_qs":unknown_quality}),
            );
            grid.insert(p.name.clone(), row);
        }
        let events = operations(
            root,
            from,
            to,
            &tags,
            &self.event_points(&keys),
            &mut warnings,
        );
        let mut analysis = if is_pid {
            pid::metrics(&grid, from, len)
        } else {
            motor::metrics(&grid, from, len)
        };
        if let Some(attempts) = analysis.get_mut("attempts").and_then(Value::as_array_mut) {
            for a in attempts {
                let start = a["start"].as_i64().unwrap();
                let end = a["through"].as_i64().unwrap();
                // Include the preceding sample interval, since edges are observed on a grid.
                let indices = events
                    .iter()
                    .enumerate()
                    .filter_map(|(i, event)| {
                        let ms = event["time_ms"].as_i64()?;
                        ((start - 1) * 1000 < ms && ms < (end + 1) * 1000).then_some(i)
                    })
                    .collect::<Vec<_>>();
                a["operation_indices"] = json!(indices);
            }
        }
        if let Some(path) = capture {
            let selected: Vec<_> = channels.into_iter().collect();
            let mut physical = crate::observations::channels(
                path,
                *station,
                &selected,
                from * 1000,
                to * 1000 + 999,
            )?;
            let expected = self
                .stations
                .iter()
                .find(|s| s["station"] == *station)
                .and_then(|s| s["project_id"].as_str());
            if let Some(rows) = physical["channels"].as_array_mut() {
                for row in rows {
                    let status = match (expected, row["project_id"].as_str()) {
                        (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => "match",
                        (Some(_), Some(_)) => "mismatch",
                        _ => "unknown",
                    };
                    row["project_match"] = json!(status);
                    row["candidate_pins"] = json!(sources
                        .iter()
                        .filter(|s| s["module"] == row["module_index"]
                            && s["channel"] == row["channel"])
                        .map(|s| &s["pin"])
                        .collect::<Vec<_>>());
                }
            }
            motor::annotate(&mut analysis, &physical);
            analysis["physical_io"] = physical;
        } else if !is_pid {
            warnings.push("No capture supplied. Physical I/O was not observed.".into())
        }
        Ok(
            json!({"schema_version":1,"tag":tag,"station":station,"block":symbol(*station,t),"program":t.program,
            "from":from,"to":to,"step_seconds":1,"pins":sources,"coverage":coverage,"analysis":analysis,
            "end_source":end_source,"operator_cache":cache,"operations":events,"warnings":warnings}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn event_markers_use_station_and_record_number_or_exact_tag() {
        let root = std::env::temp_dir().join(format!("snet-markers-{}", std::process::id()));
        let dir = root.join("Event/1");
        fs::create_dir_all(&dir).unwrap();
        let mut bytes = vec![0u8; 0x62 + 36];
        bytes[0] = 6;
        bytes[0x14] = 1;
        bytes[0x16] = 1;
        bytes[0x62] = 5;
        bytes[0x64] = 5;
        for label in [
            "修改01号站3号记录点",
            "修改02号站3号记录点",
            "修改02号站9号记录点 LV-01.AV",
            "lv-01.AV",
            "LV-010",
        ] {
            let mut row = vec![0u8; OP_RECORD];
            row[4] = 100;
            row[8] = 3;
            row[16] = 2;
            let text = encoding_rs::GBK.encode(label).0;
            row[20..20 + text.len()].copy_from_slice(&text);
            bytes.extend(row);
        }
        fs::write(dir.join("OP_0.dat"), bytes).unwrap();
        let events = operations(
            &root,
            99,
            101,
            &BTreeSet::from(["LV-01".into()]),
            &BTreeMap::from([((0, 2), "LV-01".into())]),
            &mut vec![],
        );
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["time_ms"], 100003);
        assert!(events.iter().all(|e| e["tags"] == json!(["LV-01"])));
        fs::remove_dir_all(root).unwrap();
    }
}
