//! Project-local picture knowledge: a versioned seed plus human confirmations.
//! Nothing here writes files. Fingerprints are version review, not authentication.
use super::Snapshot;
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Map, Value};
use snet_protocol::{crc32::ieee, picture::PictureObject};
use std::{collections::BTreeMap, fs, path::Path};

const SCHEMA_VERSION: u32 = 1;
const KIND: &str = "snet.picture_knowledge";
const RELATIONS: [&str; 4] = ["feeds", "connected", "standby_of", "device_type"];
const LIMITS: [&str; 5] = [
    "指纹校验只用于版本复核，不是身份或安全认证",
    "只有可信知识文档 confirmations 中明确填写并通过校验的条目才返回 user_confirmed",
    "画面关系是人工填写，工具不推断关系正确性",
    "根目录绑定使用规范化路径摘要，工程移动或复制后须重建知识副本",
    "不存原始工程、脚本或表达式正文",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Fp {
    bytes: u64,
    crc32: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct DtxFp {
    records: u64,
    bytes: u64,
    crc32: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RawFp {
    objects: u64,
    bytes: u64,
    crc32: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PicFp {
    dtx: DtxFp,
    unresolved: RawFp,
}

fn fp(bytes: &[u8]) -> Fp {
    Fp {
        bytes: bytes.len() as u64,
        crc32: ieee(bytes),
    }
}

fn parse<T: DeserializeOwned>(v: &Value, what: &str) -> Result<T> {
    serde_json::from_value(v.clone()).with_context(|| format!("invalid {what}"))
}

fn root_fp(root: &Path) -> Result<Fp> {
    let canonical = root
        .canonicalize()
        .with_context(|| format!("cannot resolve project root {}", root.display()))?;
    Ok(fp(canonical.to_string_lossy().as_bytes()))
}

pub(super) fn template_binding(root: &Path) -> Result<Value> {
    let cfg = if root.join("ProjectCfg.cfg").try_exists()? {
        Some(cfg_fp(root)?)
    } else {
        None
    };
    Ok(json!({"root":root_fp(root)?,"project_cfg":cfg}))
}

fn cfg_fp(root: &Path) -> Result<Fp> {
    let path = root.join("ProjectCfg.cfg");
    Ok(fp(&fs::read(&path).with_context(|| {
        format!("cannot read {}", path.display())
    })?))
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, u32::try_from(b.len()).unwrap_or(u32::MAX));
    out.extend_from_slice(b);
}

fn encode_object(out: &mut Vec<u8>, o: &PictureObject) {
    put_u32(out, o.kind);
    put_u32(out, o.props.len() as u32);
    for p in &o.props {
        put_u32(out, p.class);
        put_u32(out, p.id);
        put_u32(out, p.fields.len() as u32);
        for f in &p.fields {
            put_bytes(out, f.as_bytes());
        }
        put_u32(out, p.links.len() as u32);
        for link in &p.links {
            put_u32(out, link.len() as u32);
            for line in link {
                put_bytes(out, line.as_bytes());
            }
        }
    }
    put_u32(out, o.events.len() as u32);
    for e in &o.events {
        put_bytes(out, e.as_bytes());
    }
    put_u32(out, o.children.len() as u32);
    for c in &o.children {
        encode_object(out, c);
    }
}

// Conservative digest of the raw tree and scene projection: unresolved raw fields,
// script/expression text and decoded objects all change it; only hashes/lengths are stored.
pub(super) fn picture_version(scene: &Snapshot) -> Value {
    json!(picture_fp(scene))
}

fn picture_fp(scene: &Snapshot) -> PicFp {
    let mut records: Vec<_> = scene.dtx.iter().collect();
    records.sort_by_key(|(id, _)| **id);
    let mut dtx = Vec::new();
    let mut dtx_bytes = 0u64;
    for (id, data) in &records {
        put_u32(&mut dtx, **id);
        put_bytes(&mut dtx, data);
        dtx_bytes += data.len() as u64;
    }
    let mut raw = Vec::new();
    put_u32(&mut raw, scene.picture.roots.len() as u32);
    for root in &scene.picture.roots {
        encode_object(&mut raw, root);
    }
    let objects = serde_json::to_vec(&scene.objects).expect("SceneObject serializes");
    put_bytes(&mut raw, &objects);
    PicFp {
        dtx: DtxFp {
            records: records.len() as u64,
            bytes: dtx_bytes,
            crc32: ieee(&dtx),
        },
        unresolved: RawFp {
            objects: scene.objects.len() as u64,
            bytes: raw.len() as u64,
            crc32: ieee(&raw),
        },
    }
}

pub fn knowledge_seed(root: &Path, scenes: &[Snapshot]) -> Result<Value> {
    let root_binding = root_fp(root)?;
    let project_cfg = cfg_fp(root)?;
    let mut ordered: Vec<&Snapshot> = scenes.iter().collect();
    ordered.sort_by(|a, b| a.key.cmp(&b.key));
    ensure!(
        ordered.windows(2).all(|p| p[0].key != p[1].key),
        "duplicate picture key in scenes"
    );
    let mut pictures = Map::new();
    for scene in ordered {
        pictures.insert(scene.key.clone(), json!(picture_fp(scene)));
    }
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "kind": KIND,
        "identity_check": "version_review_not_authentication",
        "root_binding": root_binding,
        "project_cfg": project_cfg,
        "pictures": pictures,
        "confirmations": [],
        "limitations": LIMITS,
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Point {
    picture: String,
    object: u32,
}

#[derive(Clone, Debug)]
struct Entry {
    from: Point,
    to: Option<Point>,
    relation: String,
    note: String,
    source: Option<String>,
    confirmed_at: Option<String>,
}

type Reject = (String, String);

fn rej<T>(reason: &str, detail: impl Into<String>) -> Result<T, Reject> {
    Err((reason.into(), detail.into()))
}

fn parse_point(v: &Value, side: &str) -> Result<Point, Reject> {
    let Some(o) = v.as_object() else {
        return rej("malformed_reference", format!("{side} 必须是对象"));
    };
    if let Some(k) = o
        .keys()
        .find(|k| !matches!(k.as_str(), "picture" | "object"))
    {
        return rej("malformed_reference", format!("{side} 不支持字段 {k}"));
    }
    let Some(picture) = o
        .get("picture")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return rej(
            "malformed_reference",
            format!("{side}.picture 必须是非空字符串"),
        );
    };
    let Some(object) = o
        .get("object")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
    else {
        return rej(
            "malformed_reference",
            format!("{side}.object 必须是 u32 整数"),
        );
    };
    Ok(Point {
        picture: picture.into(),
        object,
    })
}

fn parse_entry(v: &Value) -> Result<Entry, Reject> {
    let Some(o) = v.as_object() else {
        return rej("malformed", "confirmation 必须是 JSON 对象");
    };
    if let Some(k) = o.keys().find(|k| {
        !matches!(
            k.as_str(),
            "from" | "to" | "relation" | "note" | "source" | "confirmed_at"
        )
    }) {
        return rej("illegal_field", format!("confirmation 不支持字段 {k}"));
    }
    let Some(relation) = o.get("relation").and_then(Value::as_str) else {
        return rej("illegal_relation", "relation 必须是字符串");
    };
    if !RELATIONS.contains(&relation) {
        return rej("illegal_relation", format!("不支持的 relation {relation}"));
    }
    let Some(note) = o
        .get("note")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return rej("missing_note", "note 必须是非空人工确认说明");
    };
    let Some(from) = o.get("from") else {
        return rej("malformed_reference", "缺少 from");
    };
    let from = parse_point(from, "from")?;
    let to = if relation == "device_type" {
        if o.contains_key("to") {
            return rej(
                "illegal_field",
                "device_type 只能包含 from 和 note，不能有 to",
            );
        }
        None
    } else {
        let Some(to) = o.get("to") else {
            return rej("malformed_reference", "缺少 to");
        };
        Some(parse_point(to, "to")?)
    };
    let optional = |key: &str| -> Result<Option<String>, Reject> {
        let Some(raw) = o.get(key) else {
            return Ok(None);
        };
        let Some(s) = raw.as_str().filter(|s| !s.trim().is_empty()) else {
            return rej("invalid_provenance", format!("{key} 必须是非空字符串"));
        };
        Ok(Some(s.to_owned()))
    };
    let confirmed_at = optional("confirmed_at")?;
    if confirmed_at
        .as_ref()
        .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_err())
    {
        return rej(
            "invalid_provenance",
            "confirmed_at 必须是含时区的 RFC 3339 时间",
        );
    }
    Ok(Entry {
        source: optional("source")?,
        confirmed_at,
        from,
        to,
        relation: relation.into(),
        note: note.into(),
    })
}

fn check_point(
    point: &Point,
    side: &str,
    seeds: &BTreeMap<String, PicFp>,
    scenes: &BTreeMap<&str, &Snapshot>,
    current: &BTreeMap<String, PicFp>,
) -> Result<(), Reject> {
    let Some(seeded) = seeds.get(&point.picture) else {
        return rej(
            "picture_unknown",
            format!("{side}: 画面 {} 不在知识种子中", point.picture),
        );
    };
    let Some(scene) = scenes.get(point.picture.as_str()) else {
        return rej(
            "picture_missing",
            format!("{side}: 当前未加载画面 {}", point.picture),
        );
    };
    let now = current
        .get(&point.picture)
        .expect("fingerprints follow scenes");
    if now != seeded {
        let what = match (now.dtx != seeded.dtx, now.unresolved != seeded.unresolved) {
            (true, true) => "DTX 与未解析字段",
            (true, false) => "DTX",
            (false, true) => "未解析字段",
            _ => "画面结构",
        };
        return rej(
            "fingerprint_changed",
            format!(
                "{side}: 画面 {} 的{what}指纹已变化，须重建知识种子",
                point.picture
            ),
        );
    }
    let count = scene
        .objects
        .iter()
        .filter(|o| o.id == Some(point.object))
        .count();
    if count == 0 {
        return rej(
            "object_missing",
            format!("{side}: 画面 {} 无对象 id {}", point.picture, point.object),
        );
    }
    if count > 1 {
        return rej(
            "object_id_not_unique",
            format!(
                "{side}: 画面 {} 对象 id {} 不唯一（{count} 个）",
                point.picture, point.object
            ),
        );
    }
    Ok(())
}

fn check_conflicts(entry: &Entry, accepted: &[Entry]) -> Result<(), Reject> {
    for prev in accepted {
        if prev.relation != entry.relation {
            if prev.relation == "device_type" || entry.relation == "device_type" {
                continue;
            }
            let (pf, pt) = (&prev.from, prev.to.as_ref().unwrap());
            let (ef, et) = (&entry.from, entry.to.as_ref().unwrap());
            if (pf == ef && pt == et) || (pf == et && pt == ef) {
                return rej(
                    "conflict",
                    format!(
                        "同一对象对存在不同关系 {} 与 {}",
                        prev.relation, entry.relation
                    ),
                );
            }
            continue;
        }
        let (pf, pt) = (&prev.from, prev.to.as_ref());
        let (ef, et) = (&entry.from, entry.to.as_ref());
        match entry.relation.as_str() {
            "device_type" if pf == ef => {
                if prev.note != entry.note {
                    return rej("conflict", "同一对象存在不同的 device_type 说明");
                }
                return rej("duplicate", "重复的 device_type 条目");
            }
            "connected" => {
                let (Some(pt), Some(et)) = (pt, et) else {
                    continue;
                };
                if (pf == ef && pt == et) || (pf == et && pt == ef) {
                    let detail = if pf == ef {
                        "重复的 connected 关系"
                    } else {
                        "connected 为无向关系，反向重复"
                    };
                    return rej("duplicate", detail);
                }
            }
            "feeds" | "standby_of" => {
                let (Some(pt), Some(et)) = (pt, et) else {
                    continue;
                };
                if pf == ef && pt == et {
                    return rej("duplicate", format!("重复的 {} 关系", entry.relation));
                }
                if pf == et && pt == ef {
                    return rej("conflict", format!("{} 关系反向成环", entry.relation));
                }
                if entry.relation == "standby_of" && pf == ef && pt != et {
                    return rej("conflict", "同一对象声明了多个 standby_of 目标");
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn valid_json(entry: &Entry) -> Value {
    let mut out = json!({
        "from": {"picture": entry.from.picture, "object": entry.from.object},
        "relation": entry.relation,
        "note": entry.note,
        "status": "user_confirmed",
    });
    if let Some(s) = &entry.source {
        out["source"] = json!(s);
    }
    if let Some(s) = &entry.confirmed_at {
        out["confirmed_at"] = json!(s);
    }
    if let Some(to) = &entry.to {
        out.as_object_mut().unwrap().insert(
            "to".into(),
            json!({"picture": to.picture, "object": to.object}),
        );
    }
    out
}

pub fn check_knowledge(root: &Path, scenes: &[Snapshot], doc: &Value) -> Result<Value> {
    let obj = doc
        .as_object()
        .context("knowledge document must be a JSON object")?;
    ensure!(
        obj.get("schema_version").and_then(Value::as_u64) == Some(SCHEMA_VERSION as u64),
        "unsupported knowledge schema_version (expected {SCHEMA_VERSION})"
    );
    ensure!(doc["kind"] == KIND, "unexpected knowledge document kind");
    let confirmations = obj
        .get("confirmations")
        .and_then(Value::as_array)
        .context("knowledge document must contain a confirmations array")?;
    let seed_root: Fp = parse(
        obj.get("root_binding").context("missing root_binding")?,
        "root_binding",
    )?;
    let seed_cfg: Fp = parse(
        obj.get("project_cfg").context("missing project_cfg")?,
        "project_cfg",
    )?;
    let seed_pictures = obj
        .get("pictures")
        .and_then(Value::as_object)
        .context("knowledge document must contain a pictures object")?;
    let mut seeds = BTreeMap::new();
    for (key, value) in seed_pictures {
        seeds.insert(key.clone(), parse::<PicFp>(value, key)?);
    }

    let current_root = root_fp(root)?;
    let current_cfg = cfg_fp(root)?;
    let (root_matches, cfg_matches) = (current_root == seed_root, current_cfg == seed_cfg);

    let mut scene_map: BTreeMap<&str, &Snapshot> = BTreeMap::new();
    for scene in scenes {
        ensure!(
            scene_map.insert(&scene.key, scene).is_none(),
            "duplicate picture key {} in scenes",
            scene.key
        );
    }
    let current: BTreeMap<String, PicFp> = scene_map
        .iter()
        .map(|(key, scene)| ((*key).to_string(), picture_fp(scene)))
        .collect();
    let mut changed_pictures = Vec::new();
    let mut missing_seed_pictures = Vec::new();
    for (key, seeded) in &seeds {
        match current.get(key) {
            Some(now) if now != seeded => changed_pictures.push(key.clone()),
            None => missing_seed_pictures.push(key.clone()),
            _ => {}
        }
    }
    let added_pictures: Vec<String> = current
        .keys()
        .filter(|key| !seeds.contains_key(*key))
        .cloned()
        .collect();

    let mut valid = Vec::new();
    let mut rejected = Vec::new();
    let mut parsed = Vec::new();
    let mut valid_by_relation: BTreeMap<String, u64> = BTreeMap::new();
    let mut rejected_by_reason: BTreeMap<String, u64> = BTreeMap::new();

    for raw in confirmations {
        let checked = parse_entry(raw).and_then(|entry| {
            if !root_matches {
                return rej("root_mismatch", "知识文档绑定的工程根目录与当前不一致");
            }
            if !cfg_matches {
                return rej(
                    "project_changed",
                    "ProjectCfg.cfg 内容指纹已变化，须重建知识种子",
                );
            }
            check_point(&entry.from, "from", &seeds, &scene_map, &current)?;
            if let Some(to) = &entry.to {
                check_point(to, "to", &seeds, &scene_map, &current)?;
                if &entry.from == to {
                    return rej("self_loop", "from 与 to 指向同一对象");
                }
            }
            Ok(entry)
        });
        parsed.push(checked);
    }
    // A conflict disqualifies both sides, irrespective of file order. A true
    // duplicate contributes one fact and is reported at its later occurrence.
    for (index, raw) in confirmations.iter().enumerate() {
        let checked = parsed[index]
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|entry| {
                let mut duplicate = None;
                for (other_index, other) in parsed.iter().enumerate() {
                    if index == other_index {
                        continue;
                    }
                    let Ok(other) = other else { continue };
                    if let Err(reason) = check_conflicts(entry, std::slice::from_ref(other)) {
                        if reason.0 == "conflict" {
                            return Err(reason);
                        }
                        if other_index < index {
                            duplicate = Some(reason);
                        }
                    }
                }
                if let Some(d) = duplicate {
                    return Err(d);
                }
                Ok(entry)
            });
        match checked {
            Ok(entry) => {
                *valid_by_relation.entry(entry.relation.clone()).or_default() += 1;
                valid.push(valid_json(entry));
            }
            Err((reason, detail)) => {
                *rejected_by_reason.entry(reason.clone()).or_default() += 1;
                rejected.push(
                    json!({"index": index, "reason": reason, "detail": detail, "entry": raw}),
                );
            }
        }
    }
    let (valid_count, rejected_count) = (valid.len(), rejected.len());
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "kind": "snet.picture_knowledge_check",
        "identity_check": "version_review_not_authentication",
        "project": {
            "root_matches": root_matches,
            "project_cfg_matches": cfg_matches,
            "seed_root": seed_root,
            "current_root": current_root,
            "seed_project_cfg": seed_cfg,
            "current_project_cfg": current_cfg,
            "changed_pictures": changed_pictures,
            "missing_seed_pictures": missing_seed_pictures,
            "added_pictures": added_pictures,
        },
        "valid": valid,
        "rejected": rejected,
        "stats": {
            "seed_pictures": seeds.len(),
            "current_pictures": scenes.len(),
            "confirmations": confirmations.len(),
            "valid": valid_count,
            "rejected": rejected_count,
            "valid_by_relation": valid_by_relation,
            "rejected_by_reason": rejected_by_reason,
        },
        "limitations": LIMITS,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_scene::SceneObject;
    use snet_protocol::picture::{Picture, PictureProp};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);
    const PIC: &str = "Data63/Main";

    struct TempRoot(std::path::PathBuf);
    impl TempRoot {
        fn new(cfg: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!(
                "snet-knowledge-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("ProjectCfg.cfg"), cfg).unwrap();
            Self(path)
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scene(ids: &[u32], script: &str, dtx: &[u8]) -> Snapshot {
        let objects = ids
            .iter()
            .enumerate()
            .map(|(i, &id)| SceneObject {
                path: i.to_string(),
                id: Some(id),
                kind: 11,
                ..Default::default()
            })
            .collect();
        let mut picture = Picture::default();
        picture.roots.push(PictureObject {
            kind: 11,
            props: vec![PictureProp {
                class: 7,
                id: 192,
                fields: vec![script.into()],
                links: vec![],
            }],
            ..Default::default()
        });
        let mut map = std::collections::HashMap::new();
        if !dtx.is_empty() {
            map.insert(ids[0], dtx.to_vec());
        }
        Snapshot {
            key: PIC.into(),
            picture,
            objects,
            dtx: map,
        }
    }

    fn confirm(from: u32, to: Option<u32>, relation: &str, note: &str) -> Value {
        let mut v = json!({
            "from": {"picture": PIC, "object": from},
            "relation": relation,
            "note": note,
        });
        if let Some(object) = to {
            v.as_object_mut()
                .unwrap()
                .insert("to".into(), json!({"picture": PIC, "object": object}));
        }
        v
    }

    fn run(root: &Path, scenes: &[Snapshot], confs: Vec<Value>) -> Value {
        let mut doc = knowledge_seed(root, scenes).unwrap();
        doc["confirmations"] = json!(confs);
        check_knowledge(root, scenes, &doc).unwrap()
    }

    fn reasons(report: &Value) -> Vec<&str> {
        report["rejected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["reason"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn seed_has_hashes_only_and_accepts_valid_relations() {
        let root = TempRoot::new(b"cfg");
        let scenes = vec![scene(&[11, 12, 13, 14], "SECRET_SCRIPT", b"raw-dtx")];
        let seed = knowledge_seed(&root.0, &scenes).unwrap();
        assert_eq!(seed["schema_version"], 1);
        assert_eq!(seed["confirmations"], json!([]));
        assert_eq!(seed["project_cfg"]["crc32"], json!(ieee(b"cfg")));
        assert_eq!(seed["pictures"][PIC]["dtx"]["records"], 1);
        assert!(seed["pictures"][PIC]["unresolved"]["crc32"].is_u64());
        let text = seed.to_string();
        assert!(!text.contains("SECRET_SCRIPT"));
        assert!(!text.contains("raw-dtx"));
        assert!(!text.contains(root.0.to_string_lossy().as_ref()));

        let report = run(
            &root.0,
            &scenes,
            vec![
                confirm(11, Some(12), "feeds", "人工确认"),
                confirm(12, Some(13), "standby_of", "备用"),
                confirm(13, Some(14), "connected", "连接"),
                confirm(11, None, "device_type", "离心泵"),
            ],
        );
        assert_eq!(report["valid"].as_array().unwrap().len(), 4);
        assert!(report["rejected"].as_array().unwrap().is_empty());
        assert_eq!(report["valid"][0]["status"], "user_confirmed");
        assert!(report["valid"][0].get("to").is_some());
        assert!(report["valid"][3].get("to").is_none());
        assert_eq!(report["stats"]["valid_by_relation"]["device_type"], 1);
        assert_eq!(
            report["identity_check"],
            "version_review_not_authentication"
        );
    }

    #[test]
    fn rejects_stale_dtx_raw_and_other_project() {
        let root = TempRoot::new(b"cfg");
        let scenes = vec![scene(&[11, 12], "one", b"dtx1")];
        let mut doc = knowledge_seed(&root.0, &scenes).unwrap();
        doc["confirmations"] = json!([confirm(11, Some(12), "feeds", "人工确认")]);
        for changed in [
            scene(&[11, 12], "two", b"dtx1"),
            scene(&[11, 12], "one", b"dtx2"),
        ] {
            let report = check_knowledge(&root.0, &[changed], &doc).unwrap();
            assert_eq!(reasons(&report), vec!["fingerprint_changed"]);
        }
        fs::write(root.0.join("ProjectCfg.cfg"), b"changed").unwrap();
        let report = check_knowledge(&root.0, &scenes, &doc).unwrap();
        assert_eq!(reasons(&report), vec!["project_changed"]);
        assert_eq!(report["project"]["project_cfg_matches"], false);
        let other = TempRoot::new(b"cfg");
        let report = check_knowledge(&other.0, &scenes, &doc).unwrap();
        assert_eq!(reasons(&report), vec!["root_mismatch"]);
        assert_eq!(report["project"]["root_matches"], false);
    }

    #[test]
    fn rejects_bad_references_shape_and_ignores_claims() {
        let root = TempRoot::new(b"cfg");
        let scenes = vec![scene(&[11, 12, 13, 13], "s", b"d")];
        let mut forged = confirm(11, Some(12), "feeds", "伪造");
        forged["status"] = json!("user_confirmed");
        let mut bad_device = confirm(11, None, "device_type", "泵");
        bad_device["to"] = json!({"picture": PIC, "object": 12});
        let report = run(
            &root.0,
            &scenes,
            vec![
                confirm(11, Some(11), "feeds", "自环"),
                confirm(11, Some(99), "feeds", "缺失"),
                confirm(11, Some(13), "feeds", "重号"),
                confirm(11, None, "magic", "未知"),
                bad_device,
                confirm(11, Some(12), "feeds", " "),
                forged,
                json!({"from":{"picture":"Data63/Other","object":1},"to":{"picture":PIC,"object":12},"relation":"feeds","note":"未种"}),
                confirm(11, Some(12), "feeds", "有效"),
            ],
        );
        assert_eq!(
            reasons(&report),
            vec![
                "self_loop",
                "object_missing",
                "object_id_not_unique",
                "illegal_relation",
                "illegal_field",
                "missing_note",
                "illegal_field",
                "picture_unknown",
            ]
        );
        assert_eq!(report["valid"].as_array().unwrap().len(), 1);
        assert_eq!(report["stats"]["rejected_by_reason"]["self_loop"], 1);

        let mut doc = knowledge_seed(&root.0, &scenes).unwrap();
        doc["valid"] = json!([confirm(11, Some(12), "feeds", "顶层伪造")]);
        let report = check_knowledge(&root.0, &scenes, &doc).unwrap();
        assert!(report["valid"].as_array().unwrap().is_empty());
    }

    #[test]
    fn provenance_is_explicit_not_generated() {
        let root = TempRoot::new(b"cfg");
        let scenes = vec![scene(&[11, 12], "s", b"d")];
        let mut a = confirm(11, Some(12), "feeds", "核对");
        a["source"] = json!("review");
        a["confirmed_at"] = json!("2025-01-01T00:00:00Z");
        let mut b = a.clone();
        b["confirmed_at"] = json!("unknown");
        let report = run(&root.0, &scenes, vec![a, b]);
        assert_eq!(report["valid"][0]["source"], "review");
        assert_eq!(report["valid"][0]["confirmed_at"], "2025-01-01T00:00:00Z");
        assert_eq!(report["rejected"][0]["reason"], "invalid_provenance");
    }

    #[test]
    fn rejects_duplicates_and_conflicts() {
        let root = TempRoot::new(b"cfg");
        let scenes = vec![scene(&[11, 12, 13, 14, 15], "s", b"d")];
        let report = run(
            &root.0,
            &scenes,
            vec![
                confirm(11, Some(12), "feeds", "先"),
                confirm(11, Some(12), "feeds", "重复"),
                confirm(12, Some(11), "feeds", "反向"),
                confirm(11, Some(12), "connected", "异类"),
                confirm(13, Some(14), "connected", "连接"),
                confirm(14, Some(13), "connected", "反向连接"),
                confirm(11, None, "device_type", "泵"),
                confirm(11, None, "device_type", "阀"),
                confirm(11, Some(15), "standby_of", "备用"),
                confirm(11, Some(14), "standby_of", "又一备用"),
            ],
        );
        assert_eq!(report["stats"]["rejected_by_reason"]["conflict"], 8);
        assert_eq!(report["stats"]["rejected_by_reason"]["duplicate"], 1);
        assert_eq!(report["valid"].as_array().unwrap().len(), 1);
        assert_eq!(report["valid"][0]["relation"], "connected");
    }
}
