//! Evidence graph from pictures, record points, APU reads/writes and panels.
//! Actions are facts only: nothing is executed and scripts are never echoed.
use super::*;
use crate::picture_analysis::Snapshot;
use snet_apu::faceplate::WriteStep;

#[derive(Default)]
struct Edge {
    status: String,
    evidence: Vec<Value>,
}
#[derive(Default)]
struct Builder<'a> {
    index: Option<&'a ProjectIndex>,
    nodes: BTreeMap<String, Value>,
    edges: BTreeMap<(String, String, String), Edge>,
    warnings: BTreeSet<String>,
    relevant: BTreeSet<Key>,
    used_loops: BTreeSet<usize>,
}
fn rank(s: &str) -> u8 {
    match s {
        "resolved" => 0,
        "ambiguous" => 3,
        "unresolved" => 2,
        _ => 1,
    }
}
fn point_key(key: Key) -> String {
    format!("point:{}:{}", key.0, key.1)
}
fn faceplate_key(station: u8, target: &FaceplateTarget) -> String {
    format!("faceplate:{}", symbol(station, target))
}
impl<'a> Builder<'a> {
    fn node(&mut self, key: &str, kind: &str, mut fields: Value) {
        if self.nodes.contains_key(key) {
            return;
        }
        if let Some(map) = fields.as_object_mut() {
            map.insert("key".into(), json!(key));
            map.insert("kind".into(), json!(kind));
        }
        self.nodes.insert(key.to_owned(), fields);
    }
    fn edge(&mut self, from: &str, to: &str, kind: &str, status: &str, ev: Value) {
        debug_assert!(self.nodes.contains_key(from) && self.nodes.contains_key(to));
        let key = (from.into(), to.into(), kind.into());
        let e = self.edges.entry(key).or_insert_with(|| Edge {
            status: status.into(),
            evidence: vec![],
        });
        if rank(status) > rank(&e.status) {
            e.status = status.into();
        }
        e.evidence.push(ev);
    }
    fn add_point(&mut self, index: &ProjectIndex, key: Key) {
        let Some(e) = index.entries.get(&key) else {
            return;
        };
        let f = json!({"station": key.0, "packed_index": key.1, "tag": &e.point.tag});
        self.node(&point_key(key), "point", f);
    }
    fn add_faceplate(&mut self, station: u8, target: &FaceplateTarget) {
        let f = json!({"station": station, "symbol": symbol(station, target),
            "program": &target.program, "block": target.block, "panel_kind": target.kind});
        self.node(&faceplate_key(station, target), "faceplate", f);
    }
    fn reference(&mut self, from: &str, raw: &str, kind: &str, ev: Value) {
        let Some(index) = self.index else { return };
        let Some(resolved) = resolve_ref(index, raw) else {
            self.warnings.insert(format!("unresolved {kind}: {raw}"));
            return;
        };
        let status = |n: usize| if n > 1 { "ambiguous" } else { "resolved" };
        match resolved {
            Resolved::Points(keys) => {
                let (s, n) = (status(keys.len()), keys.len());
                if n > 1 {
                    self.warnings.insert(format!("ambiguous point {raw}: {n}"));
                }
                for key in keys {
                    self.add_point(index, key);
                    self.relevant.insert(key);
                    self.edge(from, &point_key(key), kind, s, ev.clone());
                }
            }
            Resolved::Faceplates(ids) => {
                let (s, n) = (status(ids.len()), ids.len());
                if n > 1 {
                    self.warnings
                        .insert(format!("ambiguous faceplate {raw}: {n}"));
                }
                for id in ids {
                    let (station, target) = &index.loops[id];
                    self.add_faceplate(*station, target);
                    self.used_loops.insert(id);
                    let to = faceplate_key(*station, target);
                    self.edge(from, &to, kind, s, ev.clone());
                }
            }
        }
    }
    fn picture_action(
        &mut self,
        scenes: &[Snapshot],
        from: &str,
        name: &str,
        kind: &str,
        ev: Value,
    ) {
        let needle = format!("/{}", name.to_ascii_lowercase());
        let mut matches: Vec<_> = scenes
            .iter()
            .filter(|s| {
                let key = s.key.to_ascii_lowercase();
                key == name.to_ascii_lowercase() || key.ends_with(&needle)
            })
            .map(|s| s.key.clone())
            .collect();
        matches.sort();
        matches.dedup();
        if matches.is_empty() {
            let key = format!("picture:{name}");
            self.node(&key, "picture", json!({"picture": name, "loaded": false}));
            self.edge(from, &key, kind, "external", ev);
            return;
        }
        let s = if matches.len() > 1 {
            "ambiguous"
        } else {
            "resolved"
        };
        if matches.len() > 1 {
            let n = matches.len();
            self.warnings
                .insert(format!("ambiguous picture {name}: {n}"));
        }
        for picture in matches {
            let key = format!("picture:{picture}");
            self.node(
                &key,
                "picture",
                json!({"picture": &picture, "loaded": true}),
            );
            self.edge(from, &key, kind, s, ev.clone());
        }
    }
    fn finish(self) -> Value {
        let edges = self
            .edges
            .into_iter()
            .map(|((from, to, kind), mut e)| {
                e.evidence.sort_by_cached_key(|v| v.to_string());
                e.evidence.dedup();
                json!({"from": from, "to": to, "kind": kind,
                "status": e.status, "evidence": e.evidence})
            })
            .collect::<Vec<_>>();
        json!({"schema_version": 1, "nodes": self.nodes.into_values().collect::<Vec<_>>(),
            "edges": edges, "warnings": self.warnings.into_iter().collect::<Vec<_>>()})
    }
}

enum Resolved {
    Points(Vec<Key>),
    Faceplates(Vec<usize>),
}
fn popup_symbol(s: &str) -> Option<(u8, u32, u32)> {
    let mut p = s.strip_prefix('S')?.split('_');
    let station = p.next()?.parse().ok()?;
    let program = u32::from_str_radix(p.next()?, 16).ok()?;
    let block = u32::from_str_radix(p.next()?, 16).ok()?;
    p.next().is_none().then_some((station, program, block))
}
fn resolve_ref(index: &ProjectIndex, raw: &str) -> Option<Resolved> {
    let raw = raw.trim();
    let attr_ok =
        |a: &str| !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    // A dot may itself be part of a complete catalog name.
    if let Some(keys) = index.names.get(&key_name(raw)) {
        let mut keys = keys.clone();
        keys.sort();
        keys.dedup();
        if !keys.is_empty() {
            return Some(Resolved::Points(keys));
        }
    }
    let base = raw
        .rsplit_once('.')
        .filter(|(b, a)| !b.is_empty() && attr_ok(a))
        .map_or(raw, |(b, _)| b);
    if base.is_empty() {
        return None;
    }
    if let Some((s, p, b)) = popup_symbol(base) {
        let ids: Vec<_> = index
            .loops
            .iter()
            .enumerate()
            .filter(|(_, (st, t))| *st == s && t.program_number == p && t.block == b)
            .map(|(i, _)| i)
            .collect();
        if !ids.is_empty() {
            return Some(Resolved::Faceplates(ids));
        }
    }
    let name = key_name(base);
    if let Some(keys) = index.names.get(&name) {
        let mut keys = keys.clone();
        keys.sort();
        keys.dedup();
        if !keys.is_empty() {
            return Some(Resolved::Points(keys));
        }
    }
    let ids: Vec<_> = index
        .loops
        .iter()
        .enumerate()
        .filter(|(_, (s, t))| key_name(&symbol(*s, t)) == name)
        .map(|(i, _)| i)
        .collect();
    (!ids.is_empty()).then_some(Resolved::Faceplates(ids))
}
fn step_key(index: &ProjectIndex, loop_station: u8, step: &WriteStep) -> Option<Key> {
    let r = step.point.reference;
    let (s, packed) = if r >= 0x0100_0000 {
        (((r >> 16) & 0x3F) as u8, u16::try_from(r & 0xFFFF).ok()?)
    } else {
        (loop_station, u16::try_from(r).ok()?)
    };
    index
        .entries
        .contains_key(&(s, packed))
        .then_some((s, packed))
}

fn build_graph(scenes: &[Snapshot], index: Option<&ProjectIndex>) -> Value {
    let mut b = Builder {
        index,
        ..Default::default()
    };
    if let Some(index) = index {
        b.warnings.extend(index.warnings().iter().cloned());
    }
    for scene in scenes {
        let containers: BTreeSet<_> = scene
            .objects
            .iter()
            .filter(|o| matches!(o.kind, 100 | 103))
            .map(|o| o.path.as_str())
            .collect();
        for obj in &scene.objects {
            let key = crate::picture_analysis::object_key(&scene.key, &obj.path);
            b.node(
                &key,
                "picture_object",
                json!({"picture": &scene.key,
                "path": &obj.path, "object": obj.id, "object_kind": obj.kind, "name": obj.name, "bounds": obj.bounds}),
            );
            if let Some((parent, _)) = obj.path.rsplit_once('/') {
                let group = crate::picture_analysis::object_key(&scene.key, parent);
                if containers.contains(parent) && b.nodes.contains_key(&group) {
                    b.edge(
                        &group,
                        &key,
                        "contains",
                        "resolved",
                        json!({"picture":scene.key,"path":obj.path}),
                    );
                }
            }
            if index.is_some() {
                if let Some(tag) = obj.widget_tag.as_deref().filter(|s| !s.trim().is_empty()) {
                    let ev = json!({"picture": &scene.key, "path": &obj.path,
                        "source": "widget", "tag": tag});
                    b.reference(&key, tag, "display_reference", ev);
                }
                for link in &obj.links {
                    // Raw link records contain table values, scripts and attribute names:
                    // token matches there are not evidence of a direct point binding.
                    if link["script_type"] != "single_point" {
                        continue;
                    }
                    let Some(expr) = link["expression"].as_str().filter(|s| !s.trim().is_empty())
                    else {
                        continue;
                    };
                    let ev = json!({"picture":scene.key,"path":obj.path,"source":"link","property":link["property"],"expression":expr});
                    b.reference(&key, expr, "display_reference", ev);
                }
            }
            for (ei, e) in obj.events.iter().enumerate() {
                let kind = e["kind"].as_str().unwrap_or("unknown");
                for (ai, action) in e["actions"].as_array().into_iter().flatten().enumerate() {
                    let op = &action["op"];
                    let atype = op["type"].as_str().unwrap_or("");
                    let mut ev = json!({"picture": &scene.key, "path": &obj.path,
                        "event": ei, "action": ai, "action_type": atype});
                    if atype == "assign" {
                        let target = op["target"]
                            .as_str()
                            .or_else(|| action["target"].as_str())
                            .filter(|s| !s.trim().is_empty());
                        if let (Some(_), Some(t)) = (index, target) {
                            ev["target"] = json!(t);
                            ev["event_kind"] = json!(kind);
                            b.reference(&key, t, "control_target", ev);
                        }
                    } else if matches!(
                        atype,
                        "open_picture" | "open_gallery_window" | "close_picture"
                    ) {
                        let target = op["name"]
                            .as_str()
                            .or_else(|| action["target"].as_str())
                            .filter(|s| !s.trim().is_empty());
                        if let Some(t) = target {
                            ev["target"] = json!(t);
                            let k = if atype == "close_picture" {
                                "closes_picture"
                            } else {
                                "opens_picture"
                            };
                            b.picture_action(scenes, &key, t, k, ev);
                        }
                    }
                }
            }
        }
    }
    let Some(index) = index else {
        return b.finish();
    };
    let mut selected = b.used_loops.clone();
    for (i, (station, target)) in index.loops.iter().enumerate() {
        let touches = target.pins.iter().any(|p| {
            point_binding(&p.binding).is_some_and(|n| b.relevant.contains(&(*station, n)))
        }) || target
            .operations
            .iter()
            .flat_map(|o| &o.steps)
            .any(|s| step_key(index, *station, s).is_some_and(|k| b.relevant.contains(&k)));
        if touches {
            selected.insert(i);
        }
    }
    for i in selected {
        let (station, target) = &index.loops[i];
        let station = *station;
        let (fk, sym) = (faceplate_key(station, target), symbol(station, target));
        b.add_faceplate(station, target);
        for pin in &target.pins {
            let Some(n) = point_binding(&pin.binding) else {
                continue;
            };
            let key = (station, n);
            if !index.entries.contains_key(&key) {
                continue;
            }
            b.add_point(index, key);
            b.relevant.insert(key);
            let ev = json!({"station": station, "symbol": &sym, "pin": &pin.name});
            if pin.output {
                b.edge(&fk, &point_key(key), "panel_pin", "resolved", ev);
            } else {
                b.edge(&point_key(key), &fk, "panel_pin", "resolved", ev);
            }
        }
        for op in &target.operations {
            for step in &op.steps {
                let Some(key) = step_key(index, station, step) else {
                    continue;
                };
                b.add_point(index, key);
                b.relevant.insert(key);
                let ev = json!({"station": station, "symbol": &sym,
                    "operation": op.kind, "pin": &step.pin});
                b.edge(&fk, &point_key(key), "panel_operation", "resolved", ev);
            }
        }
    }
    let relevant = std::mem::take(&mut b.relevant);
    for key in relevant {
        let Some(entry) = index.entries.get(&key) else {
            continue;
        };
        let Some(xref) = &entry.algorithm else {
            continue;
        };
        let tag = &entry.point.tag;
        for (kind, hits, write) in [
            ("apu_read", xref.reads.as_slice(), false),
            ("apu_write", xref.writes.as_slice(), true),
        ] {
            for hit in hits {
                let block = format!("apu:{}:{}#{}", key.0, hit.pou, hit.block);
                b.node(
                    &block,
                    "apu_block",
                    json!({"station": key.0,
                    "pou": &hit.pou, "block": hit.block, "block_type": &hit.block_type}),
                );
                let ev = json!({"station": key.0, "tag": tag, "pou": &hit.pou,
                    "block": hit.block, "pin": &hit.pin});
                if write {
                    b.edge(&block, &point_key(key), kind, "resolved", ev);
                } else {
                    b.edge(&point_key(key), &block, kind, "resolved", ev);
                }
            }
        }
    }
    b.finish()
}

impl ProjectIndex {
    /// Traceable evidence graph for the supplied pictures using this project index.
    pub fn process_graph(&self, scenes: &[Snapshot]) -> Value {
        build_graph(scenes, Some(self))
    }
}

/// Drawing-only graph: object nodes and cross-picture action targets, without point/APU data.
pub fn drawing_graph(scenes: &[Snapshot]) -> Value {
    build_graph(scenes, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_scene::SceneObject;
    use snet_apu::faceplate::{
        Operation, OperationKind, Origin, PinInfo, PointAttribute, PointRef, StepValue,
        VendorFaceplate,
    };
    use snet_apu::{analysis::XrefHit, ApuPouKind};
    use snet_protocol::ProjectValueType;

    fn snap(key: &str, objects: Vec<SceneObject>) -> Snapshot {
        Snapshot {
            key: key.into(),
            objects,
            ..Default::default()
        }
    }
    fn obj(path: &str) -> SceneObject {
        SceneObject {
            path: path.into(),
            kind: 104,
            ..Default::default()
        }
    }
    fn action(op: Value) -> Value {
        json!({"code": 1, "category": 0, "name": "a", "condition": null, "op": op})
    }
    fn event(actions: Vec<Value>) -> Value {
        json!({"kind": "left_click", "id": 0, "para": 0, "mode": 0, "actions": actions})
    }
    fn assign(target: &str) -> Value {
        action(json!({"type": "assign", "target": target, "confirm": true,
            "method": {"type": "preset", "value": 1}}))
    }
    fn add(index: &mut ProjectIndex, tag: &str, station: u8, idx: u16) {
        let mut p = crate::points::model::fixtures::point(tag, idx, ProjectValueType::Float32);
        p.station = station;
        let entry = Entry {
            point: p,
            conversion: None,
            hardware: None,
            history: vec![],
            algorithm: None,
            loops: vec![],
        };
        index.entries.insert((station, idx), entry);
        index
            .names
            .entry(key_name(tag))
            .or_default()
            .push((station, idx));
    }
    fn point_ref(point: u16) -> PointRef {
        PointRef {
            reference: u32::from(point),
            tag: None,
            comment: None,
            attribute: 0,
            station: 0,
            point,
        }
    }
    fn pin(name: &str, point: u16) -> PinInfo {
        PinInfo {
            name: name.into(),
            index: 0,
            output: name == "Q",
            struct_pin: None,
            negated: false,
            binding: PinBinding::Point(point_ref(point)),
        }
    }
    fn count(value: &Value, kind: &str, status: Option<&str>) -> usize {
        value["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == kind && status.is_none_or(|s| e["status"] == s))
            .count()
    }
    fn keys(value: &Value) -> Vec<&str> {
        value["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["key"].as_str().unwrap())
            .collect()
    }
    fn check(value: &Value) {
        let nodes: BTreeSet<_> = keys(value).into_iter().collect();
        for e in value["edges"].as_array().unwrap() {
            assert!(nodes.contains(e["from"].as_str().unwrap()));
            assert!(nodes.contains(e["to"].as_str().unwrap()));
            assert!(e["status"].is_string() && e["evidence"].is_array());
        }
    }

    #[test]
    fn process_graph_traces_points_panels_apu_and_ambiguity() {
        let mut index = ProjectIndex::default();
        for (tag, s, i) in [
            ("PV_TAG", 0, 7),
            ("Q_TAG", 0, 8),
            ("DUP", 0, 1),
            ("DUP", 1, 1),
            ("AV", 0, 9),
        ] {
            add(&mut index, tag, s, i);
        }
        let hit = XrefHit {
            pou: "PRG001".into(),
            pou_kind: ApuPouKind::Program,
            block: 1,
            block_type: "PID1".into(),
            pin: "p2".into(),
            pin_name: "PV".into(),
            negated: false,
        };
        index.entries.get_mut(&(0, 7)).unwrap().algorithm = Some(XrefEntry {
            reference: 7,
            tag: Some("PV_TAG".into()),
            comment: None,
            reads: vec![hit],
            writes: vec![],
        });
        let step = WriteStep {
            pin: "Q".into(),
            point: point_ref(8),
            attribute: PointAttribute::Value,
            value: StepValue::Fixed(1.0),
            delay_before: None,
            via: None,
        };
        let op = Operation {
            kind: OperationKind::SetManualOutput,
            label: "manual".into(),
            origin: Origin::Derived,
            steps: vec![step],
            requires: vec![],
            blocked_by: vec![],
            notes: vec![],
        };
        let target = FaceplateTarget {
            kind: TargetKind::Pid1,
            program: "PRG001".into(),
            program_number: 0xA,
            block: 1,
            label: String::new(),
            function_block: None,
            primary_tag: Some("PV_TAG".into()),
            pins: vec![pin("PV", 7), pin("Q", 8)],
            faceplate: VendorFaceplate {
                supported: true,
                template_id: None,
                bindable: false,
                issues: vec![],
            },
            operations: vec![op],
            unmapped: vec![],
        };
        index.loops.push((0, target));
        let mut linked = obj("0");
        linked.links =
            vec![json!({"script_type":"single_point","property":"7:100","expression":"PV_TAG.AV"})];
        linked.events = vec![event(vec![
            assign("DUP.AV"),
            assign("S0_A_1.KP"),
            action(json!({"type": "open_picture", "name": "P2"})),
            action(json!({"type": "run_script", "script": "SECRET_SCRIPT_BODY"})),
        ])];
        let mut widget = obj("1");
        widget.widget_tag = Some("Q_TAG.AV".into());
        let scenes = vec![
            snap("Data01/P1", vec![linked, widget]),
            snap("Data01/P2", vec![]),
            snap("Data02/P2", vec![]),
        ];
        let out = index.process_graph(&scenes);
        check(&out);
        assert_eq!(out, index.process_graph(&scenes));
        assert!(!out.to_string().contains("SECRET_SCRIPT_BODY"));
        let ks = keys(&out);
        assert!(ks.contains(&crate::picture_analysis::object_key("Data01/P1", "0").as_str()));
        assert!(ks.contains(&"point:0:7") && ks.contains(&"point:0:8"));
        assert!(!ks.iter().any(|k| *k == "point:0:9"));
        assert_eq!(count(&out, "display_reference", Some("resolved")), 2);
        assert_eq!(count(&out, "control_target", Some("ambiguous")), 2);
        assert_eq!(count(&out, "panel_pin", None), 2);
        assert_eq!(count(&out, "panel_operation", None), 1);
        assert_eq!(count(&out, "apu_read", None), 1);
        assert_eq!(count(&out, "opens_picture", Some("ambiguous")), 2);
        assert!(out["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("DUP.AV")));
        let draw = drawing_graph(&scenes);
        check(&draw);
        assert!(!draw.to_string().contains("SECRET_SCRIPT_BODY"));
        assert!(keys(&draw).contains(&"picture:Data01/P2"));
        assert!(keys(&draw).iter().all(|k| !k.starts_with("point:")));
        assert_eq!(count(&draw, "opens_picture", Some("ambiguous")), 2);
    }
}
