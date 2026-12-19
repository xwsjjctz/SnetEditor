//! Deterministic structural geometry signature for a primitive or contiguous group/gallery subtree.
//! Geometric only: names, text/text direction, colours, styles, instance ids and links are ignored.
//! Invariant under translation, uniform scaling (quantized) and D4 mirror/90-degree symmetries,
//! never non-uniform stretching. Structural nodes contribute kind/depth, not inherited canvas boxes.

use crate::picture_scene::SceneObject;
use std::fmt::Write as _;

const MAX_OBJECTS: usize = 2048;
const MAX_VERTICES: usize = 8192;
const SCALE: f64 = 1000.0;

struct Node<'a> {
    depth: usize,
    kind: u32,
    bbox: Option<[f64; 4]>,
    vertices: &'a [[f64; 2]],
}

fn parse_path(path: &str) -> Option<Vec<u32>> {
    path.split('/').map(|part| part.parse().ok()).collect()
}

fn geometry<'a>(
    object: &'a SceneObject,
    count: &mut usize,
) -> Option<(Option<[f64; 4]>, &'a [[f64; 2]])> {
    match object.kind {
        100 | 101 | 103 | 1001 => Some((None, &[])),
        1 | 5 | 19 | 20 => {
            let min_points = if matches!(object.kind, 19 | 20) { 3 } else { 2 };
            if object.vertices.len() < min_points {
                return None;
            }
            *count = count.checked_add(object.vertices.len())?;
            if *count > MAX_VERTICES {
                return None;
            }
            let (mut l, mut t, mut r, mut b) = (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            );
            for &[x, y] in &object.vertices {
                if !x.is_finite() || !y.is_finite() {
                    return None;
                }
                l = l.min(x);
                t = t.min(y);
                r = r.max(x);
                b = b.max(y);
            }
            let (w, h) = (r - l, b - t);
            let degenerate = if matches!(object.kind, 1 | 5) {
                !(w > 0.0 || h > 0.0)
            } else {
                !(w > 0.0 && h > 0.0)
            };
            if !w.is_finite() || !h.is_finite() || degenerate {
                return None;
            }
            Some((Some([l, t, w, h]), &object.vertices))
        }
        2 | 11 | 12 | 13 | 14 | 15 | 18 | 21 | 31 | 41 | 104 | 201 => {
            let [mut x, mut y, mut w, mut h] = object.bounds?;
            if ![x, y, w, h].iter().all(|v| v.is_finite()) {
                return None;
            }
            if w < 0.0 {
                x += w;
                w = -w;
            }
            if h < 0.0 {
                y += h;
                h = -h;
            }
            if !(w > 0.0 && h > 0.0) || ![x, y, x + w, y + h].iter().all(|v| v.is_finite()) {
                return None;
            }
            Some((Some([x, y, w, h]), &[]))
        }
        _ => None,
    }
}

fn transform(x: f64, y: f64, s: u8) -> (f64, f64) {
    match s {
        0 => (x, y),
        1 => (-x, y),
        2 => (x, -y),
        3 => (-x, -y),
        4 => (y, x),
        5 => (-y, x),
        6 => (y, -x),
        _ => (-y, -x),
    }
}

fn q(value: f64) -> i64 {
    let rounded = (value * SCALE).round();
    if rounded == 0.0 {
        0
    } else {
        rounded as i64
    }
}

fn render(nodes: &[Node<'_>], cx: f64, cy: f64, span: f64, s: u8) -> String {
    let mut out = String::new();
    for node in nodes {
        if !out.is_empty() {
            out.push('|');
        }
        let _ = write!(&mut out, "d{}:k{}", node.depth, node.kind);
        let Some([x, y, w, h]) = node.bbox else {
            continue;
        };
        let (x0, y0) = ((x - cx) / span, (y - cy) / span);
        let (x1, y1) = ((x + w - cx) / span, (y + h - cy) / span);
        let (mut ax, mut ay, mut bx, mut by) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
        for (px, py) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            let (tx, ty) = transform(px, py, s);
            let (qx, qy) = (q(tx), q(ty));
            ax = ax.min(qx);
            ay = ay.min(qy);
            bx = bx.max(qx);
            by = by.max(qy);
        }
        let _ = write!(&mut out, ":b{ax},{ay},{bx},{by}");
        if !node.vertices.is_empty() {
            out.push_str(":p");
            for &[vx, vy] in node.vertices {
                let (tx, ty) = transform((vx - cx) / span, (vy - cy) / span, s);
                let _ = write!(&mut out, "{},{};", q(tx), q(ty));
            }
        }
    }
    out
}

/// Return a deterministic sortable signature, or `None` for missing/unknown/malformed geometry.
pub fn signature(objects: &[SceneObject]) -> Option<String> {
    if objects.is_empty() || objects.len() > MAX_OBJECTS {
        return None;
    }
    let root = parse_path(&objects[0].path)?;
    let mut stack: Vec<Vec<u32>> = vec![Vec::new()];
    let mut nodes = Vec::with_capacity(objects.len());
    let mut global = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let mut count = 0usize;
    for (index, object) in objects.iter().enumerate() {
        let path = parse_path(&object.path)?;
        let depth = if index == 0 {
            0
        } else {
            if !path.starts_with(&root) || path.len() <= root.len() {
                return None;
            }
            let relative = &path[root.len()..];
            while !stack.last().is_some_and(|p| relative.starts_with(p)) {
                stack.pop();
            }
            let parent = stack.last()?;
            if relative.len() != parent.len() + 1 {
                return None;
            }
            stack.push(relative.to_vec());
            relative.len()
        };
        let (bbox, vertices) = geometry(object, &mut count)?;
        if let Some([x, y, w, h]) = bbox {
            let (x1, y1) = (x + w, y + h);
            if ![x, y, x1, y1].iter().all(|v| v.is_finite()) {
                return None;
            }
            global = [
                global[0].min(x),
                global[1].min(y),
                global[2].max(x1),
                global[3].max(y1),
            ];
        }
        nodes.push(Node {
            depth,
            kind: object.kind,
            bbox,
            vertices,
        });
    }
    let span = (global[2] - global[0]).max(global[3] - global[1]);
    if !span.is_finite() || !(span > 0.0) {
        return None;
    }
    let (cx, cy) = (
        global[0] + (global[2] - global[0]) / 2.0,
        global[1] + (global[3] - global[1]) / 2.0,
    );
    (0..8).map(|s| render(&nodes, cx, cy, span, s)).min()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(path: &str, kind: u32, bounds: [f64; 4]) -> SceneObject {
        SceneObject {
            path: path.into(),
            kind,
            bounds: Some(bounds),
            ..Default::default()
        }
    }
    fn rect(path: &str, x: f64, y: f64, w: f64, h: f64) -> SceneObject {
        shape(path, 11, [x, y, w, h])
    }
    fn polyline(path: &str, points: &[[f64; 2]]) -> SceneObject {
        SceneObject {
            path: path.into(),
            kind: 5,
            vertices: points.to_vec(),
            ..Default::default()
        }
    }
    fn mapped(points: &[[f64; 2]], f: impl Fn(f64, f64) -> (f64, f64)) -> Vec<SceneObject> {
        let points: Vec<_> = points
            .iter()
            .map(|&[x, y]| {
                let (x, y) = f(x, y);
                [x, y]
            })
            .collect();
        vec![polyline("4", &points)]
    }

    #[test]
    fn ignores_style_identity_translation_and_uniform_scale() {
        let mut styled = rect("0/0/3", 10.0, 20.0, 100.0, 50.0);
        styled.id = Some(7);
        styled.name = Some("TAG.1".into());
        styled.text = Some("hello".into());
        styled.widget_tag = Some("x".into());
        styled.line_style = Some(3);
        styled.links = vec![serde_json::json!({"tag": "A"})];
        styled.events = vec![serde_json::json!({"open": 1})];
        styled.warnings = vec!["style only".into()];
        let moved = rect("9/1/4", 510.0, 420.0, 200.0, 100.0);
        assert_eq!(signature(&[styled]), signature(&[moved]));
        assert!(signature(&[rect("0", 0.0, 0.0, 100.0, 50.0)]).is_some());
    }

    #[test]
    fn normalizes_d4_symmetries_but_not_stretching() {
        let points = [[10.0, 20.0], [70.0, 30.0], [40.0, 90.0]];
        let base = signature(&mapped(&points, |x, y| (x, y))).unwrap();
        for variant in [
            mapped(&points, |x, y| (-x + 300.0, y - 40.0)),
            mapped(&points, |x, y| (x + 5.0, -y + 80.0)),
            mapped(&points, |x, y| (-y, x)),
            mapped(&points, |x, y| (y, -x)),
            mapped(&points, |x, y| (x * 2.5 - 10.0, y * 2.5 + 20.0)),
        ] {
            assert_eq!(signature(&variant), Some(base.clone()));
        }
        assert_ne!(signature(&mapped(&points, |x, y| (x * 1.4, y))), Some(base));
        let r = |w, h| signature(&[rect("0", 0.0, 0.0, w, h)]);
        assert_eq!(r(100.0, 50.0), r(50.0, 100.0));
        assert_eq!(r(100.0, 50.0), r(20.0, 10.0));
        assert_ne!(r(100.0, 50.0), r(200.0, 50.0));
    }

    #[test]
    fn preserves_relative_hierarchy_and_kind() {
        let flat = vec![
            shape("0/0/3", 100, [0.0, 0.0, 200.0, 100.0]),
            rect("0/0/3/0", 0.0, 0.0, 50.0, 50.0),
            rect("0/0/3/1", 100.0, 0.0, 50.0, 50.0),
        ];
        let nested = vec![
            shape("1", 100, [0.0, 0.0, 999.0, 999.0]),
            shape("1/0", 100, [0.0, 0.0, 1.0, 1.0]),
            rect("1/0/0", 10.0, 10.0, 50.0, 50.0),
            rect("1/1", 110.0, 10.0, 50.0, 50.0),
        ];
        assert!(signature(&flat).is_some());
        assert_ne!(signature(&flat), signature(&nested));
        assert_ne!(
            signature(&[rect("0", 0.0, 0.0, 50.0, 50.0)]),
            signature(&[
                shape("0", 100, [0.0, 0.0, 50.0, 50.0]),
                rect("0/0", 0.0, 0.0, 50.0, 50.0)
            ])
        );
        assert_ne!(
            signature(&[rect("0", 0.0, 0.0, 50.0, 50.0)]),
            signature(&[shape("0", 13, [0.0, 0.0, 50.0, 50.0])])
        );
    }

    #[test]
    fn rejects_empty_unknown_missing_and_malformed_geometry() {
        assert_eq!(signature(&[]), None);
        assert_eq!(signature(&[shape("0", 999, [0.0, 0.0, 10.0, 10.0])]), None);
        assert_eq!(
            signature(&[SceneObject {
                path: "0".into(),
                kind: 11,
                ..Default::default()
            }]),
            None
        );
        assert_eq!(signature(&[rect("0", 0.0, 0.0, 0.0, 10.0)]), None);
        assert_eq!(signature(&[rect("0", 0.0, 0.0, f64::NAN, 10.0)]), None);
        assert_eq!(signature(&[shape("0", 5, [0.0, 0.0, 10.0, 10.0])]), None);
        assert_eq!(signature(&[polyline("0", &[[0.0, 0.0]])]), None);
        assert_eq!(
            signature(&[polyline("0", &[[0.0, 0.0], [f64::INFINITY, 1.0]])]),
            None
        );
        assert_eq!(
            signature(&[SceneObject {
                path: "0".into(),
                kind: 20,
                vertices: vec![[0.0, 0.0], [1.0, 0.0]],
                ..Default::default()
            }]),
            None
        );
        assert_eq!(signature(&[rect("bad/x", 0.0, 0.0, 10.0, 10.0)]), None);
        assert_eq!(
            signature(&[shape("0/0", 100, [0.0, 0.0, 10.0, 10.0])]),
            None
        );
        assert_eq!(
            signature(&[
                shape("0", 100, [0.0, 0.0, 1.0, 1.0]),
                rect("0/0/0", 0.0, 0.0, 10.0, 10.0),
            ]),
            None
        );
        assert_eq!(
            signature(&[
                shape("0/0", 100, [0.0, 0.0, 100.0, 100.0]),
                rect("0/0/0", 0.0, 0.0, 10.0, 10.0),
                shape("0/0/0/0", 999, [0.0, 0.0, 1.0, 1.0]),
            ]),
            None
        );
    }
}
