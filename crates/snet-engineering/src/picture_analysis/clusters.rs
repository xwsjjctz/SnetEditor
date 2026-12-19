//! Read-only candidate clusters seeded by behavioral primitives. Proximity, shared
//! targets and overlap are evidence only; no naming, colour or device type is inferred.
use super::Snapshot;
use crate::picture_scene::SceneObject;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use snet_protocol::picture::kind_name;
use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashMap, HashSet},
};

const EPS: f64 = 1e-9;
const MAX_MEMBERS: usize = 4096;
const MAX_AMBIGUOUS: usize = 4096;
const LIMITS: [&str; 5] = [
    "仅离线只读分析，不修改工程，不自动选为可编辑设备",
    "只寻找未编组候选，设备类型与运行语义未判定",
    "不依据工程命名或颜色；同色、相邻或重叠不等于同一设备",
    "不跨已有组合/图库边界，不做传递式扩张",
    "存在多个可竞争锚点时不自动分配，列入 ambiguous",
];

fn structural(kind: u32) -> bool {
    matches!(kind, 101 | 1001)
}
fn container(kind: u32) -> bool {
    matches!(kind, 100 | 103)
}
fn linear(kind: u32) -> bool {
    matches!(kind, 1..=5)
}
fn bounds(o: &SceneObject) -> Option<[f64; 4]> {
    let [x, y, w, h] = o.bounds?;
    let ok = [x, y, w, h, x + w, y + h].iter().all(|v| v.is_finite()) && w >= 0.0 && h >= 0.0;
    ok.then_some([x, y, w, h])
}
fn is_click(kind: &str) -> bool {
    matches!(
        kind,
        "left_down"
            | "left_click"
            | "left_double_click"
            | "right_down"
            | "right_click"
            | "right_double_click"
    )
}
fn click_events(o: &SceneObject) -> impl Iterator<Item = &Value> {
    o.events.iter().filter(|e| {
        e.get("kind").and_then(Value::as_str).is_some_and(is_click)
            && e.get("actions")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
    })
}
fn is_widget(o: &SceneObject) -> bool {
    matches!(o.kind, 104 | 201)
        || o.widget_tag
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
}
fn features(o: &SceneObject) -> Vec<&'static str> {
    let mut out = Vec::new();
    if !o.links.is_empty() {
        out.push("link");
    }
    if is_widget(o) {
        out.push("widget");
    }
    if click_events(o).next().is_some() {
        out.push("click_action");
    }
    out
}
fn strength(o: &SceneObject) -> u8 {
    if is_widget(o) {
        3
    } else if click_events(o).next().is_some() {
        2
    } else {
        1
    }
}
fn targets(o: &SceneObject) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(tag) = o
        .widget_tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert(tag.to_owned());
    }
    for link in &o.links {
        if link.get("script_type").and_then(Value::as_str) == Some("script") {
            continue;
        }
        if let Some(expr) = link
            .get("expression")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.insert(expr.to_owned());
        }
    }
    for ev in click_events(o) {
        for action in ev
            .get("actions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if action.pointer("/op/type").and_then(Value::as_str) == Some("assign") {
                if let Some(t) = action
                    .pointer("/op/target")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.insert(t.to_owned());
                }
            }
        }
    }
    out
}
fn shared(a: &BTreeSet<String>, b: &BTreeSet<String>) -> Vec<String> {
    a.intersection(b).cloned().collect()
}
fn rect_distance(a: [f64; 4], b: [f64; 4]) -> f64 {
    let axis = |a0: f64, a1: f64, b0: f64, b1: f64| {
        if a0 > b1 {
            a0 - b1
        } else if b0 > a1 {
            b0 - a1
        } else {
            0.0
        }
    };
    axis(a[0], a[0] + a[2], b[0], b[0] + b[2]).hypot(axis(a[1], a[1] + a[3], b[1], b[1] + b[3]))
}
fn round_dist(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}
fn inside_container(path: &str, containers: &HashSet<&str>) -> bool {
    let mut current = path;
    while let Some((parent, _)) = current.rsplit_once('/') {
        if containers.contains(parent) {
            return true;
        }
        current = parent;
    }
    false
}
fn screen_bounds(objects: &[SceneObject]) -> Option<([f64; 4], bool)> {
    let mut best: Option<[f64; 4]> = None;
    for o in objects.iter().filter(|o| structural(o.kind)) {
        if let Some(b) = bounds(o).filter(|b| b[2] > 0.0 && b[3] > 0.0) {
            if best.map_or(true, |e| b[2] * b[3] > e[2] * e[3]) {
                best = Some(b);
            }
        }
    }
    if let Some(b) = best {
        return Some((b, true));
    }
    let mut extent: Option<[f64; 4]> = None;
    for o in objects
        .iter()
        .filter(|o| !structural(o.kind) && !container(o.kind) && !linear(o.kind))
    {
        if let Some(b) = bounds(o) {
            extent = Some(match extent {
                None => [b[0], b[1], b[0] + b[2], b[1] + b[3]],
                Some([l, t, r, bt]) => [
                    l.min(b[0]),
                    t.min(b[1]),
                    r.max(b[0] + b[2]),
                    bt.max(b[1] + b[3]),
                ],
            });
        }
    }
    extent.map(|[l, t, r, b]| ([l, t, r - l, b - t], false))
}
fn whole_screen(b: [f64; 4], screen: Option<([f64; 4], bool)>) -> (bool, bool) {
    let Some((s, frame)) = screen else {
        return (false, false);
    };
    (
        s[2] > 0.0 && s[3] > 0.0 && b[2] >= s[2] * 0.8 && b[3] >= s[3] * 0.8,
        frame,
    )
}

struct Grid {
    cell: f64,
    cells: HashMap<(i64, i64), Vec<usize>>,
    large: Vec<usize>,
    all: Vec<usize>,
}
impl Grid {
    fn new(cell: f64) -> Self {
        Self {
            cell: cell.max(1.0),
            cells: HashMap::new(),
            large: Vec::new(),
            all: Vec::new(),
        }
    }
    fn at(&self, v: f64) -> i64 {
        (v / self.cell).floor().clamp(-1.0e15, 1.0e15) as i64
    }
    fn span(&self, b: [f64; 4], pad: f64) -> (i64, i64, i64, i64) {
        (
            self.at(b[0] - pad),
            self.at(b[0] + b[2] + pad),
            self.at(b[1] - pad),
            self.at(b[1] + b[3] + pad),
        )
    }
    fn insert(&mut self, idx: usize, b: [f64; 4], pad: f64) {
        self.all.push(idx);
        let (x0, x1, y0, y1) = self.span(b, pad);
        if x1.saturating_sub(x0) > 15 || y1.saturating_sub(y0) > 15 {
            self.large.push(idx);
            return;
        }
        for x in x0..=x1 {
            for y in y0..=y1 {
                self.cells.entry((x, y)).or_default().push(idx);
            }
        }
    }
    fn query(&self, b: [f64; 4]) -> Vec<usize> {
        let (x0, x1, y0, y1) = self.span(b, 0.0);
        if x1.saturating_sub(x0) > 15 || y1.saturating_sub(y0) > 15 {
            return self.all.clone();
        }
        let mut out = self.large.clone();
        for x in x0..=x1 {
            for y in y0..=y1 {
                if let Some(v) = self.cells.get(&(x, y)) {
                    out.extend_from_slice(v);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}
struct Claim {
    anchor: usize,
    distance: f64,
    shared: Vec<String>,
}
fn ambiguous_entry(
    scene: &Snapshot,
    member: usize,
    reason: &str,
    candidates: &[(usize, f64, Vec<String>)],
) -> Value {
    let evidence: Vec<Value> = candidates
        .iter()
        .map(|(a, d, s)| {
            json!({"anchor_path": scene.objects[*a].path, "distance": round_dist(*d),
                "shared_targets": s, "anchor_features": features(&scene.objects[*a])})
        })
        .collect();
    json!({
        "path": scene.objects[member].path,
        "kind": scene.objects[member].kind,
        "kind_name": kind_name(scene.objects[member].kind),
        "reason": reason,
        "candidates": candidates.iter().map(|(a, _, _)| scene.objects[*a].path.clone()).collect::<Vec<_>>(),
        "evidence": evidence,
    })
}

/// Find ungrouped device candidates around behavioral anchors within `radius` pixels.
pub fn clusters(scene: &Snapshot, radius: f64) -> Result<Value> {
    ensure!(
        radius.is_finite() && radius >= 0.0,
        "radius must be finite and non-negative"
    );
    let n = scene.objects.len();
    let containers: HashSet<&str> = scene
        .objects
        .iter()
        .filter(|o| container(o.kind))
        .map(|o| o.path.as_str())
        .collect();
    let screen = screen_bounds(&scene.objects);
    let mut geom: Vec<Option<[f64; 4]>> = vec![None; n];
    let mut is_anchor = vec![false; n];
    let mut eligible = Vec::new();
    let mut skipped_anchors = 0usize;
    for (i, o) in scene.objects.iter().enumerate() {
        if structural(o.kind)
            || container(o.kind)
            || linear(o.kind)
            || inside_container(&o.path, &containers)
        {
            continue;
        }
        let feat = features(o);
        let Some(b) = bounds(o) else {
            skipped_anchors += usize::from(!feat.is_empty());
            continue;
        };
        let (whole, frame) = whole_screen(b, screen);
        if whole && (feat.is_empty() || frame) {
            continue;
        }
        geom[i] = Some(b);
        is_anchor[i] = !feat.is_empty();
        eligible.push(i);
    }
    let mut target_sets: Vec<BTreeSet<String>> = vec![BTreeSet::new(); n];
    for &i in &eligible {
        target_sets[i] = targets(&scene.objects[i]);
    }
    let anchors: Vec<usize> = eligible.iter().copied().filter(|&i| is_anchor[i]).collect();
    let mut order = anchors.clone();
    order.sort_by_key(|&i| (Reverse(strength(&scene.objects[i])), i));
    let mut primary = vec![false; n];
    let mut assigned: Vec<Option<Claim>> = (0..n).map(|_| None).collect();
    let mut grid = Grid::new(radius);
    let (mut ambiguous, mut omitted_ambiguous) = (Vec::new(), 0usize);
    // Process anchors strongest-first. A candidate anchor can only belong to
    // a strictly stronger anchor with the same target. Peers never absorb peers.
    order.extend(eligible.iter().copied().filter(|&m| !is_anchor[m]));
    for m in order {
        let b = geom[m].unwrap();
        let mut choices = Vec::new();
        let mut nearest = f64::INFINITY;
        for a in grid.query(b) {
            let d = rect_distance(geom[a].unwrap(), b);
            if d > radius + EPS {
                continue;
            }
            let mut common = Vec::new();
            if is_anchor[m] {
                if strength(&scene.objects[a]) <= strength(&scene.objects[m]) {
                    continue;
                }
                common = shared(&target_sets[a], &target_sets[m]);
                if common.is_empty() {
                    continue;
                }
            } else if d < nearest - EPS {
                nearest = d;
                choices.clear();
            } else if d > nearest + EPS {
                continue;
            }
            choices.push((a, d, common));
        }
        match choices.len() {
            0 if is_anchor[m] => {
                primary[m] = true;
                grid.insert(m, b, radius);
            }
            0 => {}
            1 => {
                let (anchor, distance, shared) = choices.pop().unwrap();
                assigned[m] = Some(Claim {
                    anchor,
                    distance,
                    shared,
                });
            }
            _ if ambiguous.len() < MAX_AMBIGUOUS => {
                let reason = if is_anchor[m] {
                    "shared_target_tie"
                } else {
                    "distance_tie"
                };
                let count = choices.len();
                choices.truncate(32);
                let mut entry = ambiguous_entry(scene, m, reason, &choices);
                entry["total_candidates"] = json!(count);
                ambiguous.push(entry);
            }
            _ => omitted_ambiguous += 1,
        }
    }
    let mut grouped: HashMap<usize, Vec<usize>> = HashMap::new();
    for &m in &eligible {
        if let Some(claim) = &assigned[m] {
            grouped.entry(claim.anchor).or_default().push(m);
        }
    }
    let (mut clusters, mut omitted_members) = (Vec::new(), 0usize);
    for &a in &anchors {
        if !primary[a] {
            continue;
        }
        let (mut member_paths, mut evidence) = (Vec::new(), Vec::new());
        if let Some(members) = grouped.get(&a) {
            for &m in members {
                if member_paths.len() >= MAX_MEMBERS {
                    omitted_members += members.len() - member_paths.len();
                    break;
                }
                let claim = assigned[m].as_ref().unwrap();
                member_paths.push(scene.objects[m].path.clone());
                let relations: Vec<&str> = if claim.shared.is_empty() {
                    vec!["proximity"]
                } else {
                    vec!["proximity", "shared_target"]
                };
                evidence.push(json!({
                    "member_path": scene.objects[m].path, "relations": relations,
                    "distance": round_dist(claim.distance), "shared_targets": claim.shared,
                    "anchor_features": features(&scene.objects[a]),
                    "member_features": features(&scene.objects[m]),
                }));
            }
        }
        clusters.push(json!({
            "anchor_path": scene.objects[a].path, "member_paths": member_paths,
            "evidence": evidence, "status": "candidate",
        }));
    }
    let mut warnings = Vec::new();
    if skipped_anchors > 0 {
        warnings.push(format!(
            "{skipped_anchors} anchor object(s) lack usable bounds"
        ));
    }
    if omitted_members > 0 {
        warnings.push(format!(
            "{omitted_members} cluster member(s) omitted after limit {MAX_MEMBERS}"
        ));
    }
    if omitted_ambiguous > 0 {
        warnings.push(format!(
            "{omitted_ambiguous} ambiguous member(s) omitted after limit {MAX_AMBIGUOUS}"
        ));
    }
    let mut omitted_object_warnings = 0usize;
    for &i in &eligible {
        if (primary[i] || assigned[i].is_some()) && !scene.objects[i].warnings.is_empty() {
            if warnings.len() < 8 {
                for w in &scene.objects[i].warnings {
                    warnings.push(format!("{}: {w}", scene.objects[i].path));
                }
            } else {
                omitted_object_warnings += 1;
            }
        }
    }
    if omitted_object_warnings > 0 {
        warnings.push(format!(
            "{omitted_object_warnings} additional object warning(s) omitted"
        ));
    }
    Ok(json!({
        "picture": scene.key, "clusters": clusters, "ambiguous": ambiguous,
        "limitations": LIMITS, "warnings": warnings,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_scene::SceneObject;

    fn obj(path: &str, kind: u32, x: f64, y: f64, w: f64, h: f64) -> SceneObject {
        SceneObject {
            path: path.into(),
            kind,
            bounds: Some([x, y, w, h]),
            ..Default::default()
        }
    }
    fn text(path: &str, x: f64, y: f64, w: f64, h: f64) -> SceneObject {
        let mut o = obj(path, 31, x, y, w, h);
        o.text = Some("label".into());
        o
    }
    fn link(tag: &str) -> Vec<Value> {
        vec![json!({"expression": tag, "script_type": "single_point",
            "property": "7:100", "rule": {"kind": "direct"}})]
    }
    fn click(target: &str) -> Vec<Value> {
        vec![json!({"kind": "left_click", "actions": [
            {"code": 1, "op": {"type": "assign", "target": target,
                "method": {"type": "preset", "value": 1}}}
        ]})]
    }
    fn root() -> SceneObject {
        obj("0", 1001, 0.0, 0.0, 800.0, 600.0)
    }
    fn snap(objects: Vec<SceneObject>) -> Snapshot {
        Snapshot {
            key: "Data63/Main".into(),
            objects,
            ..Default::default()
        }
    }
    fn members(out: &Value, anchor: &str) -> Vec<String> {
        out["clusters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["anchor_path"] == anchor)
            .map(|c| {
                c["member_paths"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn clusters_ungrouped_parts_across_styles_overlap_and_shared_targets() {
        for (kind, style) in [(11, 0), (12, 7), (13, 3)] {
            let mut a = obj("0/0", 104, 100.0, 100.0, 30.0, 20.0);
            a.widget_tag = Some("TAG.AV".into());
            a.line_style = Some(style);
            let mut shape = obj("0/1", kind, 100.0, 100.0, 30.0, 20.0);
            shape.links = link("TAG.AV");
            shape.line_style = Some(style);
            let label = text("0/2", 100.0, 125.0, 40.0, 12.0);
            let out = clusters(&snap(vec![root(), a, shape, label]), 20.0).unwrap();
            assert_eq!(out["picture"], "Data63/Main");
            assert_eq!(out["clusters"].as_array().unwrap().len(), 1);
            let c = &out["clusters"][0];
            assert_eq!(
                (c["anchor_path"].as_str(), c["status"].as_str()),
                (Some("0/0"), Some("candidate"))
            );
            assert_eq!(c["member_paths"], json!(["0/1", "0/2"]));
            let ev = c["evidence"].as_array().unwrap();
            assert!(ev.iter().any(|e| e["member_path"] == "0/1"
                && e["relations"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("shared_target"))));
            assert!(ev.iter().any(|e| e["member_path"] == "0/2"
                && e["relations"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("proximity"))));
        }
    }

    #[test]
    fn shared_target_does_not_break_a_tie_by_drawing_order() {
        let mut a = obj("0/0", 104, 0., 10., 12., 10.);
        let mut b = obj("0/1", 104, 20., 10., 12., 10.);
        let mut m = obj("0/2", 11, 14., 10., 2., 10.);
        a.widget_tag = Some("T".into());
        b.widget_tag = Some("T".into());
        m.links = link("T");
        let out = clusters(&snap(vec![root(), a, b, m]), 30.).unwrap();
        assert_eq!(out["clusters"].as_array().unwrap().len(), 2);
        assert_eq!(out["ambiguous"][0]["reason"], "shared_target_tie");
    }

    #[test]
    fn adjacent_devices_stay_separate_and_ties_are_ambiguous() {
        let mut a = obj("0/0", 104, 100.0, 100.0, 30.0, 20.0);
        a.widget_tag = Some("A.AV".into());
        let mut b = obj("0/1", 104, 180.0, 100.0, 30.0, 20.0);
        b.widget_tag = Some("B.AV".into());
        let mut shape_b = obj("0/5", 11, 160.0, 100.0, 10.0, 10.0);
        shape_b.links = link("B.AV");
        let objects = vec![
            root(),
            a,
            b,
            text("0/2", 100.0, 125.0, 30.0, 10.0),
            text("0/3", 180.0, 125.0, 30.0, 10.0),
            text("0/4", 150.0, 105.0, 10.0, 10.0),
            shape_b,
        ];
        let out = clusters(&snap(objects), 30.0).unwrap();
        assert_eq!(out["clusters"].as_array().unwrap().len(), 2);
        assert_eq!(members(&out, "0/0"), vec!["0/2"]);
        assert_eq!(members(&out, "0/1"), vec!["0/3", "0/5"]);
        let ambiguous = out["ambiguous"].as_array().unwrap();
        assert_eq!(ambiguous.len(), 1);
        assert_eq!(
            (
                &ambiguous[0]["path"],
                &ambiguous[0]["reason"],
                &ambiguous[0]["candidates"]
            ),
            (
                &json!("0/4"),
                &json!("distance_tie"),
                &json!(["0/0", "0/1"])
            )
        );
        assert!(!out["clusters"].as_array().unwrap().iter().any(|c| {
            let m = c["member_paths"].as_array().unwrap();
            m.contains(&json!("0/4")) || m.contains(&json!("0/1"))
        }));
    }

    #[test]
    fn respects_group_and_gallery_boundaries_and_excludes_background_and_pipes() {
        let mut group_anchor = obj("0/2/0", 104, 20.0, 20.0, 20.0, 20.0);
        group_anchor.widget_tag = Some("G.AV".into());
        let mut gallery_child = obj("0/3/0", 11, 255.0, 265.0, 10.0, 10.0);
        gallery_child.links = link("A.AV");
        let mut anchor = obj("0/4", 104, 260.0, 270.0, 20.0, 20.0);
        anchor.widget_tag = Some("A.AV".into());
        let mut whole = obj("0/6", 11, 0.0, 0.0, 790.0, 590.0);
        whole.links = link("A.AV");
        let objects = vec![
            root(),
            obj("0/0", 11, 0.0, 0.0, 800.0, 600.0),
            obj("0/1", 1, 0.0, 300.0, 800.0, 0.0),
            obj("0/2", 100, 10.0, 10.0, 180.0, 120.0),
            group_anchor,
            text("0/2/1", 20.0, 45.0, 30.0, 10.0),
            obj("0/3", 103, 250.0, 260.0, 80.0, 60.0),
            gallery_child,
            anchor,
            text("0/5", 260.0, 295.0, 30.0, 10.0),
            whole,
        ];
        let out = clusters(&snap(objects), 25.0).unwrap();
        assert_eq!(out["clusters"].as_array().unwrap().len(), 1);
        assert_eq!(members(&out, "0/4"), vec!["0/5"]);
        assert_eq!(out["ambiguous"], json!([]));
        let text_out = out.to_string();
        for p in ["0/0", "0/1", "0/2/0", "0/2/1", "0/3/0", "0/6"] {
            assert!(!text_out.contains(&format!("\"{p}\"")), "unexpected {p}");
        }
    }

    #[test]
    fn no_transitive_expansion_click_anchors_and_script_redaction() {
        let mut a = obj("0/0", 104, 100.0, 100.0, 20.0, 20.0);
        a.links = vec![
            json!({"expression": "SECRET_SCRIPT_BODY", "script_type": "script",
            "property": "7:100", "rule": {"kind": "direct"}}),
        ];
        let mut click_anchor = obj("0/3", 11, 300.0, 100.0, 20.0, 20.0);
        click_anchor.events = click("C.AV");
        let mut cshape = obj("0/4", 11, 302.0, 102.0, 10.0, 10.0);
        cshape.links = link("C.AV");
        let objects = vec![
            root(),
            a,
            obj("0/1", 11, 125.0, 100.0, 10.0, 10.0),
            obj("0/2", 11, 140.0, 100.0, 10.0, 10.0),
            click_anchor,
            cshape,
            text("0/5", 300.0, 125.0, 30.0, 10.0),
        ];
        let out = clusters(&snap(objects), 15.0).unwrap();
        assert_eq!(members(&out, "0/0"), vec!["0/1"]);
        assert_eq!(members(&out, "0/3"), vec!["0/4", "0/5"]);
        assert_eq!(out["clusters"].as_array().unwrap().len(), 2);
        assert!(!out.to_string().contains("SECRET_SCRIPT_BODY"));
    }

    #[test]
    fn validates_radius_and_handles_dense_overlap_and_zero_radius() {
        let s = snap(vec![root()]);
        assert!(clusters(&s, f64::NAN).is_err());
        assert!(clusters(&s, f64::INFINITY).is_err());
        assert!(clusters(&s, -0.1).is_err());
        assert_eq!(clusters(&s, 0.0).unwrap()["clusters"], json!([]));
        let mut anchor = obj("0/0", 104, 100.0, 100.0, 20.0, 20.0);
        anchor.widget_tag = Some("X.AV".into());
        let mut objects = vec![root(), anchor, obj("0/2", 11, 105.0, 105.0, 10.0, 10.0)];
        for i in 0..300 {
            let d = (i as f64) * 0.05;
            objects.push(obj(
                &format!("0/{}", i + 3),
                11,
                100.0 + (i % 20) as f64 * 0.1,
                100.0 + d,
                5.0,
                5.0,
            ));
        }
        let out = clusters(&snap(objects), 0.0).unwrap();
        assert_eq!(members(&out, "0/0").len(), 301);
        assert!(out["ambiguous"].as_array().unwrap().is_empty());
        assert!(out["limitations"].as_array().unwrap().len() >= 4);
        assert!(out["warnings"].as_array().unwrap().is_empty());
    }
}
