//! Compare template-instance binding slots without judging correctness, and list
//! traceable device candidates based only on binding or interaction evidence.
use super::{Instance, Pattern, Snapshot};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};

const LIMITS: [&str; 4] = [
    "仅列事实差异与共用，不判断绑定对错",
    "脚本正文不输出，仅长度与摘要",
    "几何模板不代表设备身份，颜色和名称不决定设备归属",
    "设备类型未判定",
];

fn fnv(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}
fn digest(s: &str) -> Value {
    json!({"length": s.chars().count(), "hash": fnv(s.as_bytes())})
}
fn expr_ref(s: &str) -> Value {
    let n = s.chars().count();
    let text = if n <= 80 {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(48).collect::<String>())
    };
    json!({"text": text, "length": n, "hash": fnv(s.as_bytes()), "truncated": n > 80})
}
fn link_preview(link: &Value, expr: &str) -> Value {
    if link["script_type"] == "script" {
        digest(expr)
    } else {
        expr_ref(expr)
    }
}
pub(super) fn redact(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, val) in m {
                if matches!(k.as_str(), "script" | "expression" | "condition") {
                    if let Some(s) = val.as_str() {
                        out.insert(k.clone(), digest(s));
                        continue;
                    }
                }
                out.insert(k.clone(), redact(val));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(redact).collect()),
        _ => v.clone(),
    }
}
fn action_type(a: &Value) -> &str {
    a.get("op")
        .and_then(|o| o.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
}
fn action_summary(a: &Value) -> Value {
    let op = a.get("op").cloned().unwrap_or(Value::Null);
    let mut out = json!({
        "type": action_type(a),
        "code": a.get("code").cloned().unwrap_or(Value::Null),
        "name": a.get("name").cloned().unwrap_or(Value::Null),
        "target": action_target(a), "delay_units":a.get("delay_units"),"condition_type":a.get("condition_type"),
        "confirm": op.get("confirm").or_else(|| a.get("confirm")).cloned().unwrap_or(Value::Null),
        "op": redact(&op),
    });
    if let Some(c) = a.get("condition").filter(|v| !v.is_null()) {
        out["condition"] = c.as_str().map(digest).unwrap_or_else(|| redact(c));
    }
    out
}
fn action_target(a: &Value) -> Option<&str> {
    let op = a.get("op");
    let specific = match op
        .and_then(|o| o.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
    {
        "assign" => op.and_then(|o| o.get("target")).and_then(Value::as_str),
        "open_picture" | "open_gallery_window" | "close_picture" => {
            op.and_then(|o| o.get("name")).and_then(Value::as_str)
        }
        "run_script" | "run_expression" => return None,
        "exec_program" => op.and_then(|o| o.get("file")).and_then(Value::as_str),
        _ => None,
    };
    specific.filter(|s| !s.is_empty()).or_else(|| {
        a.get("target")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    })
}
fn canon(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}
fn relative<'a>(root: &str, path: &'a str) -> &'a str {
    if path == root {
        ""
    } else if !root.is_empty() {
        path.strip_prefix(root)
            .and_then(|s| s.strip_prefix('/'))
            .unwrap_or(path)
    } else {
        path
    }
}

struct Entry {
    scene: usize,
    path: String,
    id: Option<u32>,
    value: Value,
    canonical: String,
}
type Raw = BTreeMap<(String, String, &'static str), BTreeMap<usize, Entry>>;

#[allow(clippy::too_many_arguments)]
fn add(
    raw: &mut Raw,
    rel: &str,
    slot: String,
    kind: &'static str,
    inst: usize,
    scene: usize,
    path: &str,
    id: Option<u32>,
    value: Value,
    canonical: String,
) {
    raw.entry((rel.to_string(), slot, kind))
        .or_default()
        .insert(
            inst,
            Entry {
                scene,
                path: path.to_string(),
                id,
                value,
                canonical,
            },
        );
}

fn collect(raw: &mut Raw, inst_idx: usize, inst: Instance, scenes: &[Snapshot]) {
    let Some(scene) = scenes.get(inst.scene) else {
        return;
    };
    let len = scene.objects.len();
    let (start, end) = (inst.start.min(len), inst.end.min(len));
    let root = scene
        .objects
        .get(start)
        .map(|o| o.path.as_str())
        .unwrap_or("");
    if start >= end {
        return;
    }
    for obj in &scene.objects[start..end] {
        let rel = relative(root, &obj.path);
        let mut put = |slot: String, kind: &'static str, value: Value, canonical: String| {
            add(
                raw, rel, slot, kind, inst_idx, inst.scene, &obj.path, obj.id, value, canonical,
            );
        };
        let base = json!({"kind": obj.kind, "name": obj.name, "text": obj.text,
            "widget_tag": obj.widget_tag, "line_style": obj.line_style});
        put("object".into(), "object", base.clone(), canon(&base));
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for link in &obj.links {
            let prop = link.get("property").and_then(Value::as_str).unwrap_or("?");
            let idx = *seen.entry(prop).or_insert(0);
            *seen.get_mut(prop).unwrap() += 1;
            let expr = link.get("expression").and_then(Value::as_str).unwrap_or("");
            let st = link.get("script_type").cloned().unwrap_or(Value::Null);
            let source = link.get("source_type").cloned().unwrap_or(Value::Null);
            let rule = link.get("rule").cloned().unwrap_or(Value::Null);
            let display = json!({"property": prop, "expression": link_preview(link,expr),
                "script_type": st, "source_type": source, "rule": rule});
            let full = json!({"property": prop, "expression": expr,
                "script_type": st, "source_type": source, "rule": rule});
            put(format!("link[{prop}#{idx}]"), "link", display, canon(&full));
        }
        if let Some(b) = obj.id.and_then(|id| scene.dtx.get(&id)) {
            let value = json!({"length": b.len(), "hash": fnv(b)});
            put("dtx".into(), "dtx", value.clone(), canon(&value));
        }
        for (ei, ev) in obj.events.iter().enumerate() {
            let actions = ev
                .get("actions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let structure = json!({
                "kind": ev.get("kind").cloned().unwrap_or(Value::Null),
                "id": ev.get("id").cloned().unwrap_or(Value::Null),
                "para": ev.get("para").cloned().unwrap_or(Value::Null),
                "mode": ev.get("mode").cloned().unwrap_or(Value::Null),
                "action_count": actions.len(),
                "action_types": actions.iter().map(action_type).collect::<Vec<_>>(),
            });
            put(
                format!("event[{ei}]"),
                "event",
                structure.clone(),
                canon(&structure),
            );
            for (ai, a) in actions.iter().enumerate() {
                let summary = action_summary(a);
                put(
                    format!("event[{ei}].action[{ai}]"),
                    "event_action",
                    summary,
                    canon(a),
                );
            }
        }
    }
}

/// Compare relative paths, properties, links, DTX, and event/action slots across
/// instances. Reports missing/extra/different/shared facts without judging correctness.
pub fn bindings(scenes: &[Snapshot], pattern: &Pattern) -> Value {
    let total = pattern.instances.len();
    let mut raw = Raw::new();
    let mut instances = Vec::new();
    for (i, &inst) in pattern.instances.iter().enumerate() {
        let (picture, count) = match scenes.get(inst.scene) {
            Some(s) => {
                let len = s.objects.len();
                (
                    s.key.clone(),
                    inst.end.min(len).saturating_sub(inst.start.min(len)),
                )
            }
            None => (String::new(), 0),
        };
        instances.push(json!({"index": i, "scene": inst.scene, "picture": picture,
            "start": inst.start, "end": inst.end, "objects": count}));
        collect(&mut raw, i, inst, scenes);
    }
    let mut slots = Vec::new();
    let mut counts = [0usize; 4];
    for ((rel, slot, kind), by_inst) in raw {
        let present: Vec<usize> = by_inst.keys().copied().collect();
        let missing: Vec<usize> = (0..total).filter(|i| !by_inst.contains_key(i)).collect();
        let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (&i, e) in &by_inst {
            groups.entry(&e.canonical).or_default().push(i);
        }
        let shared: Vec<_> = groups
            .values()
            .filter(|ids| ids.len() > 1)
            .flatten()
            .copied()
            .collect();
        let different: Vec<_> = groups
            .values()
            .filter(|ids| groups.len() > 1 && ids.len() == 1)
            .flatten()
            .copied()
            .collect();
        let mut value_groups: Vec<_> = groups.values().collect();
        value_groups.sort_by_key(|ids| ids[0]);
        let extra = if missing.is_empty() {
            Vec::new()
        } else {
            present.clone()
        };
        let state = if total == 1 {
            "single"
        } else if !missing.is_empty() {
            counts[0] += 1;
            "partial"
        } else if groups.len() > 1 {
            counts[2] += 1;
            "different"
        } else {
            counts[3] += 1;
            "shared"
        };
        if !extra.is_empty() {
            counts[1] += 1;
        }
        let entries: Vec<Value> = by_inst
            .iter()
            .map(|(&i, e)| {
                json!({
                    "instance": i, "scene": e.scene, "path": e.path, "id": e.id, "value": e.value,
                })
            })
            .collect();
        slots.push(
            json!({"relative_path": rel, "slot": slot, "kind": kind, "state": state,
            "missing": missing, "extra": extra, "different": different, "shared": shared,"value_groups":value_groups,
            "instances": entries}),
        );
    }
    json!({
        "pattern": pattern.id, "instances": instances, "slots": slots,
        "summary": {"slots": slots.len(), "partial": counts[0],
            "with_extra": counts[1], "different": counts[2], "shared": counts[3]},
        "limitations": LIMITS,
    })
}

fn is_descendant(ancestor: &str, child: &str) -> bool {
    child.len() > ancestor.len()
        && child.starts_with(ancestor)
        && child.as_bytes()[ancestor.len()] == b'/'
}
/// Traceable device candidates: groups, galleries, and behavioral primitives with
/// binding or interaction evidence; ordinary background is excluded. Type is not inferred.
pub fn devices(scenes: &[Snapshot], patterns: &[Pattern]) -> Value {
    let mut templates = HashMap::new();
    for p in patterns {
        for (i, inst) in p.instances.iter().enumerate() {
            for j in inst.start..inst.end {
                templates.insert((inst.scene, j), (&p.id, i, inst.start));
            }
        }
    }
    let mut candidates = Vec::new();
    for (si, scene) in scenes.iter().enumerate() {
        for (oi, obj) in scene.objects.iter().enumerate() {
            if matches!(obj.kind, 1001 | 101) {
                continue;
            }
            let container = matches!(obj.kind, 100 | 103);
            let mut members = vec![oi];
            if container {
                members.extend(
                    scene
                        .objects
                        .iter()
                        .enumerate()
                        .skip(oi + 1)
                        .take_while(|(_, o)| is_descendant(&obj.path, &o.path))
                        .map(|(j, _)| j),
                );
            }
            let behavior = |j: usize| {
                let o = &scene.objects[j];
                !o.links.is_empty() || !o.events.is_empty() || o.widget_tag.is_some()
            };
            if !members.iter().copied().any(behavior) {
                continue;
            }
            let (mut refs, mut targets) = (Vec::new(), Vec::new());
            for j in members.into_iter().filter(|&j| behavior(j)) {
                let o = &scene.objects[j];
                if let Some(tag) = &o.widget_tag {
                    refs.push(json!({"type":"widget","path":o.path,"tag":tag}));
                }
                for link in &o.links {
                    let expr = link.get("expression").and_then(Value::as_str).unwrap_or("");
                    refs.push(json!({"type": "link", "path": o.path,
                        "property": link.get("property").cloned().unwrap_or(Value::Null),
                        "expression": link_preview(link,expr),
                        "script_type": link.get("script_type").cloned().unwrap_or(Value::Null)}));
                }
                for (ei, ev) in o.events.iter().enumerate() {
                    let actions = ev
                        .get("actions")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    refs.push(json!({"type": "event", "path": o.path, "event": ei,
                        "kind": ev.get("kind").cloned().unwrap_or(Value::Null),
                        "action_types": actions.iter().map(action_type).collect::<Vec<_>>()}));
                    for (ai, a) in actions.iter().enumerate() {
                        targets.push(json!({"path": o.path, "event": ei, "action": ai,
                            "type": action_type(a), "target": action_target(a)}));
                    }
                }
            }
            let category = match obj.kind {
                100 => "group",
                103 => "gallery",
                _ => "behavioral",
            };
            let template = templates.get(&(si,oi)).map(|&(id,instance,start)| {
                json!({"pattern":id,"instance":instance,"relative_path":relative(&scene.objects[start].path,&obj.path)})
            }).unwrap_or(Value::Null);
            let dtx = if obj.kind == 104 || obj.id.is_some_and(|id| scene.dtx.contains_key(&id)) {
                match obj.id.and_then(|id| scene.dtx.get(&id)) {
                    Some(b) => json!({"present": true, "length": b.len(), "hash": fnv(b)}),
                    None => json!({"present": false}),
                }
            } else {
                Value::Null
            };
            let mut limits = vec![
                "设备类型未判定",
                "仅基于绑定或交互证据",
                "未按名称、颜色或相邻文字合并",
            ];
            if template.is_null() {
                limits.push("未匹配到模板实例");
            }
            if obj.id.is_none() {
                limits.push("对象无实例ID");
            }
            if !obj.warnings.is_empty() {
                limits.push("场景对象带解析警告");
            }
            candidates.push(json!({
                "picture": scene.key, "id": obj.id, "path": obj.path,
                "kind": obj.kind, "category": category, "template": template,
                "name": obj.name, "text": obj.text, "widget_tag": obj.widget_tag,
                "references": refs, "targets": targets, "dtx": dtx,
                "status": "candidate", "limitations": limits,
            }));
        }
    }
    json!({"candidates": candidates, "count": candidates.len(), "limitations": LIMITS})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_scene::SceneObject;

    fn snap(key: &str, objects: Vec<SceneObject>, dtx: HashMap<u32, Vec<u8>>) -> Snapshot {
        Snapshot {
            key: key.into(),
            objects,
            dtx,
            ..Default::default()
        }
    }
    fn obj(path: &str, id: Option<u32>, kind: u32) -> SceneObject {
        SceneObject {
            path: path.into(),
            id,
            kind,
            ..Default::default()
        }
    }
    fn link(prop: &str, expr: &str) -> Value {
        json!({"expression": expr, "script_type": "single_point", "source_type": 0,
            "rule": {"kind": "direct"}, "property": prop})
    }
    fn event(kind: &str, actions: Vec<Value>) -> Value {
        json!({"kind": kind, "id": 0, "para": 0, "mode": 0, "actions": actions})
    }
    fn action(code: u32, op: Value) -> Value {
        json!({"code": code, "category": 0, "name": "act", "condition": null, "op": op})
    }
    fn find<'a>(v: &'a Value, rel: &str, slot: &str) -> &'a Value {
        v["slots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["relative_path"] == rel && s["slot"] == slot)
            .unwrap_or_else(|| panic!("missing slot {rel}/{slot}"))
    }

    #[test]
    fn compares_links_dtx_events_and_unknown_actions() {
        let secret = "SECRET_SCRIPT_BODY_DO_NOT_PRINT";
        let mut a = obj("0", Some(1), 100);
        a.links = vec![link("7:100", "TAG.A")];
        a.events = vec![
            event(
                "left_click",
                vec![
                    action(
                        1,
                        json!({"type": "assign", "target": "TAG.A", "confirm": true,
                    "method": {"type": "preset", "value": 1}}),
                    ),
                    action(2, json!({"type": "open_picture", "name": "P2"})),
                    action(3, json!({"type": "run_script", "script": secret})),
                ],
            ),
            event(
                "init",
                vec![action(
                    4,
                    json!({"type": "other", "code": 999, "params": []}),
                )],
            ),
        ];
        let mut b = obj("9", Some(1), 100);
        b.links = vec![link("7:100", "TAG.B")];
        b.events = vec![event(
            "left_click",
            vec![
                action(
                    1,
                    json!({"type": "assign", "target": "TAG.B", "confirm": false,
                "method": {"type": "preset", "value": 1}}),
                ),
                action(3, json!({"type": "run_script", "script": secret})),
            ],
        )];
        let mut mid_a = obj("0/0", Some(5), 104);
        mid_a.links = vec![link("7:100", "TAG.A")];
        let mut mid_b = obj("9/0", Some(5), 104);
        mid_b.links = vec![link("7:100", "TAG.B")];
        let scenes = vec![
            snap("PIC_A", vec![a, mid_a], HashMap::from([(5, vec![1, 2, 3])])),
            snap("PIC_B", vec![b, mid_b], HashMap::new()),
        ];
        let pattern = Pattern {
            id: "P".into(),
            instances: vec![
                Instance {
                    scene: 0,
                    start: 0,
                    end: 2,
                },
                Instance {
                    scene: 1,
                    start: 0,
                    end: 2,
                },
            ],
        };
        let out = bindings(&scenes, &pattern);
        assert!(!out.to_string().contains(secret), "full script leaked");
        assert_eq!(out["pattern"], "P");
        assert_eq!(
            out["summary"]["slots"],
            out["slots"].as_array().unwrap().len()
        );
        let l = find(&out, "", "link[7:100#0]");
        assert_eq!(
            (l["state"].as_str(), &l["different"], &l["shared"]),
            (Some("different"), &json!([0, 1]), &json!([]))
        );
        let d = find(&out, "0", "dtx");
        assert_eq!(
            (d["state"].as_str(), &d["missing"], &d["extra"]),
            (Some("partial"), &json!([1]), &json!([0]))
        );
        let act = find(&out, "", "event[0].action[2]");
        assert_eq!(act["state"], "partial");
        assert_eq!(
            act["instances"][0]["value"]["op"]["script"]["length"],
            secret.len()
        );
        let unknown = find(&out, "", "event[1].action[0]");
        assert_eq!(unknown["instances"][0]["value"]["type"], "other");
        assert_eq!(unknown["instances"][0]["value"]["op"]["code"], 999);
        assert_eq!(find(&out, "", "event[0]")["state"], "different");
    }

    #[test]
    fn marks_shared_and_extra_relative_path() {
        let mut x = obj("0", Some(1), 100);
        x.links = vec![link("1:1", "SAME")];
        let mut y = obj("5", Some(1), 100);
        y.links = vec![link("1:1", "SAME")];
        let mut extra = obj("5/0", Some(2), 11);
        extra.links = vec![link("1:1", "ONLY.B")];
        let scenes = vec![
            snap("A", vec![x], HashMap::new()),
            snap("B", vec![y, extra], HashMap::new()),
        ];
        let pattern = Pattern {
            id: "P".into(),
            instances: vec![
                Instance {
                    scene: 0,
                    start: 0,
                    end: 1,
                },
                Instance {
                    scene: 1,
                    start: 0,
                    end: 2,
                },
            ],
        };
        let out = bindings(&scenes, &pattern);
        let same = find(&out, "", "link[1:1#0]");
        assert_eq!(
            (same["state"].as_str(), &same["shared"], &same["different"]),
            (Some("shared"), &json!([0, 1]), &json!([]))
        );
        let only = find(&out, "0", "object");
        assert_eq!(
            (only["state"].as_str(), &only["missing"], &only["extra"]),
            (Some("partial"), &json!([0]), &json!([1]))
        );
    }

    #[test]
    fn widget_only_counts_and_scripts_are_not_exposed() {
        let mut widget = obj("0", Some(5), 104);
        widget.widget_tag = Some("M.AV".into());
        let mut indicator = obj("1", Some(6), 11);
        let mut script = link("7:28", "SECRET_SCRIPT");
        script["script_type"] = json!("script");
        indicator.links.push(script);
        let scenes = [snap("A", vec![widget, indicator], HashMap::new())];
        let report = devices(&scenes, &[]);
        assert_eq!(report["count"], 2);
        assert!(!report.to_string().contains("SECRET_SCRIPT"));
    }

    #[test]
    fn devices_require_behavior_evidence_and_keep_trace_fields() {
        let mut root = obj("0", Some(1), 1001);
        root.links = vec![link("1:1", "ROOT")];
        let group = obj("0/0", Some(2), 100);
        let mut child = obj("0/0/0", Some(3), 11);
        child.links = vec![link("1:1", "TAG.X")];
        child.name = Some("X1".into());
        child.text = Some("T1".into());
        let background = obj("0/1", Some(4), 11);
        let mut standalone = obj("0/2", Some(5), 11);
        standalone.events = vec![event(
            "left_click",
            vec![
                action(
                    1,
                    json!({"type": "assign", "target": "TAG.X", "confirm": true,
                "method": {"type": "preset", "value": 0}}),
                ),
                action(2, json!({"type": "other", "code": 42, "params": []})),
            ],
        )];
        let mut gallery = obj("0/3", Some(6), 103);
        gallery.events = vec![event(
            "left_click",
            vec![action(
                1,
                json!({"type": "open_gallery_window", "name": "GAL", "params": []}),
            )],
        )];
        let scenes = vec![snap(
            "S",
            vec![root, group, child, background, standalone, gallery],
            HashMap::new(),
        )];
        let pattern = Pattern {
            id: "TMP".into(),
            instances: vec![Instance {
                scene: 0,
                start: 0,
                end: 6,
            }],
        };
        let out = devices(&scenes, &[pattern]);
        let list = out["candidates"].as_array().unwrap();
        let paths: Vec<&str> = list.iter().map(|c| c["path"].as_str().unwrap()).collect();
        assert_eq!(paths, vec!["0/0", "0/0/0", "0/2", "0/3"]);
        let g = &list[0];
        assert_eq!(
            (g["category"].as_str(), g["status"].as_str()),
            (Some("group"), Some("candidate"))
        );
        assert_eq!(
            (
                g["template"]["pattern"].as_str(),
                g["template"]["relative_path"].as_str()
            ),
            (Some("TMP"), Some("0"))
        );
        assert!(g["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "0/0/0"));
        let c = &list[1];
        assert_eq!(
            (
                c["picture"].as_str(),
                &c["id"],
                c["name"].as_str(),
                c["text"].as_str()
            ),
            (Some("S"), &json!(3), Some("X1"), Some("T1"))
        );
        assert_eq!(c["template"]["relative_path"], "0/0");
        assert!(c.get("device_type").is_none());
        assert!(!c["limitations"].as_array().unwrap().is_empty());
        let s = &list[2];
        assert_eq!(
            (
                s["targets"][0]["target"].as_str(),
                s["targets"][1]["type"].as_str()
            ),
            (Some("TAG.X"), Some("other"))
        );
        assert_eq!(list[3]["category"], "gallery");
        assert_eq!(list[3]["targets"][0]["target"], "GAL");
    }
}
