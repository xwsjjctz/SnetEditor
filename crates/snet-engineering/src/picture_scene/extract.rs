//! Flatten one parsed picture into scene objects in draw order.
//!
//! Coordinates are absolute (omitted `x/y/w/h` inherit the parent box), vertices come from
//! the same geometry helpers as the SVG renderer, links and events are decoded for reading
//! only, and unexpected values stay in warnings instead of being hidden.

use std::collections::HashMap;

use serde_json::{json, Value};
use snet_protocol::{
    picture::{
        kind_name, line_ends, polygon_vertices, triangle_vertices, Geometry, Picture,
        PictureObject, PictureProp,
    },
    picture_runtime::{parse_events, Link},
};

use super::{
    json::{event_json, link_json},
    SceneObject,
};
use crate::picture_index::record_text;

fn link_summary(prop: &PictureProp, lines: &[String]) -> Value {
    let mut link = link_json(&Link::parse(lines));
    link["property"] = json!(format!("{}:{}", prop.class, prop.id));
    link
}

fn vertex_bounds(points: &[[f64; 2]]) -> Option<[f64; 4]> {
    let &[mut left, mut top] = points.first()?;
    let (mut right, mut bottom) = (left, top);
    for &[x, y] in points {
        left = left.min(x);
        top = top.min(y);
        right = right.max(x);
        bottom = bottom.max(y);
    }
    let result = [left, top, right - left, bottom - top];
    result.iter().all(|v| v.is_finite()).then_some(result)
}

fn visit(
    object: &PictureObject,
    path: String,
    parent: Geometry,
    dtx: &HashMap<u32, Vec<u8>>,
    out: &mut Vec<SceneObject>,
) {
    let g = Geometry::inherit(object, parent);
    let mut warnings = Vec::new();

    let mut vertices: Vec<[f64; 2]> = match object.kind {
        1 => {
            let ends = line_ends(object, g);
            vec![[ends[0], ends[1]], [ends[2], ends[3]]]
        }
        5 | 19 => {
            let count = object.number(1000);
            match count {
                Some(c) if c.fract() == 0.0 && (2.0..=255.0).contains(&c) => {
                    if (0..c as u32).all(|i| {
                        object.number(1001 + i).is_some() && object.number(1256 + i).is_some()
                    }) {
                        polygon_vertices(object)
                    } else {
                        Vec::new()
                    }
                }
                Some(c) => {
                    warnings.push(format!(
                        "invalid vertex count {c} for {}",
                        kind_name(object.kind)
                    ));
                    Vec::new()
                }
                None => {
                    warnings.push(format!(
                        "missing vertex count for {}",
                        kind_name(object.kind)
                    ));
                    Vec::new()
                }
            }
        }
        20 if (1000..=1005).all(|id| object.number(id).is_some()) => triangle_vertices(object),
        _ => Vec::new(),
    };
    if vertices
        .iter()
        .any(|point| !point[0].is_finite() || !point[1].is_finite())
    {
        warnings.push(format!(
            "non-finite vertices for {}",
            kind_name(object.kind)
        ));
        vertices.clear();
    }

    // The stored box can be inherited from the canvas; it is not authoritative
    // for lines or polygons. Invalid vertices must not select the entire screen.
    let bounds = match object.kind {
        1 | 5 | 19 | 20 => {
            let min = if matches!(object.kind, 19 | 20) { 3 } else { 2 };
            if vertices.len() < min {
                warnings.push("incomplete vertex geometry".into());
                None
            } else {
                vertex_bounds(&vertices)
            }
        }
        _ if matches!(object.kind, 3 | 4) || kind_name(object.kind) == "other" => {
            warnings.push(format!(
                "unsupported shape kind {} ({})",
                object.kind,
                kind_name(object.kind)
            ));
            None
        }
        _ if [g.x, g.y, g.w, g.h, g.x + g.w, g.y + g.h]
            .iter()
            .any(|v| !v.is_finite()) =>
        {
            warnings.push("non-finite bounds".into());
            None
        }
        _ => Some([g.x.min(g.x + g.w), g.y.min(g.y + g.h), g.w.abs(), g.h.abs()]),
    };

    let mut links = Vec::new();
    for prop in &object.props {
        for lines in &prop.links {
            links.push(link_summary(prop, lines));
        }
    }

    let events = parse_events(&object.events);
    if object.events.iter().any(|line| !line.trim().is_empty()) && events.is_empty() {
        warnings.push("events are present but none could be decoded".into());
    }
    let events: Vec<Value> = events.iter().map(event_json).collect();

    let id = object.instance_id();
    let name = object
        .value(191)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned);
    let mut text = (object.kind == 31)
        .then(|| object.value(100))
        .flatten()
        .filter(|value| !value.is_empty())
        .map(|value| value.replace("&&", "&"));
    let mut widget_tag = None;

    if object.kind == 104 {
        let widget_kind = object.value(310).unwrap_or("?");
        match id.and_then(|id| dtx.get(&id)) {
            Some(record) if record.len() == 132 => {
                if let Some(caption) = record_text(record, 36, 64) {
                    text = Some(caption);
                }
            }
            Some(record) if record.len() == 208 => {
                widget_tag = record_text(record, 112, 64).filter(|s| !s.is_empty());
            }
            Some(record) => warnings.push(format!(
                "unsupported DTX record length {} for widget kind {widget_kind} id {id:?}",
                record.len()
            )),
            None => warnings.push(format!(
                "missing DTX record for widget kind {widget_kind} id {id:?}"
            )),
        }
    }

    let line_style = match object.number(80) {
        Some(value) if value.is_finite() => Some(value as i64),
        Some(value) => {
            warnings.push(format!("non-finite line style {value}"));
            None
        }
        None => None,
    };

    out.push(SceneObject {
        path: path.clone(),
        id,
        kind: object.kind,
        name,
        text,
        bounds,
        vertices,
        links,
        events,
        widget_tag,
        line_style,
        warnings,
    });

    for (index, child) in object.children.iter().enumerate() {
        visit(child, format!("{path}/{index}"), g, dtx, out);
    }
}

/// Flatten a picture into scene objects, depth first in draw order.
pub fn extract(pic: &Picture, dtx: &HashMap<u32, Vec<u8>>) -> Vec<SceneObject> {
    let mut out = Vec::new();
    for (index, root) in pic.roots.iter().enumerate() {
        visit(root, index.to_string(), Geometry::default(), dtx, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::picture::parse_picture;

    fn prop(id: u32, value: &str) -> String {
        format!("<P>\n7\n{id}\n1\n0\n0\n30\n0\n{value}\n</P>\n")
    }

    fn object(kind: u32, props: &[(u32, &str)], children: &str, events: &str) -> String {
        let props: String = props.iter().map(|(id, value)| prop(*id, value)).collect();
        let events = if events.is_empty() {
            String::new()
        } else {
            format!("{events}\n")
        };
        format!("<O>\n{kind}\n<Ps>\n{props}</Ps>\n<Es>\n{events}</Es>\n{children}</O>\n")
    }

    #[test]
    fn walks_in_draw_order_with_inherited_bounds_and_decodes_links_and_text() {
        let item = object(
            11,
            &[
                (1, "10"),
                (2, "20"),
                (3, "30"),
                (4, "40"),
                (191, "\"Box\""),
                (80, "3"),
            ],
            &object(
                31,
                &[(100, "\"Liq.&&Sac.\""), (191, "\"Label\""), (192, "7")],
                "",
                "",
            ),
            "",
        );
        let canvas = object(101, &[(3, "800"), (4, "600")], &item, "");
        let root = object(1001, &[(3, "900"), (4, "700")], &canvas, "");
        let linked = format!(
            "<O>\n11\n<Ps>\n{}<P>\n7\n100\n6\n4\n13\n30\n0\n\"Level\"\n<L>\n5\n\"TAG.AV\"\n2\n0\n\"\"\n0\n<r_st>\n9\n1\n4\n2\n0\n10\n\"Off\"\n1\n20\n\"On\"\n</r_st>\n</L>\n</P>\n</Ps>\n<Es>\n</Es>\n</O>\n",
            prop(1, "1")
        );
        let picture_text = format!(
            "<sfz>\n0\n</sfz>\n{root}{}",
            object(1001, &[(3, "100"), (4, "100")], &linked, "")
        );
        let picture = parse_picture(&picture_text).unwrap();
        let scene = extract(&picture, &HashMap::new());

        assert_eq!(scene.len(), 6);
        assert_eq!(scene[0].path, "0");
        assert_eq!(scene[1].path, "0/0");
        assert_eq!(scene[2].path, "0/0/0");
        assert_eq!(scene[3].path, "0/0/0/0");
        assert_eq!(scene[4].path, "1");
        assert_eq!(scene[5].path, "1/0");

        let rect = &scene[2];
        assert_eq!(rect.kind, 11);
        assert_eq!(rect.name.as_deref(), Some("Box"));
        assert_eq!(rect.bounds, Some([10.0, 20.0, 30.0, 40.0]));
        assert_eq!(rect.line_style, Some(3));
        assert!(rect.warnings.is_empty(), "{:?}", rect.warnings);

        let label = &scene[3];
        assert_eq!(label.id, Some(7));
        assert_eq!(label.bounds, Some([10.0, 20.0, 30.0, 40.0]));
        assert_eq!(label.text.as_deref(), Some("Liq.&Sac."));
        assert!(label.warnings.is_empty(), "{:?}", label.warnings);

        let linked = &scene[5];
        assert_eq!(linked.links.len(), 1);
        assert_eq!(linked.links[0]["property"], "7:100");
        assert_eq!(linked.links[0]["expression"], "TAG.AV");
        assert_eq!(linked.links[0]["rule"]["kind"], "table");
        assert_eq!(linked.links[0]["rule"]["entries"][1]["value"], "On");
    }

    #[test]
    fn computes_line_polyline_polygon_and_triangle_vertices() {
        // Arrow stroke with y2 omitted; rebuilt from angle and box like the renderer.
        let line = object(
            1,
            &[
                (3, "4.83"),
                (4, "3.62"),
                (16, "141.34"),
                (1000, "1290.34"),
                (1001, "505.79"),
                (1002, "1285.5"),
            ],
            "",
            "",
        );
        let polyline = object(
            5,
            &[
                (1000, "3"),
                (1001, "0"),
                (1002, "10"),
                (1003, "20"),
                (1256, "1"),
                (1257, "2"),
                (1258, "3"),
            ],
            "",
            "",
        );
        let polygon = object(
            19,
            &[
                (1000, "3"),
                (1001, "0"),
                (1002, "5"),
                (1003, "0"),
                (1256, "0"),
                (1257, "5"),
                (1258, "0"),
            ],
            "",
            "",
        );
        let triangle = object(
            20,
            &[
                (1000, "1"),
                (1001, "2"),
                (1002, "3"),
                (1003, "4"),
                (1004, "5"),
                (1005, "6"),
            ],
            "",
            "",
        );
        let picture = parse_picture(&format!(
            "<O>\n1001\n<Ps>\n{}{}</Ps>\n<Es>\n</Es>\n{line}{polyline}{polygon}{triangle}</O>\n",
            prop(3, "800"),
            prop(4, "600")
        ))
        .unwrap();
        let scene = extract(&picture, &HashMap::new());

        assert_eq!(scene[2].bounds, Some([0.0, 1.0, 20.0, 2.0]));
        assert_eq!(scene[4].bounds, Some([1.0, 4.0, 2.0, 2.0]));
        let ends = &scene[1].vertices;
        assert_eq!(ends.len(), 2);
        assert!((ends[0][0] - 1290.34).abs() < 1e-6);
        assert!((ends[0][1] - 505.79).abs() < 1e-6);
        assert!((ends[1][0] - 1285.5).abs() < 1e-6);
        assert!((ends[1][1] - 502.17).abs() < 1e-2);

        assert_eq!(
            scene[2].vertices,
            vec![[0.0, 1.0], [10.0, 2.0], [20.0, 3.0]]
        );
        assert_eq!(scene[3].vertices, vec![[0.0, 0.0], [5.0, 5.0], [0.0, 0.0]]);
        assert_eq!(scene[4].vertices, vec![[1.0, 4.0], [2.0, 5.0], [3.0, 6.0]]);
        for item in &scene {
            assert!(item.warnings.is_empty(), "{:?}", item.warnings);
        }
    }

    #[test]
    fn warns_on_unsupported_shapes_and_non_finite_geometry() {
        let freeline = object(3, &[(1000, "NaN")], "", "");
        let bad_box = object(11, &[(1, "10"), (3, "Inf")], "", "");
        let bad_polygon = object(
            19,
            &[
                (1000, "3"),
                (1001, "0"),
                (1002, "1"),
                (1003, "2"),
                (1256, "NaN"),
                (1257, "0"),
                (1258, "0"),
            ],
            "",
            "",
        );
        let bad_count = object(5, &[(1000, "1e9")], "", "");
        let child = object(31, &[(100, "\"x\"")], "", "");
        let parent = object(11, &[(1, "NaN")], &child, "");
        let picture = parse_picture(&format!(
            "<O>\n1001\n<Ps>\n{}{}</Ps>\n<Es>\n</Es>\n{freeline}{bad_box}{bad_polygon}{bad_count}{parent}</O>\n",
            prop(3, "800"),
            prop(4, "600")
        ))
        .unwrap();
        let scene = extract(&picture, &HashMap::new());

        assert_eq!(scene[1].kind, 3);
        assert!(scene[1].warnings.iter().any(|w| w.contains("unsupported")));
        assert_eq!(scene[2].bounds, None);
        assert!(scene[2]
            .warnings
            .iter()
            .any(|w| w.contains("non-finite bounds")));
        assert!(scene[3].vertices.is_empty());
        assert!(scene[3]
            .warnings
            .iter()
            .any(|w| w.contains("non-finite vertices")));
        assert!(scene[4].vertices.is_empty());
        assert!(scene[4]
            .warnings
            .iter()
            .any(|w| w.contains("invalid vertex count")));
        // Children inherit the non-finite parent box and warn too.
        assert_eq!(scene[5].bounds, None);
        assert!(scene[6]
            .warnings
            .iter()
            .any(|w| w.contains("non-finite bounds")));
    }

    #[test]
    fn missing_vertices_do_not_create_a_spurious_line_to_the_origin() {
        let partial = object(5, &[(1000, "2"), (1001, "40"), (1256, "40")], "", "");
        let pic = parse_picture(&partial).unwrap();
        let scene = extract(&pic, &HashMap::new());
        assert!(scene[0].bounds.is_none());
        assert!(!scene[0].warnings.is_empty());
    }

    #[test]
    fn decodes_dtx_widgets_and_preserves_unknown_records() {
        let button = object(
            104,
            &[
                (1, "0"),
                (2, "0"),
                (3, "60"),
                (4, "24"),
                (192, "9"),
                (310, "11201"),
            ],
            "",
            "",
        );
        let value = object(
            104,
            &[
                (1, "0"),
                (2, "30"),
                (3, "80"),
                (4, "20"),
                (192, "10"),
                (310, "11202"),
            ],
            "",
            "",
        );
        let odd = object(
            104,
            &[
                (1, "0"),
                (2, "60"),
                (3, "80"),
                (4, "20"),
                (192, "11"),
                (310, "99999"),
            ],
            "",
            "",
        );
        let bare = object(
            104,
            &[
                (1, "0"),
                (2, "90"),
                (3, "80"),
                (4, "20"),
                (192, "12"),
                (310, "99998"),
            ],
            "",
            "",
        );
        let picture = parse_picture(&format!(
            "<O>\n1001\n<Ps>\n{}{}</Ps>\n<Es>\n</Es>\n{button}{value}{odd}{bare}</O>\n",
            prop(3, "800"),
            prop(4, "600")
        ))
        .unwrap();

        let mut button_record = vec![0u8; 132];
        button_record[36..41].copy_from_slice(b"START");
        let mut value_record = vec![0u8; 208];
        value_record[112..118].copy_from_slice(b"TAG.AV");
        let dtx = HashMap::from([
            (9u32, button_record),
            (10u32, value_record),
            (11u32, vec![0u8; 7]),
        ]);
        let scene = extract(&picture, &dtx);

        assert_eq!(scene[1].text.as_deref(), Some("START"));
        assert_eq!(scene[1].widget_tag, None);
        assert!(scene[1].warnings.is_empty(), "{:?}", scene[1].warnings);

        assert_eq!(scene[2].text, None);
        assert_eq!(scene[2].widget_tag.as_deref(), Some("TAG.AV"));
        assert!(scene[2].warnings.is_empty(), "{:?}", scene[2].warnings);

        assert!(scene[3]
            .warnings
            .iter()
            .any(|w| w.contains("unsupported DTX record length 7") && w.contains("99999")));
        assert!(scene[4]
            .warnings
            .iter()
            .any(|w| w.contains("missing DTX record") && w.contains("99998")));
    }

    #[test]
    fn decodes_events_without_executing_them() {
        let events = r#"<E>
3
1
0
0
<As>
<A>
14
1
18
"赋值"
""
""
""
"DEMO_TAG.AV"
2
3
0
0
1
0
2
</A>
</As>
</E>
<E>
3
99
0
0
<As>
<A>
14
1
77
"future"
""
""
""
"TAG.AV"
0
0
2
</A>
</As>
</E>"#;
        let button = object(
            104,
            &[
                (1, "0"),
                (2, "0"),
                (3, "60"),
                (4, "24"),
                (192, "9"),
                (310, "11201"),
            ],
            "",
            events,
        );
        let picture = parse_picture(&format!(
            "<O>\n1001\n<Ps>\n{}{}</Ps>\n<Es>\n</Es>\n{button}</O>\n",
            prop(3, "800"),
            prop(4, "600")
        ))
        .unwrap();
        let mut record = vec![0u8; 132];
        record[36..38].copy_from_slice(b"OK");
        let scene = extract(&picture, &HashMap::from([(9u32, record)]));

        assert_eq!(scene[1].events.len(), 2);
        let first = &scene[1].events[0];
        assert_eq!(first["kind"], "left_down");
        assert_eq!(first["id"], 1);
        assert_eq!(first["actions"][0]["target"], "DEMO_TAG.AV");
        let op = &first["actions"][0]["op"];
        assert_eq!(op["type"], "assign");
        assert_eq!(op["method"]["type"], "preset");
        assert_eq!(op["method"]["value"], 1);

        let unknown = &scene[1].events[1];
        assert_eq!(unknown["kind"], "unknown_99");
        assert_eq!(unknown["id"], 99);
        assert_eq!(unknown["actions"][0]["code"], 77);
        assert_eq!(unknown["actions"][0]["op"]["type"], "other");
        assert_eq!(unknown["actions"][0]["op"]["code"], 77);
    }
}
