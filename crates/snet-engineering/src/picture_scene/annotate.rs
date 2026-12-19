//! Overlay selected scene objects on an SVG rendered by `snet_protocol`.

use std::collections::HashSet;

use super::SceneObject;

const PRIMITIVE_STROKE: &str = "#00e5ff";
const GROUP_STROKE: &str = "#ffb000";
const LABEL_HEIGHT: f64 = 16.0;
const LABEL_PADDING: f64 = 10.0;
const LABEL_CHAR_WIDTH: f64 = 7.0;
const PLACEMENT_PADDING: f64 = 2.0;

/// Draw borders or lines for the selected objects and add a numbered label per object.
///
/// The label text is the instance id, or the object path when there is no id. Each overlay
/// group carries the object path in a `<title>`, so it can be matched with the CLI JSON.
/// Structural nodes (`1001` picture, `101` canvas), objects without finite bounds, and
/// out-of-range or duplicate indices are skipped.
pub fn annotate(svg: &str, objects: &[SceneObject], indices: &[usize]) -> anyhow::Result<String> {
    let close = svg
        .rfind("</svg>")
        .ok_or_else(|| anyhow::anyhow!("SVG is missing a closing </svg> tag"))?;

    let mut body = String::new();
    let mut placed: Vec<LabelBox> = Vec::new();
    let mut seen: HashSet<usize> = HashSet::new();

    for &index in indices {
        if !seen.insert(index) {
            continue;
        }
        let Some(object) = objects.get(index) else {
            continue;
        };
        if matches!(object.kind, 1001 | 101) {
            continue;
        }
        let Some(bounds) = valid_bounds(object.bounds) else {
            continue;
        };
        let group = is_group(object.kind);
        let stroke = if group {
            GROUP_STROKE
        } else {
            PRIMITIVE_STROKE
        };
        let label = label_text(object);
        let shape = render_shape(object, bounds, stroke, group);
        let position = place_label(&mut placed, bounds, &label);

        body.push_str(&format!(
            "<g data-kind=\"{}\"{}>\n<title>{}</title>\n{}\n{}\n</g>\n",
            object.kind,
            if group { " data-group=\"true\"" } else { "" },
            escape_xml(&object.path),
            shape,
            render_label(&label, position, stroke)
        ));
    }

    if body.is_empty() {
        return Ok(svg.to_owned());
    }

    let overlay = format!(
        "<g data-snet-annotations=\"true\" pointer-events=\"none\">\n{}</g>\n",
        body
    );
    let mut out = String::with_capacity(svg.len() + overlay.len());
    out.push_str(&svg[..close]);
    out.push_str(&overlay);
    out.push_str(&svg[close..]);
    Ok(out)
}

fn is_group(kind: u32) -> bool {
    matches!(kind, 100 | 103)
}

fn valid_bounds(bounds: Option<[f64; 4]>) -> Option<[f64; 4]> {
    let [mut x, mut y, mut w, mut h] = bounds?;
    if ![x, y, w, h].iter().all(|value| value.is_finite()) {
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
    if ![x, y, w, h].iter().all(|value| value.is_finite()) {
        return None;
    }
    Some([x, y, w, h])
}

fn label_text(object: &SceneObject) -> String {
    match object.id {
        Some(id) => id.to_string(),
        None if object.path.is_empty() => "?".to_owned(),
        None => object.path.clone(),
    }
}

fn render_shape(object: &SceneObject, [x, y, w, h]: [f64; 4], stroke: &str, group: bool) -> String {
    if !group {
        let vertices = valid_vertices(&object.vertices);
        match object.kind {
            1..=5 if vertices.len() >= 2 => {
                if vertices.len() == 2 {
                    return format!(
                        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"2\"/>",
                        num(vertices[0][0]),
                        num(vertices[0][1]),
                        num(vertices[1][0]),
                        num(vertices[1][1])
                    );
                }
                return format!(
                    "<polyline points=\"{}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"2\"/>",
                    points_attr(vertices)
                );
            }
            19 | 20 if vertices.len() >= 3 => {
                return format!(
                    "<polygon points=\"{}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"2\"/>",
                    points_attr(vertices)
                );
            }
            _ => {}
        }
    }
    let extra = if group {
        " stroke-dasharray=\"6 4\""
    } else {
        ""
    };
    format!(
        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"2\"{extra}/>",
        num(x),
        num(y),
        num(w),
        num(h)
    )
}

fn valid_vertices(vertices: &[[f64; 2]]) -> &[[f64; 2]] {
    if vertices
        .iter()
        .all(|point| point[0].is_finite() && point[1].is_finite())
    {
        vertices
    } else {
        &[]
    }
}

fn points_attr(vertices: &[[f64; 2]]) -> String {
    vertices
        .iter()
        .map(|point| format!("{},{}", num(point[0]), num(point[1])))
        .collect::<Vec<_>>()
        .join(" ")
}

fn render_label(text: &str, [x, y]: [f64; 2], stroke: &str) -> String {
    format!(
        "<g transform=\"translate({} {})\">\n<rect width=\"{}\" height=\"{}\" rx=\"3\" fill=\"#10141a\" fill-opacity=\"0.9\" stroke=\"{stroke}\" stroke-width=\"1\"/>\n<text x=\"5\" y=\"12\" font-family=\"monospace\" font-size=\"12\" font-weight=\"bold\" fill=\"#ffffff\">{}</text>\n</g>",
        num(x),
        num(y),
        num(label_width(text)),
        num(LABEL_HEIGHT),
        escape_xml(text)
    )
}

#[derive(Clone, Copy)]
struct LabelBox {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl LabelBox {
    fn overlaps(&self, other: &Self) -> bool {
        self.x < other.x + other.w + PLACEMENT_PADDING
            && other.x < self.x + self.w + PLACEMENT_PADDING
            && self.y < other.y + other.h + PLACEMENT_PADDING
            && other.y < self.y + self.h + PLACEMENT_PADDING
    }
}

fn label_width(text: &str) -> f64 {
    text.chars().count() as f64 * LABEL_CHAR_WIDTH + LABEL_PADDING
}

fn place_label(placed: &mut Vec<LabelBox>, [x, y, w, h]: [f64; 4], text: &str) -> [f64; 2] {
    let width = label_width(text);
    let candidates = [
        [x, y - LABEL_HEIGHT - PLACEMENT_PADDING],
        [x, y + h + PLACEMENT_PADDING],
        [x + w + PLACEMENT_PADDING * 2.0, y],
        [x + PLACEMENT_PADDING, y + PLACEMENT_PADDING],
    ];
    let clamp = |point: [f64; 2]| -> [f64; 2] {
        [
            if point[0] < PLACEMENT_PADDING {
                PLACEMENT_PADDING
            } else {
                point[0]
            },
            if point[1] < PLACEMENT_PADDING {
                PLACEMENT_PADDING
            } else {
                point[1]
            },
        ]
    };
    let free = |point: [f64; 2]| -> bool {
        let candidate = LabelBox {
            x: point[0],
            y: point[1],
            w: width,
            h: LABEL_HEIGHT,
        };
        point[0].is_finite()
            && point[1].is_finite()
            && !placed.iter().any(|box_| box_.overlaps(&candidate))
    };

    let mut chosen = [PLACEMENT_PADDING, PLACEMENT_PADDING];
    let mut found = false;
    for candidate in candidates {
        let point = clamp(candidate);
        if free(point) {
            chosen = point;
            found = true;
            break;
        }
    }
    if !found {
        chosen = clamp(candidates[0]);
        if !chosen[0].is_finite() || !chosen[1].is_finite() {
            chosen = [PLACEMENT_PADDING, PLACEMENT_PADDING];
        }
        for _ in 0..64 {
            let next = [chosen[0], chosen[1] + LABEL_HEIGHT + PLACEMENT_PADDING];
            if !next[1].is_finite() {
                break;
            }
            chosen = next;
            if free(chosen) {
                break;
            }
        }
    }

    placed.push(LabelBox {
        x: chosen[0],
        y: chosen[1],
        w: width,
        h: LABEL_HEIGHT,
    });
    chosen
}

fn num(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else {
        format!("{value}")
    }
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_svg() -> &'static str {
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"800\" height=\"600\" viewBox=\"0 0 800 600\"><rect width=\"800\" height=\"600\" fill=\"#000\"/></svg>\n"
    }

    fn object(path: &str, id: Option<u32>, kind: u32, bounds: Option<[f64; 4]>) -> SceneObject {
        let mut object = SceneObject::default();
        object.path = path.to_owned();
        object.id = id;
        object.kind = kind;
        object.bounds = bounds;
        object
    }

    #[test]
    fn annotates_selected_object_with_id_border_and_path_title() {
        let objects = vec![
            object("canvas/0/rect", Some(9), 11, Some([10.0, 20.0, 30.0, 40.0])),
            object(
                "canvas/1/rect",
                Some(12),
                11,
                Some([100.0, 100.0, 20.0, 20.0]),
            ),
        ];
        let out = annotate(base_svg(), &objects, &[0]).unwrap();

        assert!(out.contains("<g data-kind=\"11\">"));
        assert!(out.contains("<title>canvas/0/rect</title>"));
        assert!(out.contains(
            "<rect x=\"10\" y=\"20\" width=\"30\" height=\"40\" fill=\"none\" stroke=\"#00e5ff\" stroke-width=\"2\"/>"
        ));
        assert!(out.contains(">9</text>"));
        assert!(!out.contains(">12</text>"));
        assert!(!out.contains("canvas/1/rect"));
        let overlay = out.find("data-snet-annotations").unwrap();
        let close = out.rfind("</svg>").unwrap();
        assert!(overlay < close);
        assert!(out.ends_with("</svg>\n"));
    }

    #[test]
    fn falls_back_to_path_when_id_is_missing() {
        let objects = vec![object(
            "canvas/0/text",
            None,
            31,
            Some([5.0, 5.0, 80.0, 20.0]),
        )];
        let out = annotate(base_svg(), &objects, &[0]).unwrap();
        assert!(out.contains(">canvas/0/text</text>"));
        assert!(out.contains("<title>canvas/0/text</title>"));
    }

    #[test]
    fn skips_structural_objects_missing_bounds_and_non_finite_values() {
        let objects = vec![
            object("canvas", Some(1), 101, Some([0.0, 0.0, 800.0, 600.0])),
            object("picture", Some(2), 1001, Some([0.0, 0.0, 800.0, 600.0])),
            object("canvas/no-bounds", Some(3), 11, None),
            object("canvas/nan", Some(4), 11, Some([f64::NAN, 0.0, 10.0, 10.0])),
            object(
                "canvas/inf",
                Some(5),
                11,
                Some([0.0, f64::INFINITY, 10.0, 10.0]),
            ),
            object("canvas/ok", Some(6), 11, Some([10.0, 10.0, 10.0, 10.0])),
        ];
        let out = annotate(base_svg(), &objects, &[0, 1, 2, 3, 4, 5, 99, 5]).unwrap();
        assert!(out.contains(">6</text>"));
        assert!(!out.contains("canvas/nan"));
        assert!(!out.contains("canvas/inf"));
        assert!(!out.contains(">4</text>"));
        assert!(!out.contains(">5</text>"));
        assert!(!out.contains("NaN"));
        assert!(!out.contains("inf"));
    }

    #[test]
    fn escapes_xml_in_paths_and_label_text() {
        let path = "canvas/<script>&\"x\"'y";
        let mut object = object(path, None, 11, Some([10.0, 10.0, 50.0, 30.0]));
        object.name = Some("<b>name</b>".to_owned());
        object.text = Some("<img src=x onerror=1>".to_owned());
        let out = annotate(base_svg(), &[object], &[0]).unwrap();

        assert!(!out.contains("<script>"));
        assert!(!out.contains("<img"));
        assert!(out.contains("<title>canvas/&lt;script&gt;&amp;&quot;x&quot;&apos;y</title>"));
        assert!(out.contains(">canvas/&lt;script&gt;&amp;&quot;x&quot;&apos;y</text>"));
        assert!(out.contains("data-kind=\"11\""));
    }

    #[test]
    fn draws_group_outline_distinct_from_primitive() {
        let objects = vec![
            object(
                "canvas/group",
                Some(20),
                100,
                Some([0.0, 0.0, 200.0, 100.0]),
            ),
            object("canvas/rect", Some(21), 11, Some([0.0, 200.0, 50.0, 50.0])),
        ];
        let out = annotate(base_svg(), &objects, &[0, 1]).unwrap();

        assert!(out.contains("<g data-kind=\"100\" data-group=\"true\">"));
        assert!(out.contains("stroke=\"#ffb000\" stroke-width=\"2\" stroke-dasharray=\"6 4\""));
        assert!(out.contains("<g data-kind=\"11\">"));
        assert!(out.contains("stroke=\"#00e5ff\" stroke-width=\"2\"/>"));
    }

    #[test]
    fn traces_lines_and_polygons_from_vertices() {
        let mut line = object("canvas/line", Some(30), 1, Some([10.0, 10.0, 90.0, 40.0]));
        line.vertices = vec![[10.0, 20.0], [100.0, 50.0]];
        let mut polyline = object("canvas/poly", Some(31), 5, Some([0.0, 0.0, 20.0, 20.0]));
        polyline.vertices = vec![[0.0, 0.0], [10.0, 20.0], [20.0, 0.0]];
        let mut polygon = object("canvas/tri", Some(32), 19, Some([0.0, 0.0, 20.0, 20.0]));
        polygon.vertices = vec![[0.0, 0.0], [10.0, 20.0], [20.0, 0.0]];

        let out = annotate(base_svg(), &[line, polyline, polygon], &[0, 1, 2]).unwrap();
        assert!(out.contains(
            "<line x1=\"10\" y1=\"20\" x2=\"100\" y2=\"50\" fill=\"none\" stroke=\"#00e5ff\" stroke-width=\"2\"/>"
        ));
        assert!(out.contains(
            "<polyline points=\"0,0 10,20 20,0\" fill=\"none\" stroke=\"#00e5ff\" stroke-width=\"2\"/>"
        ));
        assert!(out.contains(
            "<polygon points=\"0,0 10,20 20,0\" fill=\"none\" stroke=\"#00e5ff\" stroke-width=\"2\"/>"
        ));
    }

    #[test]
    fn ignores_non_finite_vertices_and_falls_back_to_bounds() {
        let mut line = object("canvas/line", Some(33), 1, Some([10.0, 10.0, 90.0, 40.0]));
        line.vertices = vec![[10.0, 20.0], [f64::NAN, 50.0]];
        let out = annotate(base_svg(), &[line], &[0]).unwrap();
        assert!(out.contains(
            "<rect x=\"10\" y=\"10\" width=\"90\" height=\"40\" fill=\"none\" stroke=\"#00e5ff\" stroke-width=\"2\"/>"
        ));
        assert!(!out.contains("NaN"));
    }

    #[test]
    fn offsets_overlapping_labels_and_clamps_to_canvas_origin() {
        let objects = vec![
            object("canvas/a", Some(40), 11, Some([0.0, 0.0, 100.0, 100.0])),
            object("canvas/b", Some(41), 11, Some([0.0, 0.0, 100.0, 100.0])),
            object("canvas/c", Some(42), 11, Some([-50.0, -50.0, 20.0, 20.0])),
        ];
        let out = annotate(base_svg(), &objects, &[0, 1, 2]).unwrap();

        let transforms = out
            .lines()
            .filter_map(|line| line.trim().strip_prefix("<g transform=\"translate("))
            .map(|rest| rest.split(')').next().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(transforms.len(), 3);
        assert!(transforms
            .iter()
            .all(|t| !t.starts_with('-') && !t.contains('-')));
        let mut unique = transforms.clone();
        unique.dedup();
        assert_eq!(unique.len(), 3, "{transforms:?}");
    }

    #[test]
    fn empty_selection_returns_svg_unchanged() {
        let out = annotate(base_svg(), &[], &[]).unwrap();
        assert_eq!(out, base_svg());
    }

    #[test]
    fn rejects_svg_without_closing_tag() {
        assert!(annotate("<svg>", &[], &[]).is_err());
    }
}
