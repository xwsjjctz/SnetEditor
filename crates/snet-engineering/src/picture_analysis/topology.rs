//! Geometric pipe topology candidates. Touching and near-boundary geometry is only a
//! candidate; crossings stay ambiguous and flow direction is never inferred from drawing order.
use super::Snapshot;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use snet_protocol::picture::kind_name;

const EPS: f64 = 1e-9;
const MAX_PIPES: usize = 1000;
const MAX_CONNECTIONS: usize = 2000;
const MAX_CROSSINGS: usize = 1000;

struct Pipe {
    path: String,
    kind: u32,
    line_style: Option<i64>,
    vertices: Vec<[f64; 2]>,
    rect: [f64; 4], // minx, miny, maxx, maxy
}
struct Candidate {
    path: String,
    kind: u32,
    class: &'static str,
    rect: [f64; 4],
}
struct Triangle {
    path: String,
    rect: [f64; 4],
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}
fn vertices_rect(v: &[[f64; 2]]) -> [f64; 4] {
    let mut r = [v[0][0], v[0][1], v[0][0], v[0][1]];
    for &[x, y] in v {
        r[0] = r[0].min(x);
        r[1] = r[1].min(y);
        r[2] = r[2].max(x);
        r[3] = r[3].max(y);
    }
    r
}
fn bounds_rect(b: [f64; 4]) -> Option<[f64; 4]> {
    if b.iter().any(|v| !v.is_finite()) {
        return None;
    }
    Some([
        b[0].min(b[0] + b[2]),
        b[1].min(b[1] + b[3]),
        b[0].max(b[0] + b[2]),
        b[1].max(b[1] + b[3]),
    ])
}
fn xywh([left, top, right, bottom]: [f64; 4]) -> [f64; 4] {
    [left, top, right - left, bottom - top]
}
fn rects_near(a: &[f64; 4], b: &[f64; 4], tol: f64) -> bool {
    a[0] <= b[2] + tol && b[0] <= a[2] + tol && a[1] <= b[3] + tol && b[1] <= a[3] + tol
}
fn point_near_rect(p: [f64; 2], r: &[f64; 4], tol: f64) -> bool {
    p[0] >= r[0] - tol && p[0] <= r[2] + tol && p[1] >= r[1] - tol && p[1] <= r[3] + tol
}
fn boundary_distance(p: [f64; 2], r: &[f64; 4]) -> f64 {
    let cx = p[0].clamp(r[0], r[2]);
    let cy = p[1].clamp(r[1], r[3]);
    let outside = ((p[0] - cx).powi(2) + (p[1] - cy).powi(2)).sqrt();
    if outside > 0.0 {
        outside
    } else {
        (p[0] - r[0])
            .min(r[2] - p[0])
            .min(p[1] - r[1])
            .min(r[3] - p[1])
            .max(0.0)
    }
}
/// Closest point on segment and its parameter.
fn project(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> (f64, [f64; 2], f64) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return (dist(p, a), a, 0.0);
    }
    let t = ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2;
    let tc = t.clamp(0.0, 1.0);
    let q = [a[0] + tc * dx, a[1] + tc * dy];
    (dist(p, q), q, t)
}
fn cross(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}
fn endpoints(v: &[[f64; 2]]) -> ([f64; 2], [f64; 2]) {
    (v[0], v[v.len() - 1])
}
/// Endpoint of one pipe on the interior of another pipe (not at its free ends).
fn t_hit(p: [f64; 2], target: &Pipe, tol: f64) -> Option<(usize, [f64; 2], f64)> {
    let (a, b) = endpoints(&target.vertices);
    if dist(p, a) <= tol + EPS || dist(p, b) <= tol + EPS {
        return None;
    }
    let mut best: Option<(usize, [f64; 2], f64)> = None;
    for s in 0..target.vertices.len() - 1 {
        let (d, q, _) = project(p, target.vertices[s], target.vertices[s + 1]);
        if d <= tol + EPS && best.as_ref().map_or(true, |b| d < b.2) {
            best = Some((s, q, d));
        }
    }
    best
}
fn push_limited(out: &mut Vec<Value>, omitted: &mut usize, limit: usize, value: Value) {
    if out.len() >= limit {
        *omitted += 1;
    } else {
        out.push(value);
    }
}
fn arrow_clue(p: [f64; 2], tol: f64, tris: &[Triangle]) -> Option<Value> {
    tris.iter()
        .find(|t| point_near_rect(p, &t.rect, tol))
        .map(|t| json!({"path": t.path, "reading": "unknown"}))
}
fn with_arrow(mut ev: Value, p: [f64; 2], tol: f64, tris: &[Triangle]) -> Value {
    if let Some(clue) = arrow_clue(p, tol, tris) {
        ev["arrow_clue"] = clue;
    }
    ev
}
fn connection(from: &str, to: &str, kind: &str, evidence: Value) -> Value {
    json!({"from_path": from, "to_path": to, "kind": kind,
        "status": "candidate", "direction": "unknown", "evidence": evidence})
}
fn crossings_for(a: &Pipe, b: &Pipe, tol: f64, out: &mut Vec<Value>, omitted: &mut usize) {
    let (a0, a1) = endpoints(&a.vertices);
    let (b0, b1) = endpoints(&b.vertices);
    for sa in 0..a.vertices.len() - 1 {
        let p1 = a.vertices[sa];
        let p2 = a.vertices[sa + 1];
        let r = [p2[0] - p1[0], p2[1] - p1[1]];
        let rlen = (r[0] * r[0] + r[1] * r[1]).sqrt();
        if rlen == 0.0 {
            continue;
        }
        for sb in 0..b.vertices.len() - 1 {
            let q1 = b.vertices[sb];
            let q2 = b.vertices[sb + 1];
            let s = [q2[0] - q1[0], q2[1] - q1[1]];
            let slen = (s[0] * s[0] + s[1] * s[1]).sqrt();
            if slen == 0.0 {
                continue;
            }
            let denom = cross(r, s);
            let qp = [q1[0] - p1[0], q1[1] - p1[1]];
            if denom.abs() > 1e-9 * rlen * slen {
                let t = cross(qp, s) / denom;
                let u = cross(qp, r) / denom;
                let (et, eu) = ((tol + EPS) / rlen, (tol + EPS) / slen);
                if t < -et || t > 1.0 + et || u < -eu || u > 1.0 + eu {
                    continue;
                }
                let at = [p1[0] + t * r[0], p1[1] + t * r[1]];
                if [a0, a1, b0, b1].iter().any(|&e| dist(at, e) <= tol + EPS) {
                    continue; // endpoint contact is handled as a connection, not a crossing
                }
                push_limited(
                    out,
                    omitted,
                    MAX_CROSSINGS,
                    json!({"from_path": a.path, "to_path": b.path, "kind": "crossing",
                        "status": "ambiguous", "direction": "unknown",
                        "evidence": {"at": at, "from_segment": sa, "to_segment": sb,
                            "reason": "interior crossing does not imply connection"}}),
                );
            } else if cross(qp, r).abs() / rlen <= tol + EPS {
                let len2 = rlen * rlen;
                let t0 = ((q1[0] - p1[0]) * r[0] + (q1[1] - p1[1]) * r[1]) / len2;
                let t1 = ((q2[0] - p1[0]) * r[0] + (q2[1] - p1[1]) * r[1]) / len2;
                let (lo, hi) = (t0.min(t1).max(0.0), t0.max(t1).min(1.0));
                let overlap = (hi - lo) * rlen;
                if hi > lo && overlap > tol + EPS {
                    let tm = (lo + hi) / 2.0;
                    let at = [p1[0] + tm * r[0], p1[1] + tm * r[1]];
                    push_limited(
                        out,
                        omitted,
                        MAX_CROSSINGS,
                        json!({"from_path": a.path, "to_path": b.path,
                            "kind": "collinear_overlap", "status": "ambiguous",
                            "direction": "unknown",
                            "evidence": {"at": at, "from_segment": sa, "to_segment": sb,
                                "overlap_length": overlap,
                                "reason": "collinear overlap does not imply connection"}}),
                    );
                }
            }
        }
    }
}

/// Build read-only candidate topology for one scene. Only kind-1 lines and kind-5
/// polylines with `line_style == Some(10)` are pipes unless `include_plain` is set.
pub fn topology(scene: &Snapshot, tolerance: f64, include_plain: bool) -> Result<Value> {
    ensure!(
        tolerance.is_finite() && tolerance >= 0.0,
        "tolerance must be finite and non-negative"
    );
    let mut pipes = Vec::new();
    let mut omitted_pipes = 0usize;
    let mut invalid = 0usize;
    for obj in &scene.objects {
        if !matches!(obj.kind, 1 | 5) {
            continue;
        }
        if !include_plain && obj.line_style != Some(10) {
            continue;
        }
        if obj.vertices.len() < 2
            || obj.vertices.windows(2).all(|s| s[0] == s[1])
            || obj
                .vertices
                .iter()
                .any(|p| !p[0].is_finite() || !p[1].is_finite())
        {
            invalid += 1;
            continue;
        }
        if pipes.len() >= MAX_PIPES {
            omitted_pipes += 1;
            continue;
        }
        let vertices = obj.vertices.clone();
        pipes.push(Pipe {
            path: obj.path.clone(),
            kind: obj.kind,
            line_style: obj.line_style,
            rect: vertices_rect(&vertices),
            vertices,
        });
    }
    let mut candidates = Vec::new();
    let mut triangles = Vec::new();
    for obj in &scene.objects {
        if matches!(obj.kind, 1 | 5 | 101 | 1001) {
            continue;
        }
        let rect = obj.bounds.and_then(bounds_rect).or_else(|| {
            (obj.kind == 20 && obj.vertices.len() >= 3).then(|| vertices_rect(&obj.vertices))
        });
        let Some(rect) = rect else { continue };
        let class = match obj.kind {
            100 => "group",
            103 => "gallery",
            _ => "symbol",
        };
        if obj.kind == 20 {
            triangles.push(Triangle {
                path: obj.path.clone(),
                rect,
            });
        }
        candidates.push(Candidate {
            path: obj.path.clone(),
            kind: obj.kind,
            class,
            rect,
        });
    }

    let mut connections = Vec::new();
    let mut omitted_connections = 0usize;
    let mut crossings = Vec::new();
    let mut omitted_crossings = 0usize;
    let tol = tolerance;
    // Bound work as well as JSON size when many long polylines overlap.
    let mut budget = 4_000_000usize;
    let mut exhausted = false;
    'pairs: for i in 0..pipes.len() {
        for j in i + 1..pipes.len() {
            let (a, b) = (&pipes[i], &pipes[j]);
            if !rects_near(&a.rect, &b.rect, tol) {
                continue;
            }
            let cost = (a.vertices.len() - 1).saturating_mul(b.vertices.len() - 1);
            if cost > budget {
                exhausted = true;
                break 'pairs;
            }
            budget -= cost;
            let (ae, be) = (endpoints(&a.vertices), endpoints(&b.vertices));
            for (ei, ep) in [(0usize, ae.0), (1, ae.1)] {
                for (ej, eq) in [(0usize, be.0), (1, be.1)] {
                    let d = dist(ep, eq);
                    if d <= tol + EPS {
                        let ev = with_arrow(
                            json!({"from": ep, "to": eq, "distance": d,
                                "from_end": ei, "to_end": ej}),
                            ep,
                            tol,
                            &triangles,
                        );
                        push_limited(
                            &mut connections,
                            &mut omitted_connections,
                            MAX_CONNECTIONS,
                            connection(&a.path, &b.path, "endpoint_to_endpoint", ev),
                        );
                    }
                }
            }
            for (ei, ep) in [(0usize, ae.0), (1, ae.1)] {
                if let Some((seg, q, d)) = t_hit(ep, b, tol) {
                    let ev = with_arrow(
                        json!({"from_end": ei, "at": ep, "projected": q,
                            "on_segment": seg, "distance": d}),
                        ep,
                        tol,
                        &triangles,
                    );
                    push_limited(
                        &mut connections,
                        &mut omitted_connections,
                        MAX_CONNECTIONS,
                        connection(&a.path, &b.path, "endpoint_on_segment", ev),
                    );
                }
            }
            for (ej, ep) in [(0usize, be.0), (1, be.1)] {
                if let Some((seg, q, d)) = t_hit(ep, a, tol) {
                    let ev = with_arrow(
                        json!({"from_end": ej, "at": ep, "projected": q,
                            "on_segment": seg, "distance": d}),
                        ep,
                        tol,
                        &triangles,
                    );
                    push_limited(
                        &mut connections,
                        &mut omitted_connections,
                        MAX_CONNECTIONS,
                        connection(&b.path, &a.path, "endpoint_on_segment", ev),
                    );
                }
            }
            crossings_for(a, b, tol, &mut crossings, &mut omitted_crossings);
        }
    }
    'devices: for pipe in &pipes {
        let (e0, e1) = endpoints(&pipe.vertices);
        for (ei, p) in [(0usize, e0), (1, e1)] {
            for cand in &candidates {
                if budget == 0 {
                    exhausted = true;
                    break 'devices;
                }
                budget -= 1;
                if !point_near_rect(p, &cand.rect, tol) {
                    continue;
                }
                let d = boundary_distance(p, &cand.rect);
                if d <= tol + EPS {
                    let ev = with_arrow(
                        json!({"from_end": ei, "at": p, "distance": d,
                            "target_kind": kind_name(cand.kind),
                            "target_class": cand.class, "target_bounds": xywh(cand.rect)}),
                        p,
                        tol,
                        &triangles,
                    );
                    push_limited(
                        &mut connections,
                        &mut omitted_connections,
                        MAX_CONNECTIONS,
                        connection(&pipe.path, &cand.path, "endpoint_to_boundary", ev),
                    );
                }
            }
        }
    }
    let pipe_json: Vec<Value> = pipes
        .iter()
        .map(|p| {
            json!({"path": p.path, "kind": kind_name(p.kind), "kind_id": p.kind,
                "line_style": p.line_style, "vertices": p.vertices, "bounds": xywh(p.rect)})
        })
        .collect();
    let mut warnings = Vec::new();
    if exhausted {
        warnings.push("geometry comparison budget exhausted; results are partial".to_owned());
    }
    if invalid > 0 {
        warnings.push(format!("{invalid} lines omitted: unusable vertices"));
    }
    Ok(json!({
        "picture": scene.key,"warnings":warnings,"tolerance":tolerance,"include_plain":include_plain,
        "pipes": pipe_json,
        "connections": connections,
        "crossings": crossings,
        "truncated": {"pipes": omitted_pipes, "connections": omitted_connections,
            "crossings": omitted_crossings},
        "notes": [
            "仅几何候选关系，status=candidate，不代表已确认工艺连接",
            "direction=unknown：未依绘制顺序或三角箭头推断流向",
            "交叉不等于连通，歧义见 crossings"
        ]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_scene::SceneObject;
    use snet_protocol::picture::Picture;
    use std::collections::HashMap;

    fn snap(key: &str, objects: Vec<SceneObject>) -> Snapshot {
        Snapshot {
            key: key.into(),
            picture: Picture::default(),
            objects,
            dtx: HashMap::new(),
        }
    }
    fn pipe(path: &str, kind: u32, style: Option<i64>, pts: &[[f64; 2]]) -> SceneObject {
        SceneObject {
            path: path.into(),
            kind,
            line_style: style,
            vertices: pts.to_vec(),
            ..Default::default()
        }
    }
    fn line(path: &str, a: [f64; 2], b: [f64; 2]) -> SceneObject {
        pipe(path, 1, Some(10), &[a, b])
    }
    fn shape(path: &str, kind: u32, bounds: [f64; 4]) -> SceneObject {
        SceneObject {
            path: path.into(),
            kind,
            bounds: Some(bounds),
            ..Default::default()
        }
    }
    fn edges(value: &Value) -> Vec<(String, String, String)> {
        value["connections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["from_path"].as_str().unwrap().into(),
                    c["to_path"].as_str().unwrap().into(),
                    c["kind"].as_str().unwrap().into(),
                )
            })
            .collect()
    }
    fn has_edge(value: &Value, from: &str, to: &str, kind: &str) -> bool {
        edges(value)
            .iter()
            .any(|(f, t, k)| f == from && t == to && k == kind)
    }

    #[test]
    fn style_filter_and_tolerance_validation() {
        let scene = snap(
            "S/Main",
            vec![
                line("0/0", [0.0, 0.0], [10.0, 0.0]),
                pipe("0/1", 1, None, &[[20.0, 0.0], [30.0, 0.0]]),
                pipe("0/2", 5, Some(3), &[[40.0, 0.0], [50.0, 0.0]]),
            ],
        );
        let strict = topology(&scene, 0.0, false).unwrap();
        assert_eq!(strict["picture"], "S/Main");
        assert_eq!(strict["pipes"].as_array().unwrap().len(), 1);
        assert!(strict["connections"].is_array() && strict["crossings"].is_array());
        let plain = topology(&scene, 0.0, true).unwrap();
        assert_eq!(plain["pipes"].as_array().unwrap().len(), 3);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1] {
            assert!(topology(&scene, bad, true).is_err());
        }
    }

    #[test]
    fn endpoint_t_junction_and_crossing_are_distinct() {
        let scene = snap(
            "S/T",
            vec![
                line("0/0", [0.0, 50.0], [100.0, 50.0]),
                line("0/1", [100.0, 50.0], [150.0, 50.0]),
                line("0/2", [50.0, 0.0], [50.0, 50.0]),
                line("0/3", [20.0, 70.0], [80.0, 70.0]),
                line("0/4", [40.0, 60.0], [40.0, 80.0]),
            ],
        );
        let out = topology(&scene, 0.0, false).unwrap();
        assert!(has_edge(&out, "0/0", "0/1", "endpoint_to_endpoint"));
        assert!(has_edge(&out, "0/2", "0/0", "endpoint_on_segment"));
        assert!(!has_edge(&out, "0/3", "0/4", "endpoint_to_endpoint"));
        assert!(!has_edge(&out, "0/3", "0/4", "endpoint_on_segment"));
        let crossings = out["crossings"].as_array().unwrap();
        assert_eq!(crossings.len(), 1);
        let x = &crossings[0];
        assert_eq!(x["kind"], "crossing");
        assert_eq!(x["status"], "ambiguous");
        assert_eq!(x["direction"], "unknown");
        for c in out["connections"].as_array().unwrap() {
            assert_eq!(c["status"], "candidate");
            assert_eq!(c["direction"], "unknown");
            assert!(c["evidence"].is_object());
        }
    }

    #[test]
    fn polyline_bends_and_tolerance() {
        let scene = snap(
            "S/Poly",
            vec![
                pipe("0/0", 5, Some(10), &[[0.0, 0.0], [50.0, 0.0], [50.0, 50.0]]),
                line("0/1", [25.0, 0.0], [25.0, -20.0]),
                line("0/2", [50.0, 25.0], [80.0, 25.0]),
                line("0/3", [80.0, 0.0], [50.0, 0.0]), // hits polyline bend, not an endpoint
                line("0/4", [0.0, 1.5], [0.0, -20.0]), // gap 1.5 from polyline end
            ],
        );
        let out = topology(&scene, 0.5, false).unwrap();
        assert!(has_edge(&out, "0/1", "0/0", "endpoint_on_segment"));
        assert!(has_edge(&out, "0/2", "0/0", "endpoint_on_segment"));
        assert!(has_edge(&out, "0/3", "0/0", "endpoint_on_segment"));
        assert!(!has_edge(&out, "0/0", "0/4", "endpoint_to_endpoint"));
        let loose = topology(&scene, 2.0, false).unwrap();
        assert!(has_edge(&loose, "0/0", "0/4", "endpoint_to_endpoint"));
    }

    #[test]
    fn boundary_candidates_and_arrow_clue_stay_candidates() {
        let scene = snap(
            "S/Boundary",
            vec![
                shape("0/0", 100, [100.0, 0.0, 40.0, 20.0]), // group
                shape("0/1", 103, [200.0, 0.0, 20.0, 20.0]), // gallery
                shape("0/2", 11, [300.0, 0.0, 20.0, 20.0]),  // symbol
                {
                    let mut tri = shape("0/3", 20, [396.0, 14.0, 8.0, 8.0]);
                    tri.vertices = vec![[396.0, 14.0], [404.0, 18.0], [396.0, 22.0]];
                    tri
                },
                line("0/4", [100.0, 10.0], [80.0, 10.0]),
                line("0/5", [199.5, 10.0], [180.0, 10.0]),
                line("0/6", [310.0, 10.0], [280.0, 10.0]), // inside symbol, far from edge
                line("0/7", [310.0, 20.0], [405.0, 20.0]),
            ],
        );
        let out = topology(&scene, 1.0, false).unwrap();
        assert!(has_edge(&out, "0/4", "0/0", "endpoint_to_boundary"));
        assert!(has_edge(&out, "0/5", "0/1", "endpoint_to_boundary"));
        assert!(!has_edge(&out, "0/6", "0/2", "endpoint_to_boundary"));
        assert!(has_edge(&out, "0/7", "0/2", "endpoint_to_boundary"));
        assert_eq!(out["pipes"][0]["bounds"], json!([80.0, 10.0, 20.0, 0.0]));
        let boundary = out["connections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["to_path"] == "0/0")
            .unwrap();
        assert_eq!(boundary["status"], "candidate");
        assert_eq!(boundary["direction"], "unknown");
        let arrow = out["connections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["from_path"] == "0/7" && c["to_path"] == "0/3")
            .expect("triangle boundary candidate");
        assert_eq!(arrow["direction"], "unknown");
        assert_eq!(arrow["evidence"]["arrow_clue"]["path"], "0/3");
        assert_eq!(arrow["evidence"]["arrow_clue"]["reading"], "unknown");
        for c in out["connections"].as_array().unwrap() {
            assert_eq!(c["direction"], "unknown");
        }
    }

    #[test]
    fn output_is_bounded_and_truncation_is_explicit() {
        let objects: Vec<_> = (0..MAX_PIPES + 5)
            .map(|i| {
                line(
                    &format!("0/{i}"),
                    [i as f64 * 10.0, 0.0],
                    [i as f64 * 10.0 + 1.0, 0.0],
                )
            })
            .collect();
        let scene = snap("S/Many", objects);
        let out = topology(&scene, 0.0, false).unwrap();
        assert_eq!(out["pipes"].as_array().unwrap().len(), MAX_PIPES);
        assert_eq!(out["truncated"]["pipes"], 5);
        assert_eq!(out["truncated"]["connections"], 0);
        assert_eq!(out["truncated"]["crossings"], 0);
    }
}
