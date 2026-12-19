//! Object-level picture differences, aligned by unique instance id.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use serde_json::{json, Value};
use snet_protocol::picture::{render_svg, PictureObject, PictureProp};

use super::Snapshot;
use crate::picture_scene::{annotate, SceneObject};

pub fn diff(before: &Snapshot, after: &Snapshot, visual: bool) -> Result<(Value, Option<String>)> {
    let (b_ids, b_missing) = collect(before);
    let (a_ids, a_missing) = collect(after);
    let (b_scene_raw, b_raw_ids) = raw_index(before);
    let (a_scene_raw, a_raw_ids) = raw_index(after);
    let b_paths = object_paths(before);
    let a_paths = object_paths(after);

    let mut pairs: Vec<(Option<u32>, usize, usize)> = Vec::new();
    let mut changes = Vec::new();
    let (mut b_marks, mut a_marks, mut covered_dtx) =
        (HashSet::new(), HashSet::new(), HashSet::new());

    let ids = b_ids
        .keys()
        .chain(a_ids.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    for id in ids {
        let b = b_ids.get(&id).map_or(&[][..], Vec::as_slice);
        let a = a_ids.get(&id).map_or(&[][..], Vec::as_slice);
        match (b.len(), a.len()) {
            (1, 1) => pairs.push((Some(id), b[0], a[0])),
            (1, 0) => {
                b_marks.insert(b[0]);
                changes.push(json!({
                    "kind": "removed", "id": id, "path": before.objects[b[0]].path,
                    "before": object_json(&before.objects[b[0]]), "dtx": dtx_value(before.dtx.get(&id))
                }));
                covered_dtx.insert(id);
            }
            (0, 1) => {
                a_marks.insert(a[0]);
                changes.push(json!({
                    "kind": "added", "id": id, "path": after.objects[a[0]].path,
                    "after": object_json(&after.objects[a[0]]), "dtx": dtx_value(after.dtx.get(&id))
                }));
                covered_dtx.insert(id);
            }
            _ => {
                b_marks.extend(b.iter().copied());
                a_marks.extend(a.iter().copied());
                changes.push(json!({
                    "kind": "ambiguous", "id": id, "reason": "duplicate id",
                    "before": b.iter().map(|&i| brief(&before.objects[i])).collect::<Vec<_>>(),
                    "after": a.iter().map(|&i| brief(&after.objects[i])).collect::<Vec<_>>()
                }));
            }
        }
    }
    if !b_missing.is_empty() || !a_missing.is_empty() {
        b_marks.extend(b_missing.iter().copied());
        a_marks.extend(a_missing.iter().copied());
        changes.push(json!({
            "kind": "ambiguous", "reason": "missing id",
            "before": b_missing.iter().map(|&i| brief(&before.objects[i])).collect::<Vec<_>>(),
            "after": a_missing.iter().map(|&i| brief(&after.objects[i])).collect::<Vec<_>>()
        }));
    }

    // Id-less canvas/root properties are not equipment. Report a change without
    // pretending that the two containers could be paired by instance ID.
    let containers = |scene: &Snapshot, raw: &HashMap<&str, &PictureObject>| {
        scene
            .objects
            .iter()
            .filter(|o| structural(o))
            .filter_map(|o| raw.get(o.path.as_str()).map(|r| raw_local(r)))
            .collect::<Vec<_>>()
    };
    if containers(before, &b_scene_raw) != containers(after, &a_scene_raw) {
        changes.push(
            json!({"kind":"ambiguous","reason":"id-less picture or canvas properties changed"}),
        );
    }

    // Rank only matched objects so adding/removing one does not shift every other object.
    let mut rank_b = vec![0usize; pairs.len()];
    let mut by_b = (0..pairs.len()).collect::<Vec<_>>();
    by_b.sort_by_key(|&p| pairs[p].1);
    for (rank, &p) in by_b.iter().enumerate() {
        rank_b[p] = rank;
    }
    let mut rank_a = vec![0usize; pairs.len()];
    let mut by_a = (0..pairs.len()).collect::<Vec<_>>();
    by_a.sort_by_key(|&p| pairs[p].2);
    for (rank, &p) in by_a.iter().enumerate() {
        rank_a[p] = rank;
    }

    for (pi, &(id, bi, ai)) in pairs.iter().enumerate() {
        let (b, a) = (&before.objects[bi], &after.objects[ai]);
        let mut fields = scene_diffs(b, a);
        let raw_b = raw_for(b, &b_scene_raw, &b_raw_ids);
        let raw_a = raw_for(a, &a_scene_raw, &a_raw_ids);
        match (raw_b, raw_a) {
            (Some(x), Some(y)) => fields.extend(raw_diffs(x, y)),
            (x, y) if x.is_some() || y.is_some() => {
                fields.push(
                    json!({"field": "raw", "before": x.map(raw_local), "after": y.map(raw_local)}),
                );
            }
            _ => {}
        }
        let (pb, pa) = (parent_of(&b_paths, b), parent_of(&a_paths, a));
        if parent_key(pb) != parent_key(pa) {
            fields.push(
                json!({"field": "parent", "before": parent_json(pb), "after": parent_json(pa)}),
            );
        }
        if rank_b[pi] != rank_a[pi] {
            fields.push(json!({"field": "order", "before": rank_b[pi], "after": rank_a[pi]}));
        }
        if let Some(id) = id {
            covered_dtx.insert(id);
            let (db, da) = (before.dtx.get(&id), after.dtx.get(&id));
            if db != da {
                fields.push(dtx_field(db, da));
            }
        }
        if !fields.is_empty() {
            b_marks.insert(bi);
            a_marks.insert(ai);
            changes.push(json!({
                "kind": "modified", "id": id, "before_path": b.path, "after_path": a.path,
                "fields": fields
            }));
        }
    }

    // A .dtx record can change even when no aligned scene object covers it.
    let dtx_ids = before
        .dtx
        .keys()
        .chain(after.dtx.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    for id in dtx_ids {
        if covered_dtx.contains(&id) {
            continue;
        }
        let (db, da) = (before.dtx.get(&id), after.dtx.get(&id));
        if db != da {
            changes.push(json!({
                "kind": "modified", "id": id, "scope": "dtx", "fields": [dtx_field(db, da)]
            }));
        }
    }

    let count = |kind: &str| changes.iter().filter(|c| c["kind"] == kind).count();
    let report = json!({
        "key": before.key, "before_key": before.key, "after_key": after.key,
        "key_changed": before.key != after.key,
        "counts": {
            "added": count("added"), "removed": count("removed"),
            "modified": count("modified"), "ambiguous": count("ambiguous"),
        },
        "changes": changes,
    });
    let html = if visual {
        let mut bi = b_marks.into_iter().collect::<Vec<_>>();
        bi.sort_unstable();
        let mut ai = a_marks.into_iter().collect::<Vec<_>>();
        ai.sort_unstable();
        let b_svg = render_svg(&before.picture, &before.dtx, None, &HashMap::new());
        let a_svg = render_svg(&after.picture, &after.dtx, None, &HashMap::new());
        let b_marked = annotate(&super::without_titles(&b_svg), &before.objects, &bi)?;
        let a_marked = annotate(&super::without_titles(&a_svg), &after.objects, &ai)?;
        Some(render_html(&report, &b_marked, &a_marked))
    } else {
        None
    };
    Ok((report, html))
}

fn structural(o: &SceneObject) -> bool {
    matches!(o.kind, 1001 | 101) && o.id.is_none()
}

fn collect(s: &Snapshot) -> (BTreeMap<u32, Vec<usize>>, Vec<usize>) {
    let mut ids: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut missing = Vec::new();
    for (i, o) in s.objects.iter().enumerate() {
        if structural(o) {
            continue;
        }
        match o.id {
            Some(id) => ids.entry(id).or_default().push(i),
            None => missing.push(i),
        }
    }
    (ids, missing)
}

fn object_paths(s: &Snapshot) -> HashMap<&str, &SceneObject> {
    s.objects.iter().map(|o| (o.path.as_str(), o)).collect()
}

type RawPaths<'a> = HashMap<String, &'a PictureObject>;
type RawIds<'a> = HashMap<u32, Vec<&'a PictureObject>>;

fn raw_index<'a>(snapshot: &'a Snapshot) -> (HashMap<&'a str, &'a PictureObject>, RawIds<'a>) {
    let (mut by_path, mut by_id) = (HashMap::new(), HashMap::new());
    for (i, root) in snapshot.picture.roots.iter().enumerate() {
        index_raw(root, i.to_string(), &mut by_path, &mut by_id);
    }
    let scene = snapshot
        .objects
        .iter()
        .filter_map(|o| {
            by_path
                .get(&o.path)
                .filter(|r| r.instance_id() == o.id)
                .map(|r| (o.path.as_str(), *r))
        })
        .collect();
    (scene, by_id)
}

fn index_raw<'a>(
    object: &'a PictureObject,
    path: String,
    by_path: &mut RawPaths<'a>,
    by_id: &mut RawIds<'a>,
) {
    if let Some(id) = object.instance_id() {
        by_id.entry(id).or_default().push(object);
    }
    by_path.insert(path.clone(), object);
    for (i, child) in object.children.iter().enumerate() {
        index_raw(child, format!("{path}/{i}"), by_path, by_id);
    }
}

fn raw_for<'a>(
    o: &SceneObject,
    scene: &HashMap<&str, &'a PictureObject>,
    by_id: &RawIds<'a>,
) -> Option<&'a PictureObject> {
    scene.get(o.path.as_str()).copied().or_else(|| {
        o.id.and_then(|id| by_id.get(&id).filter(|v| v.len() == 1).map(|v| v[0]))
    })
}

fn parent_of<'a>(
    paths: &HashMap<&str, &'a SceneObject>,
    o: &SceneObject,
) -> Option<&'a SceneObject> {
    let parent = o.path.rsplit_once('/').map(|(p, _)| p)?;
    paths.get(parent).copied()
}

fn parent_key(parent: Option<&SceneObject>) -> String {
    match parent {
        None => "root".into(),
        Some(p) => match p.id {
            Some(id) => format!("id:{id}"),
            None => format!("node:{}:{}", p.kind, p.name.as_deref().unwrap_or("")),
        },
    }
}

fn parent_json(parent: Option<&SceneObject>) -> Value {
    parent.map_or_else(
        || json!({"id": null, "kind": null, "path": "", "name": null}),
        |p| json!({"id": p.id, "kind": p.kind, "path": p.path, "name": p.name}),
    )
}

fn safe_num(value: f64) -> Value {
    if value.is_finite() {
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    } else {
        json!(if value.is_nan() {
            "NaN"
        } else if value.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        })
    }
}

fn bounds_json(bounds: Option<[f64; 4]>) -> Value {
    bounds.map_or(Value::Null, |b| {
        Value::Array(b.iter().map(|v| safe_num(*v)).collect())
    })
}

fn vertices_json(vertices: &[[f64; 2]]) -> Value {
    Value::Array(
        vertices
            .iter()
            .map(|p| json!([safe_num(p[0]), safe_num(p[1])]))
            .collect(),
    )
}

fn scene_diffs(b: &SceneObject, a: &SceneObject) -> Vec<Value> {
    let mut out = Vec::new();
    {
        let mut push = |field: &str, before: Value, after: Value| {
            if before != after {
                out.push(json!({"field": field, "before": before, "after": after}));
            }
        };
        push("kind", json!(b.kind), json!(a.kind));
        push("name", json!(b.name), json!(a.name));
        push("text", json!(b.text), json!(a.text));
        push("bounds", bounds_json(b.bounds), bounds_json(a.bounds));
        push(
            "vertices",
            vertices_json(&b.vertices),
            vertices_json(&a.vertices),
        );
        push("links", link_summary(b), link_summary(a));
        push(
            "events",
            super::bindings::redact(&json!(b.events)),
            super::bindings::redact(&json!(a.events)),
        );
        push("widget_tag", json!(b.widget_tag), json!(a.widget_tag));
        push("line_style", json!(b.line_style), json!(a.line_style));
        push("warnings", json!(b.warnings), json!(a.warnings));
    }
    out
}

fn prop_entries(props: &[PictureProp]) -> BTreeMap<String, &PictureProp> {
    let (mut seen, mut map) = (HashMap::<String, usize>::new(), BTreeMap::new());
    for prop in props {
        let base = format!("{}:{}", prop.class, prop.id);
        let n = seen.entry(base.clone()).or_insert(0);
        let key = if *n == 0 { base } else { format!("{base}#{n}") };
        *n += 1;
        map.insert(key, prop);
    }
    map
}

fn link_summary(object: &SceneObject) -> Value {
    Value::Array(
        object
            .links
            .iter()
            .map(|v| {
                if v["script_type"] == "script" {
                    super::bindings::redact(v)
                } else {
                    v.clone()
                }
            })
            .collect(),
    )
}

fn record_summary<T: serde::Serialize>(record: &T) -> Value {
    let bytes = serde_json::to_vec(record).expect("serializable record");
    json!({"bytes":bytes.len(),"crc32":snet_protocol::crc32::ieee(&bytes)})
}

fn prop_json(prop: &PictureProp) -> Value {
    json!({"class":prop.class,"id":prop.id,"fields": prop.fields, "links": record_summary(&prop.links)})
}
fn prop_opt(prop: Option<&PictureProp>) -> Value {
    prop.map_or(Value::Null, prop_json)
}

fn raw_local(object: &PictureObject) -> Value {
    json!({"kind": object.kind, "props": object.props.iter().map(prop_json).collect::<Vec<_>>(), "events": record_summary(&object.events)})
}

fn raw_diffs(b: &PictureObject, a: &PictureObject) -> Vec<Value> {
    let mut out = Vec::new();
    if b.kind != a.kind {
        out.push(json!({"field": "raw.kind", "before": b.kind, "after": a.kind}));
    }
    if b.events != a.events {
        out.push(json!({"field": "raw.events", "before": record_summary(&b.events), "after": record_summary(&a.events)}));
    }
    if b.props == a.props {
        return out;
    }
    let (bp, ap) = (prop_entries(&b.props), prop_entries(&a.props));
    let keys = bp.keys().chain(ap.keys()).cloned().collect::<BTreeSet<_>>();
    if b.props
        .iter()
        .map(|p| (p.class, p.id))
        .ne(a.props.iter().map(|p| (p.class, p.id)))
        && bp.keys().eq(ap.keys())
    {
        out.push(json!({"field":"property_order"}));
    }
    for key in keys {
        if bp.get(&key) != ap.get(&key) {
            let bv = prop_opt(bp.get(&key).copied());
            let av = prop_opt(ap.get(&key).copied());
            out.push(json!({"field": format!("prop:{key}"), "before": bv, "after": av}));
        }
    }
    out
}

fn object_json(o: &SceneObject) -> Value {
    json!({
        "path": o.path, "id": o.id, "kind": o.kind, "name": o.name, "text": o.text,
        "bounds": bounds_json(o.bounds), "vertices": vertices_json(&o.vertices),
        "links": link_summary(o), "events": super::bindings::redact(&json!(o.events)), "widget_tag": o.widget_tag,
        "line_style": o.line_style, "warnings": o.warnings,
    })
}

fn brief(o: &SceneObject) -> Value {
    json!({"path": o.path, "kind": o.kind, "name": o.name, "text": o.text, "bounds": bounds_json(o.bounds)})
}

fn dtx_value(record: Option<&Vec<u8>>) -> Value {
    let Some(record) = record else {
        return Value::Null;
    };
    json!({"len": record.len(), "crc32": snet_protocol::crc32::ieee(record)})
}

fn dtx_field(before: Option<&Vec<u8>>, after: Option<&Vec<u8>>) -> Value {
    let (bl, al) = (before.map_or(0, Vec::len), after.map_or(0, Vec::len));
    let (mut changed, mut first) = (0, None);
    for i in 0..bl.max(al) {
        if before.and_then(|v| v.get(i)) != after.and_then(|v| v.get(i)) {
            changed += 1;
            first.get_or_insert(i);
        }
    }
    let mut value = json!({
        "field": "dtx", "before": dtx_value(before), "after": dtx_value(after), "changed_bytes": changed
    });
    if let Some(first) = first {
        value["first_offset"] = json!(first);
    }
    value
}

fn esc(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

fn render_html(report: &Value, before_svg: &str, after_svg: &str) -> String {
    let frame = |svg: &str| {
        esc(&format!("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\"><style>body{{margin:0}} svg{{width:100%;height:auto}}</style>{svg}"))
    };
    let (counts, mut rows) = (&report["counts"], String::new());
    for change in report["changes"].as_array().into_iter().flatten() {
        let id = change["id"]
            .as_u64()
            .map_or_else(|| "-".into(), |n| n.to_string());
        let path = change["before_path"]
            .as_str()
            .or_else(|| change["after_path"].as_str())
            .or_else(|| change["path"].as_str())
            .unwrap_or("");
        let fields = change["fields"]
            .as_array()
            .map(|f| {
                f.iter()
                    .filter_map(|x| x["field"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let detail = if fields.is_empty() {
            change["reason"].as_str().unwrap_or("").to_owned()
        } else {
            fields
        };
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(change["kind"].as_str().unwrap_or("")),
            esc(&id),
            esc(path),
            esc(&detail)
        ));
    }
    format!(
        r##"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>画面差异 {key}</title>
<style>body{{margin:0;background:#f2f6fa;color:#172d42;font:14px system-ui,sans-serif;padding:20px}}h1{{font-size:22px}}table{{border-collapse:collapse;width:100%;background:#fff}}td,th{{border:1px solid #dce7ef;padding:5px 8px;text-align:left;vertical-align:top}}.grid{{display:grid;grid-template-columns:1fr 1fr;gap:14px;margin-top:16px}}.grid iframe{{width:100%;height:72vh;border:1px solid #dce7ef;background:#000}}</style>
<h1>画面差异 · {key}</h1><p>新增 {added} · 删除 {removed} · 修改 {modified} · 歧义 {ambiguous}</p>
<table><thead><tr><th>类型</th><th>ID</th><th>路径</th><th>字段 / 原因</th></tr></thead><tbody>{rows}</tbody></table>
<div class="grid"><section><h2>修改前</h2><iframe sandbox="" srcdoc="{before}"></iframe></section><section><h2>修改后</h2><iframe sandbox="" srcdoc="{after}"></iframe></section></div>
</html>"##,
        key = esc(report["key"].as_str().unwrap_or("")),
        added = counts["added"],
        removed = counts["removed"],
        modified = counts["modified"],
        ambiguous = counts["ambiguous"],
        before = frame(before_svg),
        after = frame(after_svg),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::picture::Picture;

    fn obj(id: Option<u32>, path: &str, kind: u32, bounds: [f64; 4]) -> SceneObject {
        let mut o = SceneObject::default();
        o.id = id;
        o.path = path.into();
        o.kind = kind;
        o.bounds = Some(bounds);
        o
    }

    fn snapshot(key: &str, objects: Vec<SceneObject>) -> Snapshot {
        Snapshot {
            key: key.into(),
            picture: Picture::default(),
            objects,
            dtx: HashMap::new(),
        }
    }

    fn prop(id: u32, value: &str) -> PictureProp {
        PictureProp {
            class: 7,
            id,
            fields: vec![
                "1".into(),
                "0".into(),
                "0".into(),
                "30".into(),
                "0".into(),
                value.into(),
            ],
            links: vec![],
        }
    }

    fn raw(
        kind: u32,
        props: Vec<PictureProp>,
        events: Vec<String>,
        children: Vec<PictureObject>,
    ) -> PictureObject {
        PictureObject {
            kind,
            props,
            events,
            children,
        }
    }

    fn field_names(change: &Value) -> Vec<&str> {
        change["fields"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["field"].as_str())
            .collect()
    }

    #[test]
    fn adding_an_object_does_not_shift_other_objects() {
        let before = snapshot(
            "p",
            vec![
                obj(Some(1), "0/0", 11, [0.0, 0.0, 10.0, 10.0]),
                obj(Some(2), "0/1", 11, [20.0, 0.0, 10.0, 10.0]),
            ],
        );
        let after = snapshot(
            "p",
            vec![
                obj(Some(3), "0/0", 11, [5.0, 5.0, 5.0, 5.0]),
                obj(Some(1), "0/1", 11, [0.0, 0.0, 10.0, 10.0]),
                obj(Some(2), "0/2", 11, [20.0, 0.0, 10.0, 10.0]),
            ],
        );
        let (report, html) = diff(&before, &after, false).unwrap();
        assert_eq!(
            report["counts"],
            json!({"added":1,"removed":0,"modified":0,"ambiguous":0})
        );
        assert_eq!(report["changes"][0]["kind"], "added");
        assert_eq!(report["changes"][0]["id"], 3);
        assert!(html.is_none());
    }

    #[test]
    fn compares_decoded_raw_and_dtx_fields() {
        let make_raw = |text: &str, color: &str, event: &str| {
            raw(
                11,
                vec![
                    prop(1, "10"),
                    prop(2, "20"),
                    prop(3, "30"),
                    prop(4, "40"),
                    prop(100, text),
                    prop(107, color),
                    prop(192, "7"),
                ],
                vec![event.into()],
                vec![],
            )
        };
        let mut before = snapshot("p", vec![obj(Some(7), "0/0", 11, [10.0, 20.0, 30.0, 40.0])]);
        before.picture = Picture {
            roots: vec![make_raw("\"old\"", "\"#ff0000\"", "old")],
        };
        before.objects[0].text = Some("old".into());
        before.objects[0].links = vec![json!({"expression": "A"})];
        before.dtx.insert(7, vec![1, 2, 3]);
        let mut after = snapshot("p", vec![obj(Some(7), "0/1", 31, [11.0, 22.0, 33.0, 44.0])]);
        after.picture = Picture {
            roots: vec![make_raw("\"new\"", "\"#00ff00\"", "new")],
        };
        after.objects[0].text = Some("new".into());
        after.objects[0].links = vec![json!({"expression": "B"})];
        after.objects[0].vertices = vec![[1.0, 2.0], [3.0, 4.0]];
        after.dtx.insert(7, vec![1, 9, 3]);
        let (report, _) = diff(&before, &after, false).unwrap();
        assert_eq!(report["counts"]["modified"], 1);
        let fields = report["changes"][0]["fields"].as_array().unwrap();
        let names = field_names(&report["changes"][0]);
        for expected in [
            "kind",
            "text",
            "bounds",
            "vertices",
            "links",
            "prop:7:107",
            "raw.events",
            "dtx",
        ] {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
        let dtx = fields.iter().find(|f| f["field"] == "dtx").unwrap();
        assert_eq!(dtx["changed_bytes"], 1);
        assert_eq!(dtx["first_offset"], 1);
    }

    #[test]
    fn duplicate_and_missing_ids_are_ambiguous_not_guessed() {
        let before = snapshot(
            "p",
            vec![
                obj(Some(1), "0/0", 11, [0.0, 0.0, 1.0, 1.0]),
                obj(Some(1), "0/1", 11, [0.0, 0.0, 2.0, 2.0]),
                obj(None, "0/2", 11, [0.0, 0.0, 3.0, 3.0]),
            ],
        );
        let after = snapshot(
            "p",
            vec![
                obj(Some(1), "0/0", 11, [0.0, 0.0, 9.0, 9.0]),
                obj(None, "0/1", 11, [0.0, 0.0, 8.0, 8.0]),
            ],
        );
        let (report, _) = diff(&before, &after, false).unwrap();
        assert_eq!(
            report["counts"],
            json!({"added":0,"removed":0,"modified":0,"ambiguous":2})
        );
        let reasons = report["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["reason"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert!(reasons.contains(&"duplicate id"));
        assert!(reasons.contains(&"missing id"));
    }

    #[test]
    fn detects_parent_ownership_and_relative_order() {
        let mut before = snapshot(
            "p",
            vec![
                obj(None, "0/0", 101, [0.0, 0.0, 100.0, 100.0]),
                obj(None, "0/1", 101, [100.0, 0.0, 100.0, 100.0]),
                obj(Some(1), "0/0/0", 11, [0.0, 0.0, 10.0, 10.0]),
                obj(Some(2), "0/1/0", 11, [0.0, 0.0, 10.0, 10.0]),
            ],
        );
        let mut after = snapshot(
            "p",
            vec![
                obj(None, "0/0", 101, [0.0, 0.0, 100.0, 100.0]),
                obj(None, "0/1", 101, [100.0, 0.0, 100.0, 100.0]),
                obj(Some(2), "0/0/0", 11, [0.0, 0.0, 10.0, 10.0]),
                obj(Some(1), "0/1/1", 11, [0.0, 0.0, 10.0, 10.0]),
            ],
        );
        before.objects[0].name = Some("left".into());
        before.objects[1].name = Some("right".into());
        after.objects[0].name = Some("left".into());
        after.objects[1].name = Some("right".into());
        before.objects[2].name = Some("one".into());
        after.objects[3].name = Some("one".into());
        let (report, _) = diff(&before, &after, false).unwrap();
        assert_eq!(report["counts"]["modified"], 2);
        let all = report["changes"].as_array().unwrap();
        for id in [1, 2] {
            let change = all.iter().find(|c| c["id"] == id).unwrap();
            let names = field_names(change);
            assert!(
                names.contains(&"parent") && names.contains(&"order"),
                "{names:?}"
            );
        }
    }

    #[test]
    fn visual_html_is_static_sandboxed_and_escaped() {
        let raw_pic = |text: &str| Picture {
            roots: vec![raw(
                1001,
                vec![prop(3, "800"), prop(4, "600")],
                vec![],
                vec![raw(
                    101,
                    vec![prop(3, "800"), prop(4, "600")],
                    vec![],
                    vec![raw(
                        11,
                        vec![
                            prop(1, "10"),
                            prop(2, "10"),
                            prop(3, "30"),
                            prop(4, "40"),
                            prop(100, text),
                            prop(192, "7"),
                        ],
                        vec![],
                        vec![],
                    )],
                )],
            )],
        };
        let mut before = snapshot(
            "p",
            vec![obj(Some(7), "0/0/0", 11, [10.0, 10.0, 30.0, 40.0])],
        );
        before.picture = raw_pic("\"old\"");
        let mut after = snapshot(
            "p",
            vec![obj(Some(7), "0/0/0", 11, [10.0, 10.0, 35.0, 40.0])],
        );
        after.picture = raw_pic("\"</script><img src=x onerror=1>\"");
        after.objects[0].text = Some("</script><img src=x onerror=1>".into());
        let (report, html) = diff(&before, &after, true).unwrap();
        let html = html.unwrap();
        assert_eq!(report["counts"]["modified"], 1);
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("sandbox=\"\"") && html.contains("srcdoc=\""));
        assert!(html.contains("data-snet-annotations"));
        assert!(!html.contains("<script") && !html.contains("<img"));
        assert_eq!(html.matches("<iframe").count(), 2);
    }
}
