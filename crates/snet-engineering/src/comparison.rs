//! Read-only semantic comparison of offline projects.
use serde_json::{json, Value};
use snet_protocol::{
    history::HdbConfig,
    io_design::IoDesign,
    picture::{decode_picture_text, parse_dtx, parse_picture, PictureObject},
    picture_edit::{PicGroupFile, PicProjectFile},
    picture_runtime::{parse_events, ActionOp},
    project::parse_station_directory,
    project_files::plain_of,
    rdb_files::{DevLegacyRecord, DevV1Record},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

type Items = BTreeMap<String, Value>;
#[derive(Default)]
struct Snapshot {
    items: Items,
    warnings: Vec<String>,
    unavailable: BTreeSet<String>,

    apu_tags: BTreeMap<String, snet_apu::analysis::TagMap>,
}
fn insert<T: serde::Serialize>(s: &mut Snapshot, key: String, value: &T) {
    if let Ok(v) = serde_json::to_value(value) {
        s.items.insert(key, v);
    }
}
fn picture_object(s: &mut Snapshot, prefix: &str, path: &str, obj: &PictureObject) {
    let key = format!("{prefix}/objects/{path}");
    s.items
        .insert(key.clone(), json!({"id":obj.instance_id(),"kind":obj.kind}));
    for (i, prop) in obj.props.iter().enumerate() {
        s.items.insert(
            format!("{key}/properties/{}/{}/{}", prop.class, prop.id, i),
            json!({"fields":prop.fields,"links":prop.links}),
        );
    }
    // Preserve changes to assignment arguments, scripts and unknown actions
    // without returning executable source or script arguments to the client.
    if !obj.events.is_empty() {
        let records = obj
            .events
            .iter()
            .map(|s| snet_protocol::crc32::ieee(s.as_bytes()))
            .collect::<Vec<_>>();
        insert(s, format!("{key}/events/record_checksums"), &records);
    }
    for (i, event) in parse_events(&obj.events).iter().enumerate() {
        let actions: Vec<_> = event.actions.iter().map(|a| {
            let target = match &a.op {
                ActionOp::Assign { target, .. } => target.as_str(),
                ActionOp::OpenPicture { name } | ActionOp::ClosePicture { name, .. } | ActionOp::OpenGalleryWindow { name, .. } => name.as_str(),
                _ => a.target.as_str(),
            };
            json!({"category":a.category,"code":a.code,"target":target,"condition":a.condition,"delay":a.delay_units})
        }).collect();
        s.items.insert(format!("{key}/events/{i}"), json!({"kind":event.kind.id(),"parameter":event.para,"mode":event.mode,"actions":actions}));
    }
    for (i, child) in obj.children.iter().enumerate() {
        picture_object(s, prefix, &format!("{path}/{i}"), child);
    }
}
fn dtx_text(record: &[u8], offset: usize, len: usize) -> String {
    let data = &record[offset..offset + len];
    let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
    encoding_rs::GB18030
        .decode(&data[..end])
        .0
        .trim()
        .to_owned()
}
impl Snapshot {
    fn unavailable(&mut self, key: String, message: String) {
        self.unavailable.insert(key);
        self.warnings.push(message);
    }
    fn missing_coverage(&self, key: &str) -> bool {
        self.unavailable.contains(key)
            || key
                .match_indices('/')
                .any(|(i, _)| self.unavailable.contains(&key[..i]))
    }
}

fn picture_settings(s: &mut Snapshot, dir: &str, picdir: &Path) {
    for file in ["PicProject.cfg", "PicGroup.cfg"] {
        let path = picdir.join(file);
        if !path.is_file() {
            continue;
        }
        let key = format!("pictures/{dir}/{file}");
        let decoded = fs::read(path).ok().and_then(|b| plain_of(&b).ok());
        let settings=decoded.and_then(|plain| {
            if file=="PicProject.cfg" {
                let cfg=PicProjectFile::parse(&plain).ok()?;
                Some(json!({"startup":cfg.startup_picture(),"second":cfg.second_picture(),"order":cfg.order}))
            } else {
                let cfg=PicGroupFile::parse(&plain).ok()?;
                let groups:Vec<_>=cfg.sections.iter().map(|group|{
                    let pictures:Vec<_>=group.items.iter().map(|item|json!({"name":item.name,"id":item.id(),"kind":item.kind()})).collect();
                    json!({"name":group.name,"id":group.gid,"pictures":pictures})
                }).collect();
                let tree:Vec<_>=cfg.tree.iter().map(|group|json!({"name":group.name,"id":group.gid,"children":group.children})).collect();
                Some(json!({"groups":groups,"tree":tree}))
            }
        });
        match settings {
            Some(value) => {
                s.items.insert(key, value);
            }
            None => s.unavailable(
                key.clone(),
                format!("{key}: picture settings could not be parsed"),
            ),
        }
    }
}

fn load(root: &Path, system: Option<&Path>) -> Result<Snapshot, String> {
    if !root.join("ProjectCfg.cfg").is_file() {
        return Err("ProjectCfg.cfg missing".into());
    }
    let mut s = Snapshot::default();
    match fs::read(root.join("ProjectCfg.cfg"))
        .ok()
        .and_then(|b| plain_of(&b).ok())
        .and_then(|b| snet_protocol::project_config::ProjectConfig::parse(&b).ok())
    {
        Some(c) => {
            s.items.insert("project".into(),json!({"name":c.name,"comment":c.comment,
                "project_id":c.project_id_hex,"type":c.project_type,"gps_clock_server":c.gps_clock_server}));
            for station in c.stations {
                insert(
                    &mut s,
                    format!("configuration/{}", station.data_directory),
                    &station,
                );
            }
        }
        None => {
            s.unavailable.insert("configuration".into());
            s.unavailable(
                "project".into(),
                "ProjectCfg.cfg could not be parsed".into(),
            );
        }
    }
    let units = system.map(|p| p.join("unit_0.ut")).filter(|p| p.is_file());
    for station in 0..63 {
        let dir = format!("Data{:02}", station + 1);
        let base = root.join(&dir);
        if base.join("rdb/base.db").is_file() {
            match parse_station_directory(root, station, units.as_deref()) {
                Ok(c) => {
                    s.items.insert(
                        format!("stations/{dir}"),
                        json!({"name":c.station_name,"project_id":c.wire_project_id}),
                    );
                    for p in c.points {
                        s.apu_tags.entry(dir.clone()).or_default().insert(
                            u32::from(p.packed_index),
                            snet_apu::analysis::TagInfo {
                                tag: p.tag.clone(),
                                comment: p.comment.clone().unwrap_or_default(),
                                engineering_low: p.engineering_low,
                                engineering_high: p.engineering_high,
                            },
                        );
                        let conversion = p.raw_dev.as_ref().and_then(|raw| match raw.len() {
                            68 => DevV1Record { raw: raw.clone() }.conversion(),
                            64 => DevLegacyRecord { raw: raw.clone() }.conversion(),
                            _ => None,
                        });
                        insert(
                            &mut s,
                            format!("conversions/{dir}/{:05}", p.packed_index),
                            &conversion,
                        );

                        insert(&mut s, format!("points/{dir}/{:05}", p.packed_index), &p);
                    }
                }
                Err(_) => {
                    for prefix in ["points", "conversions", "stations"] {
                        s.unavailable.insert(format!("{prefix}/{dir}"));
                    }
                    s.warnings
                        .push(format!("{dir}: point catalog could not be parsed"));
                }
            }
        }
        let hw = base.join("cfg/DesignIO.cfg");
        if hw.is_file() {
            match fs::read(&hw).ok().and_then(|b| IoDesign::parse(&b).ok()) {
                Some(d) => {
                    for m in d.modules {
                        insert(&mut s, format!("hardware/{dir}/{:03}", m.slot), &m);
                    }
                }
                None => s.unavailable(
                    format!("hardware/{dir}"),
                    format!("{dir}: hardware could not be parsed"),
                ),
            }
        }
        let hist = base.join("his/hdb.cfg");
        if hist.is_file() {
            match fs::read(&hist)
                .ok()
                .and_then(|b| plain_of(&b).ok())
                .and_then(|b| HdbConfig::parse(&b).ok())
            {
                Some(c) => insert(&mut s, format!("history/{dir}"), &c),
                None => s.unavailable(
                    format!("history/{dir}"),
                    format!("{dir}: history configuration could not be parsed"),
                ),
            }
        }
        let picdir = base.join("pic");
        if picdir.is_dir() {
            picture_settings(&mut s, &dir, &picdir);
            match fs::read_dir(&picdir) {
                Ok(entries) => {
                    for ent in entries.flatten() {
                        let path = ent.path();
                        if !path
                            .extension()
                            .is_some_and(|x| x.eq_ignore_ascii_case("pic"))
                        {
                            continue;
                        }
                        let name = ent.file_name().to_string_lossy().into_owned();
                        let key = format!("pictures/{dir}/{name}");
                        match fs::read(&path)
                            .ok()
                            .and_then(|b| decode_picture_text(&b).ok())
                            .and_then(|t| parse_picture(&t).ok())
                        {
                            Some(p) => {
                                s.items.insert(key.clone(), json!({"present":true}));
                                for (i, obj) in p.roots.iter().enumerate() {
                                    picture_object(&mut s, &key, &i.to_string(), obj);
                                }
                            }
                            None => s.unavailable(
                                key.clone(),
                                format!("{key}: picture could not be parsed"),
                            ),
                        };
                        let dtx = path.with_extension("dtx");
                        if dtx.is_file() {
                            match fs::read(&dtx).ok().and_then(|b| parse_dtx(&b).ok()) {
                                Some(records) => {
                                    for (id, record) in records {
                                        let record_key = format!("{key}/dtx/{id}");
                                        if record.len() == 208 {
                                            s.items.insert(record_key.clone(), json!({"display_unit":dtx_text(&record,8,32),"target":dtx_text(&record,112,64)}));
                                            let mut remainder = record.clone();
                                            remainder[8..40].fill(0);
                                            remainder[112..176].fill(0);
                                            s.items.insert(
                                                format!("{record_key}/unknown"),
                                                json!(snet_protocol::crc32::ieee(&remainder)),
                                            );
                                        } else {
                                            s.items.insert(
                                                format!("{record_key}/unknown"),
                                                json!(snet_protocol::crc32::ieee(&record)),
                                            );
                                        }
                                    }
                                }
                                None => s.unavailable(
                                    format!("{key}/dtx"),
                                    format!("{key}: DTX could not be parsed"),
                                ),
                            }
                        }
                    }
                }
                Err(_) => s.unavailable(
                    format!("pictures/{dir}"),
                    format!("{dir}: picture directory could not be read"),
                ),
            }
        }
    }
    if units.is_none() {
        s.warnings
            .push("Unit catalog unavailable; unit names may be unresolved".into());
    }
    Ok(s)
}

pub fn compare(left: &Path, right: &Path, system: Option<&Path>) -> Result<Value, String> {
    let options = snet_apu::ApuOptions {
        system_dir: system.map(Path::to_owned),
        platform: Some(100),
    };
    let old = snet_apu::inspect_project(left, &options).ok();
    let new = snet_apu::inspect_project(right, &options).ok();
    compare_loaded(Some(left), right, system, old.as_ref(), new.as_ref())
}

/// Reuse the algorithm inspections already performed for the checksum report.
pub(crate) fn compare_loaded(
    left: Option<&Path>,
    right: &Path,
    system: Option<&Path>,
    old: Option<&snet_apu::ApuReport>,
    new: Option<&snet_apu::ApuReport>,
) -> Result<Value, String> {
    let a = left
        .map(|p| load(p, system))
        .transpose()?
        .unwrap_or_default();
    let b = load(right, system)?;
    let unreadable: Vec<_> = b.unavailable.difference(&a.unavailable).collect();
    if left.is_none() {
        return Ok(json!({"new_unreadable":unreadable,"warnings":b.warnings}));
    }
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    let keys: BTreeSet<_> = a.items.keys().chain(b.items.keys()).collect();
    for key in keys {
        // Unreadable input is not evidence of an addition or removal.
        if a.missing_coverage(key) || b.missing_coverage(key) {
            continue;
        }
        if key.ends_with("/unknown") {
            match (a.items.get(key), b.items.get(key)) {
                (None, Some(_)) => {
                    added.push(json!({"key":key,"detail":"unparsed record present"}))
                }
                (Some(_), None) => {
                    removed.push(json!({"key":key,"detail":"unparsed record removed"}))
                }
                (Some(x), Some(y)) if x != y => {
                    modified.push(json!({"key":key,"detail":"unparsed record changed"}))
                }
                _ => (),
            }
            continue;
        }
        match (a.items.get(key), b.items.get(key)) {
            (None, Some(v)) => added.push(json!({"key":key,"after":v})),
            (Some(v), None) => removed.push(json!({"key":key,"before":v})),
            (Some(x), Some(y)) if x != y => modified.push(json!({"key":key,"before":x,"after":y})),
            _ => (),
        }
    }
    let mut warnings = vec![];
    let mut algorithms = Vec::new();
    match (old, new) {
        (Some(x), Some(y)) => {
            let l: BTreeMap<_, _> = x.datasets.iter().map(|d| (&d.directory, d)).collect();
            let r: BTreeMap<_, _> = y.datasets.iter().map(|d| (&d.directory, d)).collect();
            for k in l.keys().chain(r.keys()).collect::<BTreeSet<_>>() {
                match (l.get(k), r.get(k)) {
                    (Some(x), Some(y)) => {
                        let diff = snet_apu::diff::diff(
                            &x.document,
                            k.split('/').next().and_then(|d| a.apu_tags.get(d)),
                            &y.document,
                            k.split('/').next().and_then(|d| b.apu_tags.get(d)),
                            Default::default(),
                        );
                        if !diff.is_empty() {
                            algorithms
                                .push(json!({"directory":k,"change":"modified","detail":diff}));
                        }
                    }
                    (Some(_), None) => algorithms.push(json!({"directory":k,"change":"removed"})),
                    (None, Some(_)) => algorithms.push(json!({"directory":k,"change":"added"})),
                    _ => (),
                }
            }
        }
        (Some(x), None) => {
            if has_apu(right) {
                warnings.push("right: APU could not be parsed".into());
            } else {
                for d in &x.datasets {
                    algorithms.push(json!({"directory":d.directory,"change":"removed"}));
                }
            }
        }
        (None, Some(y)) => {
            if left.is_some_and(has_apu) {
                warnings.push("left: APU could not be parsed".into());
            } else {
                for d in &y.datasets {
                    algorithms.push(json!({"directory":d.directory,"change":"added"}));
                }
            }
        }
        (None, None) => {
            if left.is_some_and(has_apu) || has_apu(right) {
                warnings.push("APU comparison incomplete: source could not be parsed".into());
            }
        }
    }
    warnings.extend(a.warnings.into_iter().map(|w| format!("left: {w}")));
    warnings.extend(b.warnings.into_iter().map(|w| format!("right: {w}")));
    Ok(
        json!({"schema_version":1,"counts":{"added":added.len(),"removed":removed.len(),"modified":modified.len(),"algorithms":algorithms.len()},"added":added,"removed":removed,"modified":modified,"algorithms":algorithms,"warnings":warnings,"new_unreadable":unreadable}),
    )
}
pub(crate) fn has_apu(root: &Path) -> bool {
    root.join("Cfg/apu/CtrlPrjSrc.iec").is_file()
        || (1..=63).any(|n| {
            root.join(format!("Data{n:02}/apu/CtrlPrjSrc.iec"))
                .is_file()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn synthetic_station(root: &Path, tag: &str, high: f32) {
        let dir = root.join("Data01/rdb");
        fs::create_dir_all(&dir).unwrap();
        let mut config = vec![0; 800];
        config[28..32].copy_from_slice(b"Demo");
        config[412..416].copy_from_slice(b"CS01");
        fs::write(root.join("ProjectCfg.cfg"), config).unwrap();
        let mut base = vec![0; 76];
        base[8] = 1;
        let mut point = [0; 52];
        point[8..8 + tag.len()].copy_from_slice(tag.as_bytes());
        base.extend(point);
        fs::write(dir.join("base.db"), base).unwrap();
        let mut dev = vec![0u8; 72];
        dev[4] = 1;
        let mut row = [0u8; 64];
        row[44..48].copy_from_slice(&1u32.to_le_bytes());
        row[48..52].copy_from_slice(&high.to_le_bytes());
        row[56..60].copy_from_slice(&1f32.to_le_bytes());
        dev.extend(row);
        fs::write(dir.join("dev.db"), dev).unwrap();
    }
    #[test]
    fn comparison_reports_synthetic_point_change() {
        let dir = std::env::temp_dir().join(format!(
            "snet-diff-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let left = dir.join("left");
        let right = dir.join("right");
        synthetic_station(&left, "TAG_A", 100.0);
        synthetic_station(&right, "TAG_B", 200.0);
        let result = compare(&left, &right, None).unwrap();
        let changed = result["modified"].as_array().unwrap();
        assert!(changed
            .iter()
            .any(|v| v["key"].as_str().unwrap().starts_with("points/Data01/")));
        assert!(changed
            .iter()
            .any(|v| v["before"]["tag"] == "TAG_A" && v["after"]["tag"] == "TAG_B"));
        assert!(changed.iter().any(|v| v["key"]
            .as_str()
            .unwrap()
            .starts_with("conversions/Data01/")
            && v["before"]["high"] == 100.0
            && v["after"]["high"] == 200.0));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn comparison_ignores_runtime_and_reports_unreadable_picture() {
        let base = std::env::temp_dir().join(format!(
            "snet-comparison-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let left = base.join("left");
        let right = base.join("right");
        for root in [&left, &right] {
            fs::create_dir_all(root.join("Data01/pic")).unwrap();
            fs::write(root.join("ProjectCfg.cfg"), b"synthetic").unwrap();
        }
        fs::write(right.join("Data01/pic/broken.pic"), b"invalid").unwrap();
        fs::write(right.join("Data01/runtime.db"), b"different runtime").unwrap();
        let result = compare(&left, &right, None).unwrap();
        assert_eq!(result["counts"]["added"], 0);
        assert!(result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("picture could not be parsed")));
        assert!(!result
            .to_string()
            .contains(&base.to_string_lossy().to_string()));
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn compares_picture_groups_and_startup_without_reporting_parse_failures_as_deletions() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let left = root.join("left");
        let right = root.join("right");
        for (dir, name) in [(&left, "A"), (&right, "B")] {
            let pic = dir.join("Data63/pic");
            fs::create_dir_all(&pic).unwrap();
            fs::write(dir.join("ProjectCfg.cfg"), b"synthetic").unwrap();
            let mut cfg = PicProjectFile {
                general: vec!["0".into(); 8],
                user: vec![],
                order: vec![name.into()],
            };
            cfg.set_startup_picture(name);
            fs::write(pic.join("PicProject.cfg"), cfg.to_bytes()).unwrap();
            fs::write(pic.join("PicGroup.cfg"), format!("[{name}*0]\r\n")).unwrap();
        }
        let result = compare(&left, &right, None).unwrap();
        assert_eq!(result["counts"]["modified"], 2);
        assert_eq!(result["modified"][1]["after"]["startup"], "B");
        fs::write(
            right.join("Data63/pic/PicProject.cfg"),
            b"<prj_general>\n</prj_general>",
        )
        .unwrap();
        let partial = compare(&left, &right, None).unwrap();
        assert_eq!(partial["counts"]["removed"], 0);
        assert!(partial["warnings"].to_string().contains("PicProject.cfg"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn comparison_requires_project_marker() {
        assert_eq!(
            compare(Path::new("missing"), Path::new("missing"), None).unwrap_err(),
            "ProjectCfg.cfg missing"
        );
    }
}
