//! Aggregate picture styles and bindings without inferring colour semantics or names.
use super::Snapshot;
use serde_json::{json, Value};
use snet_protocol::picture::{summarize_picture, PictureObject, PictureProp};
use std::collections::{BTreeMap, BTreeSet, HashMap};
const TOP: usize = 8;
const STATIC_LIMIT: usize = 12;
const LINK_LIMIT: usize = 16;
const ENTRIES_LIMIT: usize = 8;
fn num_key(v: f64) -> String {
    format!("{}", if v == 0.0 { 0.0 } else { v })
}
fn color_ref(v: f64) -> Option<u32> {
    v.is_finite()
        .then(|| (v.round() as i64 as u32) & 0x00ff_ffff)
}
fn hex_color(raw: u32) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        raw & 255,
        (raw >> 8) & 255,
        (raw >> 16) & 255
    )
}
fn color_kind(id: u32) -> Option<&'static str> {
    match id {
        28 | 29 | 41 | 42 | 108 => Some("fill"),
        107 => Some("text"),
        84 | 85 | 138 => Some("line"),
        _ => None,
    }
}
fn color_slot(kind: &str) -> usize {
    match kind {
        "fill" => 0,
        "text" => 1,
        _ => 2,
    }
}
fn prop_text(prop: &PictureProp) -> Option<String> {
    prop.fields
        .last()
        .map(|v| v.trim().trim_matches('"').to_owned())
        .filter(|v| !v.is_empty())
}
fn prop_num(prop: &PictureProp) -> Option<f64> {
    prop_text(prop)?.parse().ok()
}
fn rec_u32(record: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(record.get(at..at + 4)?.try_into().ok()?))
}
use crate::picture_index::record_text;
fn ranked(map: &BTreeMap<String, usize>, limit: usize) -> Value {
    let mut items: Vec<_> = map.iter().map(|(v, &n)| (n, v.clone())).collect();
    items.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let (distinct, total) = (items.len(), items.iter().map(|x| x.0).sum::<usize>());
    items.truncate(limit);
    let items: Vec<_> = items
        .into_iter()
        .map(|(count, value)| json!({"value": value, "count": count}))
        .collect();
    json!({"total": total, "distinct": distinct, "shown": items.len(),
        "truncated": distinct - items.len(), "items": items})
}
fn color_ranked(map: &BTreeMap<u32, usize>, limit: usize) -> Value {
    let mut items: Vec<_> = map.iter().map(|(&raw, &n)| (n, raw)).collect();
    items.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let (distinct, total) = (items.len(), items.iter().map(|x| x.0).sum::<usize>());
    items.truncate(limit);
    let items: Vec<_> = items
        .into_iter()
        .map(|(count, raw)| json!({"value": hex_color(raw), "raw": raw, "count": count}))
        .collect();
    json!({"total": total, "distinct": distinct, "shown": items.len(),
        "truncated": distinct - items.len(), "items": items})
}
#[derive(Default)]
struct Tally {
    pictures: usize,
    resolutions: BTreeMap<String, usize>,
    fonts: BTreeMap<String, usize>,
    sizes: BTreeMap<String, usize>,
    colors: [BTreeMap<u32, usize>; 3],
    styles: BTreeMap<String, usize>,
    widths: BTreeMap<String, usize>,
    composite: usize,
    gallery: usize,
    independent: usize,
    objects_with_links: usize,
    links: usize,
    objects_with_events: usize,
    events: usize,
}
fn add_color(map: &mut BTreeMap<u32, usize>, raw: Option<u32>) {
    if let Some(raw) = raw {
        *map.entry(raw).or_default() += 1;
    }
}
fn add_size(map: &mut BTreeMap<String, usize>, size: Option<f64>) {
    if let Some(v) = size.filter(|v| v.is_finite()) {
        *map.entry(num_key(v)).or_default() += 1;
    }
}
fn walk_profile(
    object: &PictureObject,
    inside: bool,
    dtx: &HashMap<u32, Vec<u8>>,
    out: &mut Tally,
) {
    let mut nested = inside;
    match object.kind {
        100 => {
            out.composite += 1;
            nested = true;
        }
        103 => {
            out.gallery += 1;
            nested = true;
        }
        1001 | 101 => {}
        _ if !inside => out.independent += 1,
        _ => {}
    }
    for prop in object.props.iter().filter(|p| p.class == 7) {
        if let Some(kind) = color_kind(prop.id) {
            add_color(
                &mut out.colors[color_slot(kind)],
                prop_num(prop).and_then(color_ref),
            );
        }
        if object.kind == 31 && prop.id == 101 {
            if let Some(font) = prop_text(prop) {
                *out.fonts.entry(font).or_default() += 1;
            }
        }
        if object.kind == 31 && prop.id == 103 {
            add_size(&mut out.sizes, prop_num(prop));
        }
        if matches!(prop.id, 80 | 81) {
            if let Some(v) = prop_num(prop).filter(|v| v.is_finite()) {
                let map = if prop.id == 80 {
                    &mut out.styles
                } else {
                    &mut out.widths
                };
                *map.entry(num_key(v)).or_default() += 1;
            }
        }
    }
    if let Some(record) = (object.kind == 104)
        .then(|| object.instance_id())
        .flatten()
        .and_then(|id| dtx.get(&id))
    {
        match record.len() {
            132 => {
                add_color(&mut out.colors[1], rec_u32(record, 12));
                add_color(&mut out.colors[0], rec_u32(record, 16));
                add_size(
                    &mut out.sizes,
                    rec_u32(record, 32).map(|v| f64::from(v) / 10.0),
                );
                if let Some(font) = record_text(record, 100, 32).filter(|f| !f.is_empty()) {
                    *out.fonts.entry(font).or_default() += 1;
                }
            }
            208 => {
                for at in [92, 96, 100] {
                    add_color(&mut out.colors[1], rec_u32(record, at));
                }
                add_color(&mut out.colors[0], rec_u32(record, 176).filter(|&v| v != 0));
                add_size(&mut out.sizes, rec_u32(record, 48).map(f64::from));
            }
            _ => {}
        }
    }
    for child in &object.children {
        walk_profile(child, nested, dtx, out);
    }
}
fn tag_candidates(tags: &[String]) -> Value {
    let (mut seps, mut suffixes, mut numbers) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let mut used = 0usize;
    for raw in tags {
        let tag = raw.trim();
        if tag.is_empty() {
            continue;
        }
        used += 1;
        let (mut sep_seen, mut segments, mut current) =
            (BTreeSet::new(), Vec::new(), String::new());
        for ch in tag.chars() {
            if ch.is_alphanumeric() {
                current.push(ch);
            } else {
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
                if !ch.is_whitespace() {
                    sep_seen.insert(ch.to_string());
                }
            }
        }
        if !current.is_empty() {
            segments.push(current);
        }
        for sep in sep_seen {
            *seps.entry(sep).or_default() += 1;
        }
        if segments.len() >= 2 {
            *suffixes.entry(segments.pop().unwrap()).or_default() += 1;
        }
        let (mut runs, mut digits) = (Vec::new(), 0usize);
        for ch in tag.chars() {
            if ch.is_ascii_digit() {
                digits += 1;
            } else if digits > 0 {
                runs.push(digits.to_string());
                digits = 0;
            }
        }
        if digits > 0 {
            runs.push(digits.to_string());
        }
        if !runs.is_empty() {
            *numbers.entry(runs.join(",")).or_default() += 1;
        }
    }
    json!({"tags": used, "separators": ranked(&seps, TOP),
        "suffixes": ranked(&suffixes, TOP), "numeric_structures": ranked(&numbers, TOP)})
}
fn station_of(key: &str) -> &str {
    key.split_once('/').map(|(p, _)| p).unwrap_or(key)
}
/// Per-picture-station style, colour, structure, binding and tag-candidate statistics.
pub fn profile(scenes: &[Snapshot], tags: &[String]) -> Value {
    let mut stations: BTreeMap<String, Tally> = BTreeMap::new();
    for shot in scenes {
        let out = stations
            .entry(station_of(&shot.key).to_owned())
            .or_default();
        out.pictures += 1;
        let summary = summarize_picture(&shot.picture, &shot.dtx);
        let size = format!("{}x{}", num_key(summary.width), num_key(summary.height));
        *out.resolutions.entry(size).or_default() += 1;
        for object in &shot.objects {
            if !object.links.is_empty() {
                out.objects_with_links += 1;
                out.links += object.links.len();
            }
            if !object.events.is_empty() {
                out.objects_with_events += 1;
                out.events += object.events.len();
            }
        }
        for root in &shot.picture.roots {
            walk_profile(root, false, &shot.dtx, out);
        }
    }
    let list: Vec<Value> = stations.iter().map(|(station, s)| json!({
        "station": station, "pictures": s.pictures,
        "resolutions": ranked(&s.resolutions, TOP), "fonts": ranked(&s.fonts, TOP),
        "font_sizes": ranked(&s.sizes, TOP),
        "colors": {"fill": color_ranked(&s.colors[0], TOP),
            "text": color_ranked(&s.colors[1], TOP), "line": color_ranked(&s.colors[2], TOP)},
        "line_styles": ranked(&s.styles, TOP), "line_widths": ranked(&s.widths, TOP),
        "structure": {"composite": s.composite, "gallery": s.gallery, "independent": s.independent},
        "links": {"objects": s.objects_with_links, "total": s.links},
        "events": {"objects": s.objects_with_events, "total": s.events}
    })).collect();
    json!({"schema_version": 1, "stations": list, "tag_candidates": tag_candidates(tags)})
}
fn object_index<'a>(
    objects: &'a [PictureObject],
    prefix: &str,
    out: &mut HashMap<String, &'a PictureObject>,
) {
    for (i, object) in objects.iter().enumerate() {
        let path = if prefix.is_empty() {
            i.to_string()
        } else {
            format!("{prefix}/{i}")
        };
        out.insert(path.clone(), object);
        object_index(&object.children, &path, out);
    }
}
fn walk_static_colors(object: &PictureObject, out: &mut BTreeMap<(u32, u32), usize>) {
    for prop in object
        .props
        .iter()
        .filter(|p| p.class == 7 && p.links.is_empty())
    {
        if color_kind(prop.id).is_some() {
            if let Some(raw) = prop_num(prop).and_then(color_ref) {
                *out.entry((prop.id, raw)).or_default() += 1;
            }
        }
    }
    for child in &object.children {
        walk_static_colors(child, out);
    }
}
fn trim_rule(rule: &mut Value) {
    let Some(entries) = rule.get_mut("entries").and_then(Value::as_array_mut) else {
        return;
    };
    let extra = entries.len().saturating_sub(ENTRIES_LIMIT);
    entries.truncate(ENTRIES_LIMIT);
    if extra > 0 {
        if let Some(obj) = rule.as_object_mut() {
            obj.insert("entries_truncated".into(), json!(extra));
        }
    }
}
fn picture_conventions(shot: &Snapshot) -> Value {
    let (mut event_kinds, mut action_types) = (BTreeMap::new(), BTreeMap::new());
    let (mut event_total, mut objects_with_events) = (0usize, 0usize);
    for object in &shot.objects {
        if !object.events.is_empty() {
            objects_with_events += 1;
        }
        for event in &object.events {
            event_total += 1;
            if let Some(kind) = event["kind"].as_str() {
                *event_kinds.entry(kind.to_owned()).or_default() += 1;
            }
            for action in event["actions"].as_array().into_iter().flatten() {
                if let Some(kind) = action["op"]["type"].as_str() {
                    *action_types.entry(kind.to_owned()).or_default() += 1;
                }
            }
        }
    }
    let mut static_colors = BTreeMap::new();
    for root in &shot.picture.roots {
        walk_static_colors(root, &mut static_colors);
    }
    let mut index = HashMap::new();
    object_index(&shot.picture.roots, "", &mut index);
    let (mut dynamic, mut dynamic_total) = (Vec::new(), 0usize);
    for object in &shot.objects {
        for link in &object.links {
            let Some(id) = link["property"]
                .as_str()
                .and_then(|p| p.strip_prefix("7:"))
                .and_then(|p| p.parse::<u32>().ok())
            else {
                continue;
            };
            let Some(category) = color_kind(id) else {
                continue;
            };
            dynamic_total += 1;
            let stored = index
                .get(&object.path)
                .and_then(|obj| obj.prop(id))
                .and_then(prop_num)
                .and_then(color_ref)
                .map(|raw| json!({"raw": raw, "value": hex_color(raw)}));
            let mut rule = link["rule"].clone();
            trim_rule(&mut rule);
            dynamic.push(json!({
                "path": object.path, "instance_id": object.id, "property": format!("7:{id}"),
                "category": category, "expression": if link["script_type"]=="script" { Value::Null } else { link["expression"].clone() },
                "script_type": link["script_type"], "source_type": link["source_type"],
                "stored_value": stored, "rule": rule
            }));
        }
    }
    dynamic.sort_by_key(|v| {
        (
            v["path"].as_str().unwrap_or("").to_owned(),
            v["property"].as_str().unwrap_or("").to_owned(),
            v["expression"].as_str().unwrap_or("").to_owned(),
        )
    });
    let dynamic_shown = dynamic.len().min(LINK_LIMIT);
    dynamic.truncate(dynamic_shown);
    let mut static_items: Vec<_> = static_colors.into_iter().collect();
    static_items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let static_total: usize = static_items.iter().map(|x| x.1).sum();
    let static_distinct = static_items.len();
    static_items.truncate(STATIC_LIMIT);
    let static_json: Vec<Value> = static_items
        .into_iter()
        .map(|((id, raw), count)| {
            json!({
        "property": format!("7:{id}"), "category": color_kind(id).unwrap_or(""),
        "raw": raw, "value": hex_color(raw), "count": count })
        })
        .collect();
    json!({
        "key": shot.key, "station": station_of(&shot.key), "objects": shot.objects.len(),
        "interactions": {"objects_with_events": objects_with_events, "events": event_total,
            "by_event": ranked(&event_kinds, TOP), "by_action_type": ranked(&action_types, TOP)},
        "colors": {
            "static": {"total": static_total, "distinct": static_distinct,
                "shown": static_json.len(), "truncated": static_distinct - static_json.len(),
                "items": static_json},
            "dynamic": {"total": dynamic_total, "shown": dynamic_shown,
                "truncated": dynamic_total - dynamic_shown, "links": dynamic}
        }
    })
}
/// Per-picture interaction counts and static/dynamic colour evidence.
pub fn conventions(scenes: &[Snapshot]) -> Value {
    let mut ordered: Vec<&Snapshot> = scenes.iter().collect();
    ordered.sort_by(|a, b| a.key.cmp(&b.key));
    json!({"schema_version": 1,
        "pictures": ordered.into_iter().map(picture_conventions).collect::<Vec<_>>()})
}
#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::picture::parse_picture;
    fn prop(id: u32, value: &str) -> String {
        format!("<P>\n7\n{id}\n1\n0\n0\n30\n0\n{value}\n</P>\n")
    }
    fn linked(id: u32, value: &str, expr: &str, rows: &[(u32, u32, u32)]) -> String {
        let body: String = rows
            .iter()
            .map(|(a, b, c)| format!("{a}\n{b}\n{c}\n"))
            .collect();
        format!("<P>\n7\n{id}\n1\n0\n0\n30\n0\n{value}\n<L>\n5\n\"{expr}\"\n2\n0\n\"\"\n0\n<r_st>\n9\n1\n3\n{}\n{body}</r_st>\n</L>\n</P>\n", rows.len())
    }
    fn obj(kind: u32, props: &[String], children: &str) -> String {
        format!(
            "<O>\n{kind}\n<Ps>\n{}</Ps>\n<Es>\n</Es>\n{children}</O>\n",
            props.concat()
        )
    }
    fn snap(key: &str, body: &str) -> Snapshot {
        let picture = parse_picture(&format!("<sfz>\n0\n</sfz>\n{body}")).unwrap();
        let objects = crate::picture_scene::extract(&picture, &HashMap::new());
        Snapshot {
            key: key.into(),
            picture,
            objects,
            dtx: HashMap::new(),
        }
    }
    fn canvas(w: u32, h: u32, children: &str) -> String {
        obj(
            1001,
            &[prop(3, &w.to_string()), prop(4, &h.to_string())],
            children,
        )
    }
    #[test]
    fn empty_input_is_stable() {
        let p = profile(&[], &[]);
        assert_eq!(
            (
                p["stations"].as_array().unwrap().len(),
                p["tag_candidates"]["separators"]["truncated"].as_u64(),
                conventions(&[])["pictures"].as_array().unwrap().len()
            ),
            (0, Some(0), 0)
        );
    }
    #[test]
    fn profile_separates_stations_styles_and_tags() {
        let text = obj(
            31,
            &[prop(101, "\"Arial\""), prop(103, "12"), prop(107, "255")],
            "",
        );
        let rect = obj(
            11,
            &[
                prop(28, "16711680"),
                prop(84, "65280"),
                prop(80, "3"),
                prop(81, "2"),
            ],
            "",
        );
        let combo = obj(100, &[], &obj(11, &[prop(28, "255")], ""));
        let gallery = obj(103, &[], &obj(11, &[], ""));
        let p1 = snap(
            "Data62/p1",
            &canvas(800, 600, &format!("{text}{rect}{combo}{gallery}")),
        );
        let p2 = snap(
            "Data63/p2",
            &canvas(
                1024,
                768,
                &obj(31, &[prop(101, "\"SimSun\""), prop(103, "10")], ""),
            ),
        );
        let tags: Vec<String> = ["TAG1102.AV", "TAG1103.AV", "PUMP02_Y"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let out = profile(&[p2, p1], &tags);
        let stations = out["stations"].as_array().unwrap();
        assert_eq!(stations.len(), 2);
        let a = &stations[0];
        assert_eq!(
            (
                a["station"].as_str(),
                a["resolutions"]["items"][0]["value"].as_str(),
                a["fonts"]["items"][0]["value"].as_str()
            ),
            (Some("Data62"), Some("800x600"), Some("Arial"))
        );
        assert_eq!(a["colors"]["fill"]["items"][0]["raw"], 255);
        assert_eq!(a["colors"]["line"]["items"][0]["raw"], 65280);
        assert_eq!(a["line_styles"]["items"][0]["value"], "3");
        assert_eq!(
            a["structure"],
            json!({"composite": 1, "gallery": 1, "independent": 2})
        );
        assert_eq!(
            (
                stations[1]["station"].as_str(),
                stations[1]["fonts"]["items"][0]["value"].as_str()
            ),
            (Some("Data63"), Some("SimSun"))
        );
        let tc = &out["tag_candidates"];
        assert_eq!(
            tc["separators"]["items"][0],
            json!({"value": ".", "count": 2})
        );
        assert_eq!(tc["suffixes"]["items"][0]["value"], "AV");
        assert_eq!(tc["numeric_structures"]["items"][0]["value"], "4");
    }
    #[test]
    fn conventions_keeps_opposite_color_tables_per_picture() {
        let expr = ".RF";
        let red_blue = [(0, 0, 255), (1, 1, 16711680)];
        let blue_red = [(0, 0, 16711680), (1, 1, 255)];
        let p1 = snap(
            "CS01/a",
            &canvas(
                800,
                600,
                &obj(11, &[prop(28, "0"), linked(28, "0", expr, &red_blue)], ""),
            ),
        );
        let p2 = snap(
            "CS01/b",
            &canvas(800, 600, &obj(11, &[linked(28, "0", expr, &blue_red)], "")),
        );
        let out = conventions(&[p1, p2]);
        let rows = out["pictures"].as_array().unwrap();
        let (a, b) = (&rows[0]["colors"], &rows[1]["colors"]);
        assert_eq!(
            (
                a["static"]["total"].as_u64(),
                a["dynamic"]["total"].as_u64()
            ),
            (Some(1), Some(1))
        );
        let la = &a["dynamic"]["links"][0];
        assert_eq!(
            (la["path"].as_str(), la["expression"].as_str()),
            (Some("0/0"), Some(expr))
        );
        assert_eq!(
            (
                la["rule"]["entries"][0]["value"].as_u64(),
                la["rule"]["entries"][1]["value"].as_u64()
            ),
            (Some(255), Some(16711680))
        );
        assert_eq!(b["static"]["total"], 0);
        let lb = &b["dynamic"]["links"][0];
        assert_eq!(
            (
                lb["rule"]["entries"][0]["value"].as_u64(),
                lb["rule"]["entries"][1]["value"].as_u64()
            ),
            (Some(16711680), Some(255))
        );
        assert_eq!(a["dynamic"]["truncated"], 0);
    }
    #[test]
    fn conventions_trims_wide_tables_and_orders_pictures() {
        let rows: Vec<_> = (0..10).map(|i| (i, i, i)).collect();
        let edge = linked(84, "0", "X", &rows);
        let p = snap("CS01/z", &canvas(800, 600, &obj(11, &[edge], "")));
        let q = snap("CS01/a", &canvas(800, 600, &obj(11, &[], "")));
        let out = conventions(&[p, q]);
        let list = out["pictures"].as_array().unwrap();
        assert_eq!(list[0]["key"], "CS01/a");
        let rule = &list[1]["colors"]["dynamic"]["links"][0]["rule"];
        assert_eq!(
            (
                rule["entries"].as_array().unwrap().len(),
                rule["entries_truncated"].as_u64()
            ),
            (ENTRIES_LIMIT, Some(2))
        );
    }
}
