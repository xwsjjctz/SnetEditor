//! Self-contained SVG contact sheet of the first instance of each pattern.
//! Each sample renders only its real subtree in an isolated `Picture`, embedded as a
//! percent-encoded data URI so `render_svg` defs ids never collide and no external link escapes.

use std::{collections::HashMap, fmt::Write as _};

use anyhow::Result;
use snet_protocol::picture::{render_svg, Geometry, Picture, PictureObject, PictureProp};
use snet_protocol::picture_edit::object_at;

use super::{Pattern, Snapshot};

const CELL_W: f64 = 320.0;
const CELL_H: f64 = 248.0;
const GAP: f64 = 14.0;
const MARGIN: f64 = 16.0;
const HEADER: f64 = 68.0;

struct Cell {
    picture: String,
    instance: String,
    state: &'static str,
    svg: Option<String>,
}

/// Render one cell per pattern: template id, count, picture key, instance id/path and sample.
pub fn atlas(scenes: &[Snapshot], patterns: &[Pattern]) -> Result<String> {
    let cols = patterns.len().clamp(1, 3);
    let rows = patterns.len().div_ceil(cols).max(1);
    let width = MARGIN * 2.0 + cols as f64 * CELL_W + (cols - 1) as f64 * GAP;
    let height = MARGIN * 2.0 + rows as f64 * CELL_H + (rows - 1) as f64 * GAP;
    let mut out = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}"><title>Pattern atlas</title><rect width="{width}" height="{height}" fill="#0b1220"/>"##
    );
    for (i, pattern) in patterns.iter().enumerate() {
        let x = MARGIN + (i % cols) as f64 * (CELL_W + GAP);
        let y = MARGIN + (i / cols) as f64 * (CELL_H + GAP);
        let cell = sample_cell(scenes, pattern);
        let count = pattern.instances.len();
        let (px, py, pw, ph) = (x + 8.0, y + HEADER, CELL_W - 16.0, CELL_H - HEADER - 8.0);
        let _ = write!(
            &mut out,
            r##"<g data-template="{}" data-state="{}"><rect x="{x}" y="{y}" width="{CELL_W}" height="{CELL_H}" rx="6" fill="#111827" stroke="#374151"/><line x1="{x}" y1="{}" x2="{}" y2="{}" stroke="#374151"/><text x="{}" y="{}" font-family="sans-serif" font-size="13" font-weight="bold" fill="#f9fafb">模板 {} · {count} 次</text><text x="{}" y="{}" font-family="sans-serif" font-size="11" fill="#9ca3af">画面: {}</text><text x="{}" y="{}" font-family="sans-serif" font-size="10" fill="#9ca3af">实例: {}</text><rect x="{px}" y="{py}" width="{pw}" height="{ph}" fill="#000" stroke="#1f2937"/>"##,
            esc(&pattern.id),
            cell.state,
            y + HEADER - 4.0,
            x + CELL_W,
            y + HEADER - 4.0,
            x + 12.0,
            y + 20.0,
            esc(&pattern.id),
            x + 12.0,
            y + 38.0,
            esc(&cell.picture),
            x + 12.0,
            y + 54.0,
            esc(&cell.instance),
        );
        match cell.svg {
            Some(uri) => {
                let _ = write!(
                    &mut out,
                    r#"<image x="{px}" y="{py}" width="{pw}" height="{ph}" preserveAspectRatio="xMidYMid meet" href="{uri}"/>"#
                );
            }
            None => {
                let message = if cell.state == "missing" {
                    "缺失"
                } else {
                    "无可绘图元"
                };
                let _ = write!(
                    &mut out,
                    r##"<text x="{}" y="{}" font-family="sans-serif" font-size="13" fill="#6b7280" text-anchor="middle" dominant-baseline="central">{message}</text>"##,
                    px + pw / 2.0,
                    py + ph / 2.0
                );
            }
        }
        out.push_str("</g>\n");
    }
    out.push_str("</svg>\n");
    Ok(out)
}

fn sample_cell(scenes: &[Snapshot], pattern: &Pattern) -> Cell {
    let missing = |picture: &str, instance: String| Cell {
        picture: picture.into(),
        instance,
        state: "missing",
        svg: None,
    };
    let Some(instance) = pattern.instances.first().copied() else {
        return missing("-", "无实例".into());
    };
    let Some(snapshot) = scenes.get(instance.scene) else {
        return missing("-", format!("scene {} 缺失", instance.scene));
    };
    let key = snapshot.key.clone();
    let Some(root_ref) = snapshot.objects.get(instance.start) else {
        return missing(&key, format!("start {} 缺失", instance.start));
    };
    let label = root_ref
        .id
        .map_or_else(|| root_ref.path.clone(), |id| format!("#{id}"));
    if instance.end <= instance.start || instance.end > snapshot.objects.len() {
        return missing(&key, label);
    }
    let Some(path) = parse_path(&root_ref.path) else {
        return missing(&key, label);
    };
    let Some(subtree) = object_at(&snapshot.picture, &path) else {
        return missing(&key, label);
    };
    let Some(geom) = effective_geometry(&snapshot.picture, &path) else {
        return missing(&key, label);
    };
    // Groups may inherit the full canvas; lines may have zero height or width.
    // Frame the actual members, while keeping original coordinates for rendering.
    let mut extent: Option<[f64; 4]> = None;
    for node in &snapshot.objects[instance.start..instance.end] {
        if matches!(node.kind, 100 | 101 | 103 | 1001) {
            continue;
        }
        if let Some([x, y, w, h]) = node.bounds {
            let [left, top, right, bottom] = extent.unwrap_or([x, y, x + w, y + h]);
            extent = Some([left.min(x), top.min(y), right.max(x + w), bottom.max(y + h)]);
        }
    }
    let mut frame = geom;
    if let Some([left, top, right, bottom]) = extent {
        let pad = ((right - left).max(bottom - top) * 0.04).max(1.);
        frame = Geometry {
            x: left - pad,
            y: top - pad,
            w: right - left + 2. * pad,
            h: bottom - top + 2. * pad,
        };
    }
    if ![frame.x, frame.y, frame.w, frame.h]
        .iter()
        .all(|v| v.is_finite())
        || frame.w <= 0.
        || frame.h <= 0.
    {
        return missing(&key, label);
    }
    let mut isolated = Picture {
        roots: vec![subtree.clone()],
    };
    apply_geometry(&mut isolated.roots[0], geom);
    if !has_drawable(&isolated.roots[0]) {
        return Cell {
            picture: key,
            instance: label,
            state: "empty",
            svg: None,
        };
    }
    let raw = render_svg(&isolated, &snapshot.dtx, None, &HashMap::new());
    Cell {
        picture: key,
        instance: label,
        state: "ok",
        svg: Some(data_uri(&super::without_titles(&set_viewbox(raw, frame)))),
    }
}

fn parse_path(path: &str) -> Option<Vec<usize>> {
    if path.is_empty() {
        None
    } else {
        path.split('/').map(|p| p.parse().ok()).collect()
    }
}

fn effective_geometry(picture: &Picture, path: &[usize]) -> Option<Geometry> {
    let mut geometry = Geometry::default();
    for end in 1..=path.len() {
        geometry = Geometry::inherit(object_at(picture, &path[..end])?, geometry);
    }
    Some(geometry)
}

fn apply_geometry(object: &mut PictureObject, geometry: Geometry) {
    for (id, value) in [
        (1, geometry.x),
        (2, geometry.y),
        (3, geometry.w),
        (4, geometry.h),
    ] {
        let value = fmt_num(value);
        if let Some(prop) = object.props.iter_mut().find(|p| p.class == 7 && p.id == id) {
            if let Some(last) = prop.fields.last_mut() {
                *last = value;
            } else {
                prop.fields.push(value);
            }
        } else {
            object.props.push(PictureProp {
                class: 7,
                id,
                fields: vec![value],
                links: Vec::new(),
            });
        }
    }
}

fn has_drawable(object: &PictureObject) -> bool {
    if object.number(120) == Some(0.0) && object.link_target(120).is_some() {
        return false;
    }
    match object.kind {
        1001 | 100 | 103 => object.children.iter().any(has_drawable),
        101 | 11 | 12 | 13 | 14 | 15 | 18 | 19 | 20 | 21 | 1 | 5 | 2 | 31 | 41 | 104 | 201 => true,
        _ => false,
    }
}

fn set_viewbox(svg: String, geometry: Geometry) -> String {
    let viewbox = format!(
        "{} {} {} {}",
        fmt_num(geometry.x),
        fmt_num(geometry.y),
        fmt_num(geometry.w),
        fmt_num(geometry.h)
    );
    if let Some(start) = svg.find("viewBox=\"") {
        let value_start = start + 9;
        if let Some(rel) = svg[value_start..].find('"') {
            let mut out = String::with_capacity(svg.len() + viewbox.len());
            out.push_str(&svg[..value_start]);
            out.push_str(&viewbox);
            out.push_str(&svg[value_start + rel..]);
            return out;
        }
    }
    svg
}

fn data_uri(svg: &str) -> String {
    const PREFIX: &str = "data:image/svg+xml;charset=utf-8,";
    let mut out = String::with_capacity(PREFIX.len() + svg.len() * 2);
    out.push_str(PREFIX);
    for byte in svg.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

fn fmt_num(value: f64) -> String {
    if value == 0.0 || !value.is_finite() {
        "0".into()
    } else {
        format!("{value}")
    }
}

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            ch if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') => {}
            ch => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_analysis::Instance;
    use crate::picture_scene::SceneObject;

    fn prop(id: u32, value: &str) -> PictureProp {
        PictureProp {
            class: 7,
            id,
            fields: vec![value.into()],
            links: Vec::new(),
        }
    }

    fn object(
        kind: u32,
        id: Option<u32>,
        mut props: Vec<PictureProp>,
        children: Vec<PictureObject>,
    ) -> PictureObject {
        if let Some(id) = id {
            props.push(prop(192, &id.to_string()));
        }
        PictureObject {
            kind,
            props,
            events: Vec::new(),
            children,
        }
    }

    fn snapshot(key: &str, picture: Picture, objects: Vec<SceneObject>) -> Snapshot {
        let mut s = Snapshot::default();
        s.key = key.into();
        s.picture = picture;
        s.objects = objects;
        s.dtx = HashMap::new();
        s
    }

    fn ref_at(path: &str, id: Option<u32>) -> SceneObject {
        SceneObject {
            path: path.into(),
            id,
            kind: 11,
            ..SceneObject::default()
        }
    }

    fn decoded_uris(out: &str) -> Vec<String> {
        out.split("href=\"data:image/svg+xml;charset=utf-8,")
            .skip(1)
            .map(|rest| {
                let encoded = rest.split('"').next().unwrap();
                let bytes = encoded.as_bytes();
                let (mut index, mut decoded) = (0, Vec::new());
                while index < bytes.len() {
                    let step = if bytes[index] == b'%' {
                        decoded
                            .push(u8::from_str_radix(&encoded[index + 1..index + 3], 16).unwrap());
                        3
                    } else {
                        decoded.push(bytes[index]);
                        1
                    };
                    index += step;
                }
                String::from_utf8(decoded).unwrap()
            })
            .collect()
    }

    fn branch_picture() -> Picture {
        let branch = |x: &str, id: u32, text: &str| {
            object(
                100,
                None,
                vec![prop(1, x), prop(2, "50"), prop(3, "200"), prop(4, "120")],
                vec![object(
                    100,
                    None,
                    vec![],
                    vec![
                        object(11, Some(id), vec![], vec![]),
                        object(31, None, vec![prop(100, text)], vec![]),
                    ],
                )],
            )
        };
        let root = object(
            1001,
            None,
            vec![prop(3, "800"), prop(4, "600")],
            vec![branch("100", 7, "ONLY_A"), branch("400", 8, "ONLY_B")],
        );
        Picture { roots: vec![root] }
    }

    #[test]
    fn renders_isolated_subtrees_with_inherited_geometry_and_scaling() {
        let snap = snapshot(
            "CS01",
            branch_picture(),
            vec![ref_at("0/0/0", Some(7)), ref_at("0/1/0", Some(8))],
        );
        let patterns = [
            Pattern {
                id: "P-A".into(),
                instances: vec![Instance {
                    scene: 0,
                    start: 0,
                    end: 1,
                }],
            },
            Pattern {
                id: "P-B".into(),
                instances: vec![Instance {
                    scene: 0,
                    start: 1,
                    end: 2,
                }],
            },
        ];
        let out = atlas(&[snap], &patterns).unwrap();
        assert_eq!(out.matches("data:image/svg+xml").count(), 2);
        assert!(out.contains("preserveAspectRatio=\"xMidYMid meet\"") && out.contains("<line "));
        let svgs = decoded_uris(&out);
        assert!(
            svgs[0].contains("viewBox=\"100 50 200 120\""),
            "{}",
            svgs[0]
        );
        assert!(svgs[0].contains("ONLY_A") && !svgs[0].contains("ONLY_B"));
        assert!(svgs[1].contains("ONLY_B") && !svgs[1].contains("ONLY_A"));
        assert!(out.contains(r#"x="350""#), "second cell separated by gap");
    }

    #[test]
    fn escapes_labels_and_inner_text_and_stays_self_contained() {
        let text = object(
            31,
            None,
            vec![prop(100, "</text><script>alert(1)</script>&")],
            vec![],
        );
        let rect = object(
            11,
            Some(3),
            vec![prop(1, "10"), prop(2, "10"), prop(3, "50"), prop(4, "20")],
            vec![],
        );
        let snap = snapshot(
            "画<&\"'",
            Picture {
                roots: vec![object(
                    1001,
                    None,
                    vec![prop(3, "100"), prop(4, "100")],
                    vec![text, rect],
                )],
            },
            vec![ref_at("0", None)],
        );
        let patterns = [Pattern {
            id: "T<&\"'>".into(),
            instances: vec![Instance {
                scene: 0,
                start: 0,
                end: 1,
            }],
        }];
        let out = atlas(&[snap], &patterns).unwrap();
        assert!(
            out.contains("模板 T&lt;&amp;&quot;&apos;&gt;")
                && out.contains("画面: 画&lt;&amp;&quot;&apos;")
        );
        assert!(!out.contains("<script") && !out.contains("file:") && !out.contains("href=\"http"));
        assert!(decoded_uris(&out)[0].contains("&lt;/text&gt;&lt;script&gt;"));
    }

    #[test]
    fn labels_missing_empty_and_counts_duplicate_instances() {
        let empty = object(
            1001,
            None,
            vec![prop(3, "100"), prop(4, "100")],
            vec![object(999, None, vec![], vec![])],
        );
        let snap = snapshot(
            "CS02",
            Picture { roots: vec![empty] },
            vec![ref_at("0", None)],
        );
        let patterns = [
            Pattern {
                id: "DUP".into(),
                instances: vec![
                    Instance {
                        scene: 0,
                        start: 0,
                        end: 1,
                    },
                    Instance {
                        scene: 0,
                        start: 0,
                        end: 1,
                    },
                ],
            },
            Pattern {
                id: "NONE".into(),
                instances: vec![],
            },
            Pattern {
                id: "BAD".into(),
                instances: vec![Instance {
                    scene: 9,
                    start: 0,
                    end: 1,
                }],
            },
        ];
        let out = atlas(&[snap], &patterns).unwrap();
        assert!(
            out.contains("模板 DUP · 2 次") && out.contains("无可绘图元") && out.contains("缺失")
        );
        assert_eq!(out.matches("<g data-template=").count(), 3);
        assert_eq!(out.matches("data:image/svg+xml").count(), 0);
    }
}
