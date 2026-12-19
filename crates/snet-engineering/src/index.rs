//! Station-aware reverse index shared by CLI and HMI.
use crate::{
    hardware::model::{channel_rows, check_links, ChannelLink},
    history_analysis,
    picture_index::{self, PictureIndex, PictureRef},
};
use serde::Serialize;
use serde_json::{json, Value};
use snet_apu::{
    analysis::{self, TagInfo, TagMap, XrefEntry, XrefMatch},
    faceplate::{self, FaceplateTarget, PinBinding, TargetKind},
    ApuOptions,
};
use snet_protocol::{
    history::HdbConfig,
    io_design::IoDesign,
    project::parse_station_directory,
    project_files::plain_of,
    rdb_files::{Conversion, DevLegacyRecord, DevV1Record},
    ProjectPoint,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

mod cache;
mod diagnostics;
mod process;
pub use process::drawing_graph;
pub use cache::IndexCache;
type Key = (u8, u16);

#[derive(Serialize, Debug)]
struct Entry {
    point: ProjectPoint,
    conversion: Option<Conversion>,
    hardware: Option<Channel>,
    history: Vec<Value>,
    algorithm: Option<XrefEntry>,
    #[serde(skip)]
    loops: Vec<usize>,
}

#[derive(Serialize, Debug)]
struct Channel {
    board: Option<&'static str>,
    kind: &'static str,
    signal: String,
}

#[derive(Serialize, Debug)]
struct Finding {
    station: Option<u8>,
    severity: String,
    rule: String,
    tags: Vec<String>,
    message: String,
    kind: String,
}
#[derive(Default)]
pub struct ProjectIndex {
    stations: Vec<Value>,
    entries: BTreeMap<Key, Entry>,
    names: BTreeMap<String, Vec<Key>>,
    loops: Vec<(u8, FaceplateTarget)>,
    pictures: PictureIndex,
    findings: Vec<Finding>,
    warnings: Vec<String>,
}

fn key_name(tag: &str) -> String {
    tag.trim().to_ascii_uppercase()
}
fn point_binding(binding: &PinBinding) -> Option<u16> {
    match binding {
        PinBinding::Point(p)
        | PinBinding::Wire {
            origin: Some(p), ..
        } => u16::try_from(p.reference).ok(),
        _ => None,
    }
}
fn pin(t: &FaceplateTarget, name: &str) -> Option<u16> {
    point_binding(&t.pin(name)?.binding)
}
fn conversion(p: &ProjectPoint) -> Option<Conversion> {
    let raw = p.raw_dev.clone()?;
    match raw.len() {
        68 => DevV1Record { raw }.conversion(),
        64 => DevLegacyRecord { raw }.conversion(),
        _ => None,
    }
}
fn family(tag: &str) -> &str {
    tag.split('_').next().unwrap_or(tag)
}

impl ProjectIndex {
    pub fn build(root: &Path, system: Option<&Path>) -> Result<Self, String> {
        let mut index = Self::catalogs(root, system)?;
        let mut tags = BTreeMap::new();
        for (tag, keys) in &index.names {
            let unit = if keys.len() == 1 {
                index.entries[&keys[0]]
                    .point
                    .unit
                    .clone()
                    .unwrap_or_default()
            } else {
                index.warnings.push(format!(
                    "Ambiguous picture tag {tag}: {} point definitions",
                    keys.len()
                ));
                String::new()
            };
            tags.insert(tag.clone(), unit);
        }
        index.history_config(root);
        index.algorithms(root, system, &mut tags);
        index.pictures = picture_index::build(root, &tags);
        index.warnings.append(&mut index.pictures.warnings);
        index.finish(root, system);
        Ok(index)
    }

    /// Load only point and hardware associations for a one-shot history query.
    pub fn catalogs(root: &Path, system: Option<&Path>) -> Result<Self, String> {
        if !root.join("ProjectCfg.cfg").is_file() {
            return Err("ProjectCfg.cfg missing".into());
        }
        let units = system.map(|s| s.join("unit_0.ut")).filter(|p| p.is_file());
        let mut index = Self::default();
        for station in 0..63 {
            let folder = format!("Data{:02}", station + 1);
            let dir = root.join(&folder);
            if !dir.join("rdb/base.db").is_file() {
                continue;
            }
            let catalog = match parse_station_directory(root, station, units.as_deref()) {
                Ok(c) => c,
                Err(e) => {
                    index.warnings.push(format!("{folder} catalog: {e}"));
                    if units.is_none() {
                        continue;
                    }
                    match parse_station_directory(root, station, None) {
                        Ok(c) => c,
                        Err(_) => continue,
                    }
                }
            };
            index.stations.push(json!({"station":station,"name":catalog.station_name,"project_id":catalog.wire_project_id,"fingerprint":catalog.fingerprint,"points":catalog.points.len()}));
            let design = if station == 62 {
                None
            } else {
                match fs::read(dir.join("cfg/DesignIO.cfg"))
                    .map_err(|e| e.to_string())
                    .and_then(|b| IoDesign::parse(&b).map_err(|e| e.to_string()))
                {
                    Ok(d) => Some(d),
                    Err(e) => {
                        index.warnings.push(format!("{folder} hardware: {e}"));
                        None
                    }
                }
            };
            let mut links = Vec::new();
            for point in catalog.points {
                let key = (station, point.packed_index);
                let tag = key_name(&point.tag);
                let mut hardware = None;
                if let (Some(slot), Some(channel)) = (point.module_address, point.channel) {
                    links.push(ChannelLink {
                        slot,
                        channel,
                        tag: point.tag.clone(),
                        comment: point.comment.clone(),
                        value_type: point.value_type,
                        range: point.engineering_low.zip(point.engineering_high),
                    });
                    if let Some(m) = design
                        .as_ref()
                        .and_then(|d| d.modules.iter().find(|m| m.slot == slot))
                    {
                        hardware = channel_rows(m, &[])
                            .into_iter()
                            .find(|c| c.channel == channel)
                            .map(|c| Channel {
                                board: m.board,
                                kind: c.kind,
                                signal: c.signal,
                            });
                    }
                }
                if index.entries.contains_key(&key) {
                    return Err(format!("{folder}: duplicate packed_index {}", key.1));
                }
                index.names.entry(tag).or_default().push(key);
                let conversion = conversion(&point);
                index.entries.insert(
                    key,
                    Entry {
                        point,
                        conversion,
                        hardware,
                        history: vec![],
                        algorithm: None,
                        loops: vec![],
                    },
                );
            }
            if let Some(design) = design {
                for problem in check_links(&design, &links) {
                    let affected = links
                        .iter()
                        .filter(|l| Some(l.slot) == problem.slot && problem.text.contains(&l.tag))
                        .map(|l| l.tag.clone())
                        .collect();
                    index.issue(
                        Some(station),
                        "warning",
                        "hardware-link",
                        affected,
                        problem.text,
                        "hardware",
                    );
                }
            }
        }
        if index.entries.is_empty() {
            return Err(format!(
                "no readable point catalog: {}",
                index.warnings.join(", ")
            ));
        }
        Ok(index)
    }

    fn finish(&mut self, root: &Path, system: Option<&Path>) {
        for warning in &mut self.warnings {
            for path in [Some(root), system]
                .into_iter()
                .flatten()
                .filter(|p| !p.as_os_str().is_empty())
            {
                *warning = warning.replace(path.to_string_lossy().as_ref(), "<directory>");
            }
        }
        self.audit_points();
        for issue in std::mem::take(&mut self.pictures.issues) {
            self.issue(
                None,
                &issue.severity,
                "picture-binding",
                vec![issue.tag],
                format!("{}: {}", issue.picture, issue.message),
                "picture",
            );
        }
    }

    fn history_config(&mut self, root: &Path) {
        for n in 1..=63 {
            let data = format!("Data{n:02}");
            let file = root.join(&data).join("his/hdb.cfg");
            if !file.is_file() {
                continue;
            }
            let parsed = fs::read(file)
                .map_err(|e| e.to_string())
                .and_then(|b| plain_of(&b).map_err(|e| e.to_string()))
                .and_then(|b| HdbConfig::parse(&b).map_err(|e| e.to_string()));
            match parsed {
                Err(e) => self.warnings.push(format!("{data} history: {e}")),
                Ok(c) => {
                    for p in &c.points {
                        if let Some(e) = self.entries.get_mut(&(p.station, p.packed_index)) {
                            let seconds = c.slot_seconds(p);
                            e.history.push(json!({"data":data,"group":p.group,"period_seconds":seconds,"qs_follow":p.qs_follow(),"precision":p.precision}));
                        }
                    }
                }
            }
        }
    }

    fn algorithms(
        &mut self,
        root: &Path,
        system: Option<&Path>,
        tags: &mut BTreeMap<String, String>,
    ) {
        let options = ApuOptions {
            system_dir: system.map(Path::to_owned),
            platform: Some(100),
        };
        let report = match snet_apu::inspect_project(root, &options) {
            Ok(r) => r,
            Err(e) => {
                self.warnings.push(format!("APU: {e}"));
                return;
            }
        };
        if report.library.is_none() {
            self.warnings
                .push("System library unavailable; block identification may be incomplete".into())
        }
        for d in report.datasets {
            let Some(s) = d
                .directory
                .split(['/', '\\'])
                .next()
                .and_then(|v| v.strip_prefix("Data"))
                .and_then(|v| v.parse::<u8>().ok())
                .and_then(|n| n.checked_sub(1))
            else {
                continue;
            };
            let map: TagMap = self
                .entries
                .range((s, 0)..=(s, u16::MAX))
                .map(|((_, i), e)| {
                    let p = &e.point;
                    (
                        u32::from(*i),
                        TagInfo {
                            tag: p.tag.clone(),
                            comment: p.comment.clone().unwrap_or_default(),
                            engineering_low: p.engineering_low,
                            engineering_high: p.engineering_high,
                        },
                    )
                })
                .collect();
            if map.is_empty() {
                continue;
            }
            for x in analysis::xref(
                &d.document,
                Some(&map),
                &[String::new()],
                XrefMatch::Contains,
            ) {
                if let Ok(i) = u16::try_from(x.reference) {
                    if let Some(e) = self.entries.get_mut(&(s, i)) {
                        e.algorithm = Some(x)
                    }
                }
            }
            for finding in analysis::lint(&d.document, Some(&map)) {
                let targets = self
                    .entries
                    .range((s, 0)..=(s, u16::MAX))
                    .filter_map(|(_, e)| {
                        let x = e.algorithm.as_ref()?;
                        x.reads
                            .iter()
                            .chain(&x.writes)
                            .any(|h| h.pou == finding.pou && h.block == finding.block)
                            .then(|| e.point.tag.clone())
                    })
                    .collect();
                self.issue(
                    Some(s),
                    if finding.severity == analysis::Severity::Warn {
                        "warning"
                    } else {
                        "review"
                    },
                    finding.rule,
                    targets,
                    format!("{} #{} {}", finding.pou, finding.block, finding.message),
                    if finding.rule.starts_with("pid-") {
                        "pid"
                    } else {
                        "apu"
                    },
                );
            }
            for t in faceplate::enumerate(&d.document, Some(&map)).targets {
                let id = self.loops.len();
                for p in &t.pins {
                    if let Some(e) =
                        point_binding(&p.binding).and_then(|i| self.entries.get_mut(&(s, i)))
                    {
                        if e.loops.last() != Some(&id) {
                            e.loops.push(id)
                        }
                    }
                }
                tags.insert(symbol(s, &t), String::new());
                self.loops.push((s, t));
            }
        }
    }
    fn issue(
        &mut self,
        station: Option<u8>,
        severity: &str,
        rule: &str,
        tags: Vec<String>,
        message: String,
        kind: &str,
    ) {
        self.findings.push(Finding {
            station,
            severity: severity.into(),
            rule: rule.into(),
            tags,
            message,
            kind: kind.into(),
        });
    }

    fn audit_points(&mut self) {
        let mut issues = Vec::new();
        let mut aliases: BTreeMap<(u8, String), Vec<String>> = BTreeMap::new();
        for (&(s, _), entry) in &self.entries {
            let p = &entry.point;
            let tag = key_name(&p.tag);
            if tag.starts_with("FIQ") || tag.starts_with("FICQ") {
                aliases
                    .entry((s, tag.replacen("FICQ", "FIQ", 1)))
                    .or_default()
                    .push(p.tag.clone());
            }
            if let Some(h) = &entry.hardware {
                if h.kind == "AI"
                    && entry.conversion.is_none()
                    && (tag.starts_with("LI") || tag.starts_with("FI"))
                {
                    issues.push((
                        s,
                        "review",
                        "conversion-disabled",
                        vec![p.tag.clone()],
                        format!(
                            "{} AI {:?}.{:?} {} 未开启工程转换，核对仪表输出与工程单位",
                            p.tag,
                            p.module_address.unwrap(),
                            p.channel.unwrap(),
                            h.signal
                        ),
                        "hardware",
                    ));
                }
            }
            if let Some(c) = entry.conversion {
                if c.low >= c.high || ![c.low, c.high, c.k1, c.k2].iter().all(|v| v.is_finite()) {
                    issues.push((
                        s,
                        "error",
                        "invalid-conversion",
                        vec![p.tag.clone()],
                        format!("{} 工程量程或系数无效", p.tag),
                        "hardware",
                    ));
                }
            }
        }
        for ((s, _), tags) in aliases {
            if tags.len() > 1 {
                issues.push((
                    s,
                    "review",
                    "similar-tags",
                    tags,
                    "同编号流量点并存，请确认控制和显示用途".into(),
                    "hardware",
                ))
            }
        }
        for (s, t) in &self.loops {
            if t.kind != TargetKind::Pid1 {
                continue;
            }
            let entry = |name| pin(t, name).and_then(|i| self.entries.get(&(*s, i)));
            let pv = entry("PV");
            let q = entry("Q");
            let tags: Vec<_> = pv
                .into_iter()
                .chain(q)
                .map(|e| e.point.tag.clone())
                .collect();
            let label = format!("{} #{}", t.program, t.block);
            if let Some(e) = pv {
                if q.is_some_and(|out| out.point.packed_index == e.point.packed_index) {
                    issues.push((
                        *s,
                        "error",
                        "pid-pv-is-output",
                        tags.clone(),
                        format!("{label} PV 与 Q 绑定同一点"),
                        "pid",
                    ));
                }
                if e.hardware.as_ref().is_some_and(|h| h.kind == "AO") {
                    issues.push((
                        *s,
                        "warning",
                        "pid-pv-on-ao",
                        tags.clone(),
                        format!("{label} PV 来自 AO，请核对测量反馈"),
                        "pid",
                    ));
                }
            }
            if let Some(out) = q {
                for (name, bound, label_cn) in [
                    ("MH", out.point.engineering_high, "上限"),
                    ("ML", out.point.engineering_low, "下限"),
                ] {
                    if let (Some(PinBinding::Constant { value: Some(limit) }), Some(bound)) =
                        (t.pin(name).map(|p| &p.binding), bound)
                    {
                        if (*limit - f64::from(bound)).abs() > 1e-4 {
                            issues.push((*s,"review","pid-output-limit",tags.clone(),
                                format!("{label} {name}={limit}，输出量程{label_cn}={bound}，确认工艺限幅"),"pid"));
                        }
                    }
                }
            }
        }
        for (s, severity, rule, tags, msg, kind) in issues {
            self.issue(Some(s), severity, rule, tags, msg, kind)
        }
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Point names as written in the station catalogs; do not infer roles from them.
    pub fn point_names(&self) -> impl Iterator<Item = &str> {
        self.entries.values().map(|e| e.point.tag.as_str())
    }

    pub fn summary(&self) -> Value {
        json!({"schema_version":1,"stations":self.stations,"points":self.entries.len(),"faceplates":self.loops.len(),"picture_references":self.pictures.refs.len(),"issues":self.findings.len(),"warnings":self.warnings})
    }

    fn matches(&self, tag: &str, station: Option<u8>) -> Result<Vec<Key>, String> {
        let name = key_name(tag);
        if name.is_empty() {
            return Err("tag is required".into());
        }
        let prefix = format!("{name}_");
        let keys: Vec<_> = self
            .names
            .range(name.clone()..)
            .take_while(|(n, _)| n.starts_with(&name))
            .filter(|(n, _)| **n == name || n.starts_with(&prefix))
            .flat_map(|(_, keys)| keys)
            .filter(|(s, _)| station.is_none_or(|id| *s == id))
            .copied()
            .collect();
        if keys.is_empty() {
            Err(format!("no matching point or device: {tag}"))
        } else {
            Ok(keys)
        }
    }

    fn related(&self, keys: &[Key]) -> (BTreeSet<String>, BTreeSet<usize>) {
        let mut names = BTreeSet::new();
        let mut loops = BTreeSet::new();
        for k in keys {
            let e = &self.entries[k];
            names.insert(key_name(&e.point.tag));
            for &i in &e.loops {
                let (station, t) = &self.loops[i];
                loops.insert(i);
                names.insert(symbol(*station, t));
            }
        }
        (names, loops)
    }

    pub fn find(&self, tag: &str, station: Option<u8>) -> Result<Vec<&PictureRef>, String> {
        let keys = self.matches(tag, station)?;
        let (names, _) = self.related(&keys);
        Ok(self
            .pictures
            .refs
            .iter()
            .filter(|r| names.contains(&r.tag))
            .collect())
    }

    /// Reverse lookup for a scene selection. Raw picture references have no station;
    /// filter the candidate point definitions, never silently pick a same-name point.
    pub fn picture_evidence(
        &self,
        picture: &str,
        paths: &BTreeSet<&str>,
        station: Option<u8>,
    ) -> Value {
        let references: Vec<_> = self
            .pictures
            .refs
            .iter()
            .filter(|r| r.picture == picture && paths.contains(r.object_path.as_str()))
            .collect();
        let tags: BTreeSet<_> = references.iter().map(|r| r.tag.as_str()).collect();
        let keys: Vec<_> = tags
            .iter()
            .filter_map(|tag| self.names.get(*tag))
            .flatten()
            .filter(|(s, _)| station.is_none_or(|selected| selected == *s))
            .copied()
            .collect();
        let points: Vec<_> = keys.iter().map(|key| &self.entries[key].point).collect();
        let (_, related) = self.related(&keys);
        let faceplates: Vec<_> = self
            .loops
            .iter()
            .enumerate()
            .filter_map(|(i, (s, target))| {
                if station.is_some_and(|selected| selected != *s) {
                    return None;
                }
                let name = symbol(*s, target);
                (related.contains(&i) || tags.contains(name.as_str())).then(|| {
                    json!({
                        "station": s, "symbol": name, "program": target.program,
                        "block": target.block, "kind": target.kind, "pins": target.pins
                    })
                })
            })
            .collect();
        json!({"available":true,"references":references,"points":points,"faceplates":faceplates,"warnings":self.warnings})
    }

    pub fn picture_report(
        &self,
        root: &Path,
        tag: &str,
        station: Option<u8>,
        picture: Option<&str>,
        include_svg: bool,
    ) -> Result<Value, String> {
        let mut refs = self.find(tag, station)?;
        if let Some(name) = picture {
            refs.retain(|r| r.picture == name);
            if refs.is_empty() {
                return Err("no matching picture references".into());
            }
        }
        let mut report = json!({"tag":tag,"references":refs,"coverage":self.summary()});
        if include_svg {
            let name = picture.ok_or("a picture key is required for SVG")?;
            report["svg"] = json!(picture_index::marked(root, name, &refs)?);
        }
        Ok(report)
    }

    pub fn trace(&self, tag: &str, station: Option<u8>) -> Result<Value, String> {
        let keys = self.matches(tag, station)?;
        let (names, loops) = self.related(&keys);
        let points: Vec<_> = keys.iter().map(|k| &self.entries[k]).collect();
        let refs: Vec<_> = self
            .pictures
            .refs
            .iter()
            .filter(|r| names.contains(&r.tag))
            .collect();
        let findings: Vec<_> = self
            .findings
            .iter()
            .filter(|f| station.is_none() || f.station.is_none() || f.station == station)
            .filter(|f| f.tags.iter().any(|t| names.contains(&key_name(t))))
            .collect();
        let targets:Vec<_>=loops.into_iter().map(|i|{
            let (station,t)=&self.loops[i];
            json!({"station":station,"symbol":symbol(*station,t),"program":t.program,"block":t.block,"kind":t.kind,"pins":t.pins})
        }).collect();
        Ok(
            json!({"schema_version":1,"tag":tag,"points":points,"faceplates":targets,"pictures":refs,"issues":findings,"warnings":self.warnings}),
        )
    }

    pub fn audit(&self, kind: Option<&str>, station: Option<u8>) -> Result<Value, String> {
        let kind = kind.unwrap_or("all");
        if !matches!(
            kind,
            "all" | "pid" | "valve" | "motor" | "hardware" | "picture" | "apu"
        ) {
            return Err("invalid audit kind".into());
        }
        let mut families = BTreeSet::new();
        let mut count = 0;
        for (s, t) in &self.loops {
            if station.is_some_and(|n| n != *s) {
                continue;
            }
            let valve = matches!(t.kind, TargetKind::ValveBlock | TargetKind::Dvdrv)
                || t.kind == TargetKind::Pid1
                    && pin(t, "Q")
                        .and_then(|i| self.entries.get(&(*s, i)))
                        .is_some_and(|e| valve_name(&e.point.tag));
            if kind == "all"
                || kind == "pid" && t.kind == TargetKind::Pid1
                || kind == "valve" && valve
                || kind == "motor" && matches!(t.kind, TargetKind::MotorBlock | TargetKind::Mvdrv)
            {
                count += 1;
                for p in &t.pins {
                    if let Some(e) =
                        point_binding(&p.binding).and_then(|i| self.entries.get(&(*s, i)))
                    {
                        families.insert((*s, key_name(family(&e.point.tag))));
                    }
                }
            }
        }
        let issues: Vec<_> = self
            .findings
            .iter()
            .filter(|f| station.is_none() || f.station.is_none() || f.station == station)
            .filter(|f| {
                kind == "all"
                    || f.kind == kind
                    || f.tags.iter().any(|tag| {
                        kind == "valve" && valve_name(tag)
                            || families.iter().any(|(s, n)| {
                                f.station.is_none_or(|id| id == *s) && *n == key_name(family(tag))
                            })
                    })
            })
            .collect();
        Ok(
            json!({"schema_version":1,"kind":kind,"station":station,"targets":count,"issue_count":issues.len(),"issues":issues,"coverage":self.summary()}),
        )
    }

    pub fn history(
        &self,
        root: &Path,
        tags: &[String],
        module: Option<u8>,
        mut options: history_analysis::Options,
    ) -> Result<Value, String> {
        let mut keys = BTreeSet::new();
        if tags.is_empty() && module.is_none() {
            return Err("specify at least one point or module".into());
        }
        for tag in tags {
            let mut found = false;
            for k in self.names.get(&key_name(tag)).into_iter().flatten() {
                if options.station.is_none_or(|s| s == k.0)
                    && module.is_none_or(|m| self.entries[k].point.module_address == Some(m))
                {
                    keys.insert(*k);
                    found = true
                }
            }
            if !found {
                return Err(format!("point not found in selection: {tag}"));
            }
        }
        if tags.is_empty() {
            keys.extend(
                self.entries
                    .iter()
                    .filter(|((s, _), e)| {
                        options.station.is_none_or(|id| id == *s)
                            && e.point.module_address == module
                    })
                    .map(|(k, _)| *k),
            );
        }
        if keys.is_empty() {
            return Err("no linked points for module".into());
        }
        options.points = keys
            .iter()
            .map(|&(station, packed_index)| history_analysis::Point {
                station,
                packed_index,
            })
            .collect();
        let mut report = history_analysis::run_with_channels(root, &options, |key| {
            let point = &self.entries.get(&key)?.point;
            Some((point.module_address?, point.channel?))
        })?;
        report["schema_version"] = json!(1);
        if let Some(rows) = report["points"].as_array_mut() {
            for row in rows {
                if let (Some(s), Some(i)) = (row["station"].as_u64(), row["packed_index"].as_u64())
                {
                    let key = (s as u8, i as u16);
                    if let Some(e) = self.entries.get(&key) {
                        row["tag"] = json!(e.point.tag);
                        row["module"] = json!(e.point.module_address);
                        row["channel"] = json!(e.point.channel);
                        keys.remove(&key);
                    }
                }
            }
        }
        report["unreturned_points"] = json!(keys
            .iter()
            .map(|k| json!({"station":k.0,"tag":self.entries[k].point.tag}))
            .collect::<Vec<_>>());
        Ok(report)
    }
}
fn symbol(station: u8, t: &FaceplateTarget) -> String {
    format!("S{station}_{:X}_{:X}", t.program_number, t.block)
}
fn valve_name(tag: &str) -> bool {
    let name = key_name(tag);
    ["LV", "TV", "FV", "PV", "XV", "HV"].iter().any(|p| {
        name.strip_prefix(p)
            .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_apu::faceplate::{PinInfo, PointRef, VendorFaceplate};
    #[test]
    fn pid_audit_includes_valve_output_and_limit_evidence() {
        let mut index = ProjectIndex::default();
        let point = crate::points::model::fixtures::point(
            "LV01",
            7,
            snet_protocol::ProjectValueType::Float32,
        );
        index.entries.insert(
            (0, 7),
            Entry {
                point,
                conversion: None,
                hardware: Some(Channel {
                    board: None,
                    kind: "AO",
                    signal: "4..20".into(),
                }),
                history: vec![],
                algorithm: None,
                loops: vec![0],
            },
        );
        index.names.insert("LV01".into(), vec![(0, 7)]);
        let binding = PinBinding::Point(PointRef {
            reference: 7,
            tag: Some("LV01".into()),
            comment: None,
            attribute: 0,
            station: 0,
            point: 7,
        });
        let pin = |name: &str, binding| PinInfo {
            name: name.to_owned(),
            index: 0,
            output: name == "Q",
            struct_pin: None,
            negated: false,
            binding,
        };
        let t = FaceplateTarget {
            kind: TargetKind::Pid1,
            program: "PRG001".into(),
            program_number: 10,
            block: 12,
            label: String::new(),
            function_block: None,
            primary_tag: None,
            pins: vec![
                pin("PV", binding.clone()),
                pin("Q", binding),
                pin("MH", PinBinding::Constant { value: Some(50.0) }),
                pin("ML", PinBinding::Constant { value: Some(25.0) }),
            ],
            faceplate: VendorFaceplate {
                supported: true,
                template_id: None,
                bindable: false,
                issues: vec![],
            },
            operations: vec![],
            unmapped: vec![],
        };
        index.loops.push((0, t));
        for name in ["Data63/A", "Data63/B"] {
            index.pictures.refs.push(PictureRef {
                tag: "LV01".into(),
                picture: name.into(),
                object_path: "0".into(),
                object_id: Some(1),
                kind: 0,
                x: None,
                y: None,
                source: "link".into(),
                expression: "LV01".into(),
                popups: vec![],
            });
        }
        let report = |name| index.picture_report(Path::new("."), "LV01", None, name, false);
        assert_eq!(
            report(None).unwrap()["references"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let filtered = report(Some("Data63/B")).unwrap();
        assert_eq!(filtered["references"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["references"][0]["picture"], "Data63/B");
        assert!(report(Some("Data63/C")).is_err());
        index.audit_points();
        let report = index.audit(Some("valve"), None).unwrap();
        assert_eq!(report["targets"], 1);
        assert_eq!(report["issue_count"], 4);
        assert!(report["issues"][3]["message"]
            .as_str()
            .unwrap()
            .contains("ML=25"));
        assert_eq!(report["issues"][0]["rule"], "pid-pv-is-output");
        assert_eq!(report["issues"][1]["rule"], "pid-pv-on-ao");
        assert_eq!(report["issues"][2]["severity"], "review");
        let trace = index.trace("lv01", None).unwrap();
        assert_eq!(trace["faceplates"][0]["symbol"], "S0_A_C");
        assert_eq!(trace["issues"], report["issues"]);
    }
}
