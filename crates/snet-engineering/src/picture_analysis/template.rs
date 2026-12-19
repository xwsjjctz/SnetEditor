//! Read-only project-local parameterized picture template. References existing picture
//! objects by unique ID; never a vendor file, raw script or executable edit command.
use super::Snapshot;
use crate::picture_scene::json::num;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use snet_protocol::picture::kind_name;
use std::collections::{BTreeMap, HashSet};

const SCHEMA: &str = "snet.picture-template";
const PLAN_SCHEMA: &str = "snet.picture-template-plan";
const VERSION: u64 = 1;

fn fnv(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            let parts: Vec<_> = keys
                .into_iter()
                .map(|k| format!("{k:?}:{}", canonical(&m[k.as_str()])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => {
            let parts: Vec<_> = a.iter().map(canonical).collect();
            format!("[{}]", parts.join(","))
        }
        _ => serde_json::to_string(v).unwrap_or_default(),
    }
}

fn seal(mut template: Value) -> Value {
    if let Some(obj) = template.as_object_mut() {
        obj.remove("checksum");
    }
    let digest = fnv(canonical(&template).as_bytes());
    if let Some(obj) = template.as_object_mut() {
        obj.insert(
            "checksum".into(),
            json!({"algorithm":"fnv1a64","digest":digest}),
        );
    }
    template
}

fn verify_checksum(template: &Value) -> Result<()> {
    let cs = template
        .get("checksum")
        .and_then(Value::as_object)
        .context("template checksum missing")?;
    ensure!(
        cs.get("algorithm").and_then(Value::as_str) == Some("fnv1a64"),
        "unsupported checksum algorithm"
    );
    let expected = cs
        .get("digest")
        .and_then(Value::as_str)
        .context("template checksum digest missing")?;
    let mut body = template.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.remove("checksum");
    }
    ensure!(
        expected == fnv(canonical(&body).as_bytes()),
        "template checksum mismatch (tampered or stale)"
    );
    Ok(())
}

fn validate_scene_ids(scene: &Snapshot) -> Result<()> {
    let mut seen = HashSet::new();
    for o in &scene.objects {
        if let Some(id) = o.id {
            ensure!(
                seen.insert(id),
                "duplicate object id {id} in picture {}",
                scene.key
            );
        }
    }
    Ok(())
}

fn is_descendant(ancestor: &str, child: &str) -> bool {
    child.len() > ancestor.len()
        && child.starts_with(ancestor)
        && child.as_bytes()[ancestor.len()] == b'/'
}

fn anchor(rel: &str) -> &str {
    if rel.is_empty() {
        "root"
    } else {
        rel
    }
}

fn digest_text(s: &str) -> Value {
    json!({"redacted": true, "length": s.chars().count(), "hash": fnv(s.as_bytes())})
}

fn slot(name: String, typ: &str, rel: &str, id: Option<u32>, current: &str) -> Value {
    json!({"name": name, "type": typ, "path": rel, "id": id, "current": current})
}

fn push_slot(slots: &mut Vec<Value>, names: &mut HashSet<String>, value: Value) -> Result<()> {
    let name = value["name"]
        .as_str()
        .context("slot name missing")?
        .to_owned();
    ensure!(names.insert(name.clone()), "duplicate template slot {name}");
    slots.push(value);
    Ok(())
}

/// Extract a project-local reference template rooted at one uniquely identified object.
pub fn extract_template(project: &std::path::Path, scene: &Snapshot, object: u32) -> Result<Value> {
    validate_scene_ids(scene)?;
    let mut hits = scene.objects.iter().filter(|o| o.id == Some(object));
    let root = hits
        .next()
        .with_context(|| format!("object {object} not found in picture {}", scene.key))?;
    ensure!(
        hits.next().is_none(),
        "object id {object} is not unique in picture {}",
        scene.key
    );
    let bounds = root
        .bounds
        .context("selected object has no usable bounds")?;
    ensure!(
        bounds.iter().all(|v| v.is_finite()),
        "selected object has non-finite bounds"
    );
    let (ox, oy) = (bounds[0], bounds[1]);

    let mut selected = Vec::new();
    let mut paths = HashSet::new();
    for o in &scene.objects {
        let rel = if o.path == root.path {
            Some(String::new())
        } else if is_descendant(&root.path, &o.path) {
            Some(o.path[root.path.len() + 1..].to_owned())
        } else {
            None
        };
        let Some(rel) = rel else { continue };
        ensure!(
            paths.insert(o.path.clone()),
            "duplicate path {} in picture {}",
            o.path,
            scene.key
        );
        selected.push((o, rel));
    }

    let mut primitives = Vec::new();
    let mut texts = Vec::new();
    let mut links = Vec::new();
    let mut widgets = Vec::new();
    let mut popups = Vec::new();
    let mut review = vec![
        json!({"reason":"copy_action","detail":"复制动作必须手工复查；复制后的对象ID由编辑器生成，不预测ID。"}),
    ];
    let mut slots = Vec::new();
    let mut slot_names = HashSet::new();

    for (o, rel) in &selected {
        ensure!(
            o.bounds.map_or(true, |b| b.iter().all(|v| v.is_finite())),
            "non-finite bounds at {rel}"
        );
        ensure!(
            o.vertices
                .iter()
                .all(|p| p[0].is_finite() && p[1].is_finite()),
            "non-finite vertices at {rel}"
        );
        let rel_bounds = match o.bounds {
            Some(b) => json!([num(b[0] - ox), num(b[1] - oy), num(b[2]), num(b[3])]),
            None => Value::Null,
        };
        let mut primitive = json!({
            "path": rel, "id": o.id, "kind": o.kind, "type": kind_name(o.kind), "bounds": rel_bounds
        });
        if !o.vertices.is_empty() {
            let vertices: Vec<_> = o
                .vertices
                .iter()
                .map(|p| json!([num(p[0] - ox), num(p[1] - oy)]))
                .collect();
            primitive["vertices"] = json!(vertices);
        }
        if let Some(name) = &o.name {
            primitive["name"] = json!(name);
        }
        if let Some(style) = o.line_style {
            primitive["line_style"] = json!(style);
        }
        primitives.push(primitive);

        if let Some(text) = &o.text {
            texts.push(json!({"path": rel, "id": o.id, "text": text}));
            let s = slot(format!("text@{}", anchor(rel)), "text", rel, o.id, text);
            push_slot(&mut slots, &mut slot_names, s)?;
        }
        for (index, link) in o.links.iter().enumerate() {
            let prop = link.get("property").and_then(Value::as_str).unwrap_or("?");
            let script_type = link
                .get("script_type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let expr = link.get("expression").and_then(Value::as_str).unwrap_or("");
            let is_script = script_type != "single_point";
            let shown = if is_script {
                digest_text(expr)
            } else {
                json!(expr)
            };
            links.push(json!({
                "path": rel, "id": o.id, "property": prop, "script_type": script_type,
                "expression": &shown, "rule": link.get("rule").cloned().unwrap_or(Value::Null)
            }));
            let reason = if is_script {
                "script_link_review"
            } else {
                "link_target_review"
            };
            review.push(
                json!({"reason":reason,"path":rel,"id":o.id,"property":prop,"target":&shown}),
            );
            if !is_script {
                let s = slot(
                    format!("link@{}:{prop}#{index}", anchor(rel)),
                    "link",
                    rel,
                    o.id,
                    expr,
                );
                push_slot(&mut slots, &mut slot_names, s)?;
            }
        }
        if matches!(o.kind, 104 | 201) || o.widget_tag.is_some() {
            if o.kind == 104 {
                review.push(json!({"reason":"special_control_dtx","path":rel,"id":o.id,"detail":"特殊控件必须核对 DTX 记录，不可跨画面克隆。"}));
            }
            let dtx = o.id.and_then(|id| scene.dtx.get(&id));
            let dtx = match dtx {
                Some(b) => json!({"present":true,"length":b.len(),"hash":fnv(b)}),
                None => json!({"present":false}),
            };
            widgets.push(json!({
                "path": rel, "id": o.id, "kind": o.kind, "type": kind_name(o.kind),
                "tag": &o.widget_tag, "text": &o.text, "dtx": dtx
            }));
            if let Some(tag) = &o.widget_tag {
                review
                    .push(json!({"reason":"widget_tag_review","path":rel,"id":o.id,"target":tag}));
                let s = slot(format!("widget@{}", anchor(rel)), "widget", rel, o.id, tag);
                push_slot(&mut slots, &mut slot_names, s)?;
            }
        }
        for (ei, event) in o.events.iter().enumerate() {
            let kind = event.get("kind").cloned().unwrap_or(Value::Null);
            let actions = event
                .get("actions")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for (ai, action) in actions.iter().enumerate() {
                let op = action.get("op").unwrap_or(&Value::Null);
                let Some(typ) = op.get("type").and_then(Value::as_str) else {
                    continue;
                };
                if typ == "assign" {
                    review.push(json!({"reason":"control_target_review","path":rel,"id":o.id,"event":ei,"action":ai,
                        "target":op["target"],"confirm":op["confirm"]}));
                    continue;
                }
                if !matches!(
                    typ,
                    "open_picture"
                        | "open_gallery_window"
                        | "close_picture"
                        | "popup_message"
                        | "popup_variable"
                ) {
                    review.push(json!({"reason":"event_action_review","path":rel,"id":o.id,"event":ei,"action":ai,"type":typ}));
                    continue;
                }
                let target = match typ {
                    "open_picture" | "open_gallery_window" | "close_picture" => {
                        op.get("name").cloned()
                    }
                    "popup_message" => op.get("text").cloned(),
                    _ => op.get("variant").cloned(),
                }
                .unwrap_or(Value::Null);
                popups.push(json!({
                    "path":rel,"id":o.id,"event":ei,"event_kind":&kind,"action":ai,"type":typ,"target":&target
                }));
                review.push(json!({"reason":"popup_target_review","path":rel,"id":o.id,"type":typ,"target":&target}));
                if let Some(t) = target.as_str().filter(|t| !t.is_empty()) {
                    let s = slot(
                        format!("popup@{}:e{ei}:a{ai}", anchor(rel)),
                        "popup",
                        rel,
                        o.id,
                        t,
                    );
                    push_slot(&mut slots, &mut slot_names, s)?;
                }
            }
        }
        for warning in &o.warnings {
            review.push(json!({"reason":"scene_warning","path":rel,"id":o.id,"detail":warning}));
        }
    }

    let fingerprint = fnv(canonical(&super::knowledge::picture_version(scene)).as_bytes());
    let body = json!({
        "schema": SCHEMA, "version": VERSION, "kind": "project_reference_template",
        "picture": &scene.key, "object": object,"preview_only":true,"verified_against_vendor":false,
        "source": {
            "project_binding":super::knowledge::template_binding(project)?,
            "picture": &scene.key, "object": object, "root_path": &root.path, "fingerprint": fingerprint
        },
        "geometry": {
            "origin": [num(ox), num(oy)],
            "bounds": [num(bounds[0]), num(bounds[1]), num(bounds[2]), num(bounds[3])],
            "primitives": primitives
        },
        "texts": texts, "links": links, "widgets": widgets, "popups": popups,
        "manual_review": review, "slots": slots,
        "limitations": [
            "本项目内引用型模板，不是厂商原始文件或脚本。",
            "几何相对根对象原点；复制与重绑必须手工核对。",
            "禁止预测复制后的对象ID。"
        ]
    });
    Ok(seal(body))
}

fn validate_template_ids(template: &Value, object: u32) -> Result<()> {
    let primitives = template
        .get("geometry")
        .and_then(|g| g.get("primitives"))
        .and_then(Value::as_array)
        .context("template geometry primitives missing")?;
    let mut seen = HashSet::new();
    let mut has_root = false;
    for p in primitives {
        let rel = p
            .get("path")
            .and_then(Value::as_str)
            .context("template primitive path missing")?;
        let id = match p.get("id") {
            Some(v) if !v.is_null() => Some(
                v.as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .context("template primitive id must be u32")?,
            ),
            _ => None,
        };
        if let Some(id) = id {
            ensure!(seen.insert(id), "duplicate object ID {id} in template");
            if rel.is_empty() {
                ensure!(id == object, "template root ID does not match object");
                has_root = true;
            }
        }
    }
    ensure!(
        has_root,
        "template root primitive with object ID {object} missing"
    );
    Ok(())
}

fn parse_params(params: &Value) -> Result<(f64, f64, BTreeMap<String, String>)> {
    let obj = params.as_object().context("params must be an object")?;
    ensure!(
        obj.len() == 3,
        "params must contain exactly dx, dy and values"
    );
    for key in obj.keys() {
        ensure!(
            matches!(key.as_str(), "dx" | "dy" | "values"),
            "unexpected parameter {key}"
        );
    }
    let number = |key: &str| -> Result<f64> {
        let v = obj
            .get(key)
            .and_then(Value::as_f64)
            .with_context(|| format!("parameter {key} must be a finite number"))?;
        ensure!(v.is_finite(), "parameter {key} must be finite");
        Ok(v)
    };
    let (dx, dy) = (number("dx")?, number("dy")?);
    let values_obj = obj
        .get("values")
        .and_then(Value::as_object)
        .context("params.values must be an object")?;
    let mut values = BTreeMap::new();
    for (name, value) in values_obj {
        let text = value
            .as_str()
            .with_context(|| format!("value for slot {name} must be a string"))?;
        values.insert(name.clone(), text.to_owned());
    }
    Ok((dx, dy, values))
}

/// Build a preview-only same-picture reuse plan from a verified template.
pub fn plan_template(
    project: &std::path::Path,
    source: &Snapshot,
    template: &Value,
    params: &Value,
) -> Result<Value> {
    let obj = template.as_object().context("template must be an object")?;
    ensure!(
        obj.get("schema").and_then(Value::as_str) == Some(SCHEMA),
        "unsupported template schema"
    );
    ensure!(
        obj.get("version").and_then(Value::as_u64) == Some(VERSION),
        "unsupported template version"
    );
    ensure!(
        obj.get("kind").and_then(Value::as_str) == Some("project_reference_template"),
        "unsupported template kind"
    );
    let picture = obj
        .get("picture")
        .and_then(Value::as_str)
        .context("template picture missing")?;
    ensure!(
        picture == source.key,
        "template picture does not match source snapshot"
    );
    let object = obj
        .get("object")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .context("template object must be a numeric object ID")?;
    validate_template_ids(template, object)?;
    verify_checksum(template)?;
    let src = obj
        .get("source")
        .and_then(Value::as_object)
        .context("template source metadata missing")?;
    ensure!(
        src.get("picture").and_then(Value::as_str) == Some(picture)
            && src.get("object").and_then(Value::as_u64) == Some(object as u64)
            && src.get("fingerprint").and_then(Value::as_str).is_some(),
        "template source metadata mismatch"
    );
    let fresh = extract_template(project, source, object)?;
    ensure!(
        template["source"]["project_binding"] == fresh["source"]["project_binding"],
        "template project changed"
    );
    let fp = |v: &Value| v["source"]["fingerprint"].as_str().map(str::to_owned);
    ensure!(
        fp(template) == fp(&fresh),
        "stale template: source snapshot no longer matches"
    );
    ensure!(
        canonical(template) == canonical(&fresh),
        "template does not match source snapshot (stale or tampered)"
    );

    let (dx, dy, values) = parse_params(params)?;
    let mut slot_map = BTreeMap::new();
    for s in fresh["slots"]
        .as_array()
        .context("invalid template slots")?
    {
        let name = s
            .get("name")
            .and_then(Value::as_str)
            .context("invalid template slot name")?;
        ensure!(
            slot_map.insert(name, s).is_none(),
            "duplicate template slot {name}"
        );
        ensure!(
            s.get("current").and_then(Value::as_str).is_some(),
            "template slot {name} must be a string"
        );
    }
    let mut replacements = Vec::new();
    let mut unresolved = vec![
        json!({"kind":"copy_id_and_action","detail":"复制动作必须手工复查；不预测复制后的对象ID，不自动重绑事件、弹窗或控件。"}),
    ];
    for (name, value) in values {
        let s = slot_map
            .get(name.as_str())
            .with_context(|| format!("unknown template slot {name}"))?;
        let from = s["current"].clone();
        let changed = from.as_str() != Some(value.as_str());
        replacements.push(json!({
            "slot": name, "type": s["type"], "path": s["path"], "id": s["id"],
            "from": from, "to": value, "changed": changed
        }));
        unresolved.push(json!({"kind":"manual_apply","slot":name,"detail":"仅替换明细；未写入工程，复制后须手工修改并复查。"}));
    }
    for r in fresh["manual_review"].as_array().into_iter().flatten() {
        if r["reason"] != "copy_action" {
            unresolved.push(json!({"kind":"manual_review","detail":r}));
        }
    }
    let bounds = fresh["geometry"]["bounds"]
        .as_array()
        .context("invalid template bounds")?;
    let b: Vec<f64> = bounds
        .iter()
        .map(Value::as_f64)
        .collect::<Option<_>>()
        .context("invalid template bounds")?;
    ensure!(
        b.len() == 4 && b.iter().all(|x| x.is_finite()),
        "invalid template bounds"
    );
    ensure!(
        (b[0] + dx).is_finite() && (b[1] + dy).is_finite(),
        "position overflow"
    );
    let suggested = json!([num(b[0] + dx), num(b[1] + dy), num(b[2]), num(b[3])]);
    Ok(json!({
        "schema": PLAN_SCHEMA, "version": VERSION,
        "picture": &source.key, "object": object,
        "scope": "same_picture_only",
        "reuse_advice": "仅建议在同一画面内按 dx/dy 复用；不跨画面，不预测复制后ID，不自动重绑。",
        "preview_only": true, "verified_against_vendor": false,
        "must_review_copy_action": true, "source_verified": true,
        "new_position": {
            "dx": num(dx), "dy": num(dy),
            "source_bounds": bounds, "suggested_bounds": suggested
        },
        "replacements": replacements, "unresolved": unresolved,
        "limitations": [
            "预览计划，不修改工程文件。",
            "只输出同画面复用建议；复制后的ID、事件、链接、弹窗和控件均须手工复查。",
            "不执行全局字符串替换，不自动重绑，不输出可执行写事件或编辑命令。"
        ]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_scene::SceneObject;
    use std::collections::HashMap;

    fn obj(path: &str, id: u32, kind: u32, bounds: [f64; 4]) -> SceneObject {
        SceneObject {
            path: path.into(),
            id: Some(id),
            kind,
            bounds: Some(bounds),
            ..Default::default()
        }
    }

    fn link(property: &str, expression: &str, script_type: &str) -> Value {
        json!({"property":property,"expression":expression,"script_type":script_type,"source_type":0,"rule":{"kind":"direct"}})
    }

    fn extract_template(scene: &Snapshot, id: u32) -> Result<Value> {
        super::extract_template(std::path::Path::new("."), scene, id)
    }
    fn plan_template(scene: &Snapshot, t: &Value, p: &Value) -> Result<Value> {
        super::plan_template(std::path::Path::new("."), scene, t, p)
    }

    fn source() -> Snapshot {
        let root = obj("0/0", 10, 100, [100., 50., 120., 60.]);
        let mut text = obj("0/0/0", 11, 31, [110., 60., 60., 20.]);
        text.text = Some("Pump && A".into());
        text.links = vec![
            link("7:100", "TAG.A", "single_point"),
            link("7:101", "SECRET_SCRIPT_BODY", "script"),
        ];
        let mut widget = obj("0/0/1", 12, 104, [120., 80., 40., 20.]);
        widget.text = Some("Run".into());
        widget.widget_tag = Some("W.AV".into());
        widget.events = vec![json!({
            "kind":"left_click","id":1,"para":0,"mode":0,
            "actions":[
                {"code":1,"category":0,"name":"act","condition":null,
                 "op":{"type":"open_picture","name":"Pop1"}},
                {"code":2,"category":0,"name":"act","condition":null,
                 "op":{"type":"run_script","script":"SECRET_SCRIPT_BODY"}}
            ]
        })];
        Snapshot {
            key: "Data63/Main".into(),
            objects: vec![root, text, widget, obj("0/1", 99, 11, [0., 0., 10., 10.])],
            dtx: HashMap::from([(12, vec![1, 2, 3])]),
            ..Default::default()
        }
    }

    fn has_slot(t: &Value, name: &str) -> bool {
        t["slots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == name)
    }

    #[test]
    fn extracts_relative_reference_template_without_scripts() {
        let t = extract_template(&source(), 10).unwrap();
        assert_eq!(
            (&t["schema"], &t["version"], &t["picture"], &t["object"]),
            (&json!(SCHEMA), &json!(1), &json!("Data63/Main"), &json!(10))
        );
        assert_eq!(t["geometry"]["origin"], json!([100, 50]));
        assert_eq!(
            t["geometry"]["primitives"][0]["bounds"],
            json!([0, 0, 120, 60])
        );
        assert_eq!(
            t["geometry"]["primitives"][1]["bounds"],
            json!([10, 10, 60, 20])
        );
        assert_eq!(t["geometry"]["primitives"].as_array().unwrap().len(), 3);
        assert_eq!(t["texts"][0]["text"], "Pump && A");
        assert_eq!(t["links"][1]["expression"]["redacted"], true);
        assert_eq!(t["widgets"][0]["tag"], "W.AV");
        assert_eq!(t["widgets"][0]["dtx"]["present"], true);
        assert_eq!(t["popups"][0]["type"], "open_picture");
        assert_eq!(t["popups"][0]["target"], "Pop1");
        assert_eq!(t["checksum"]["algorithm"], "fnv1a64");
        for name in ["text@0", "link@0:7:100#0", "widget@1", "popup@1:e0:a0"] {
            assert!(has_slot(&t, name), "missing slot {name}");
        }
        assert!(!t.to_string().contains("SECRET_SCRIPT_BODY"));
    }

    #[test]
    fn plans_same_picture_preview_and_rejects_bad_inputs() {
        let src = source();
        let t = extract_template(&src, 10).unwrap();
        let params =
            json!({"dx":120,"dy":0,"values":{"text@0":"New label","link@0:7:100#0":"TAG.B"}});
        let plan = plan_template(&src, &t, &params).unwrap();
        assert_eq!(plan["preview_only"], true);
        assert_eq!(plan["verified_against_vendor"], false);
        assert_eq!(plan["must_review_copy_action"], true);
        assert_eq!(plan["scope"], "same_picture_only");
        assert_eq!(
            plan["new_position"]["source_bounds"],
            json!([100, 50, 120, 60])
        );
        assert_eq!(
            plan["new_position"]["suggested_bounds"],
            json!([220, 50, 120, 60])
        );
        let reps = plan["replacements"].as_array().unwrap();
        assert_eq!(reps.len(), 2);
        assert!(reps.iter().any(|r| r["slot"] == "text@0"
            && r["from"] == "Pump && A"
            && r["to"] == "New label"
            && r["changed"] == true));
        assert!(plan.to_string().contains("copy_id_and_action"));
        assert!(plan.get("spec").is_none() && plan.get("ops").is_none());
        assert!(!plan.to_string().contains("SECRET_SCRIPT_BODY"));

        let err = |p: Value| plan_template(&src, &t, &p).unwrap_err().to_string();
        assert!(err(json!({"dx":120,"dy":0,"values":{"missing":"x"}}))
            .contains("unknown template slot"));
        assert!(err(json!({"dx":120,"dy":0,"values":{"text@0":5}})).contains("must be a string"));
        assert!(err(json!({"dx":"120","dy":0,"values":{}})).contains("must be a finite number"));
        assert!(err(json!({"dx":120,"dy":0})).contains("exactly"));
        assert!(extract_template(&src, 999).is_err());
    }

    #[test]
    fn rejects_duplicate_ids_stale_and_tampered_templates() {
        let src = source();
        let t = extract_template(&src, 10).unwrap();
        let p = json!({"dx":0,"dy":0,"values":{}});

        let mut dup_scene = source();
        dup_scene.objects[3].id = Some(10);
        let msg = extract_template(&dup_scene, 10).unwrap_err().to_string();
        assert!(msg.contains("duplicate object id"), "{msg}");

        let mut dup_template = t.clone();
        let cloned = dup_template["geometry"]["primitives"][1].clone();
        dup_template["geometry"]["primitives"]
            .as_array_mut()
            .unwrap()
            .push(cloned);
        let dup_template = seal(dup_template);
        let msg = plan_template(&src, &dup_template, &p)
            .unwrap_err()
            .to_string();
        assert!(msg.contains("duplicate object ID"), "{msg}");

        let mut tampered = t.clone();
        tampered["geometry"]["primitives"][0]["bounds"][0] = json!(1);
        assert!(plan_template(&src, &tampered, &p)
            .unwrap_err()
            .to_string()
            .contains("checksum"));
        let resealed = seal(tampered);
        assert!(plan_template(&src, &resealed, &p)
            .unwrap_err()
            .to_string()
            .contains("does not match source"));

        let old = extract_template(&source(), 10).unwrap();
        let mut changed = source();
        changed.objects[1].text = Some("Changed".into());
        assert!(plan_template(&changed, &old, &p)
            .unwrap_err()
            .to_string()
            .contains("stale template"));

        let mut wrong_pic = source();
        wrong_pic.key = "Data63/Other".into();
        assert!(plan_template(&wrong_pic, &old, &p)
            .unwrap_err()
            .to_string()
            .contains("picture"));
    }
}
