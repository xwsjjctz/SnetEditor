//! The render model of one picture (`GET /pictures/{name}`), read into plain Rust types.
//!
//! The server owns the shape (`snet_hmi::pictures::model`). This reader keeps what the renderer
//! draws and skips what it does not know, so a picture that is only partly understood still shows.
//! Nothing here touches the network or the UI.

use serde_json::Value;
use std::collections::BTreeMap;

/// The only model schema this reader understands.
pub const SCHEMA: i64 = 1;

/// Axis-aligned box in picture coordinates (pixels of the picture, origin top-left).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// A static property value of an object (class 7). Quoted text is text, numbers are numbers.
#[derive(Debug, Clone, PartialEq)]
pub enum PropVal {
    Num(f64),
    Text(String),
}

/// One dynamic link of a property (`<object id>/<class>:<prop>`).
#[derive(Debug, Clone, PartialEq)]
pub struct LinkInfo {
    /// The key the picture state uses for this link.
    pub key: String,
    pub class: u32,
    pub prop: u32,
    /// The link's expression as the picture stores it (shown in hover text).
    pub expression: String,
    pub compile_error: Option<String>,
}

impl LinkInfo {
    /// A gallery instance binding (`9:9999`) is not a visual property.
    pub fn is_binding(&self) -> bool {
        self.class == 9 && self.prop == 9999
    }
}

/// An event the object reacts to (`left_click`, `left_down`, …).
#[derive(Debug, Clone, PartialEq)]
pub struct EventInfo {
    pub kind: String,
    pub actions: usize,
}

/// A special widget (`.dtx` content of a kind-104 object).
#[derive(Debug, Clone, PartialEq)]
pub enum Widget {
    /// A push button: caption, colours (COLORREF), font size in points and face name.
    Button {
        caption: String,
        text_color: u32,
        face_color: u32,
        font_pt: f64,
        font: String,
    },
    /// A value box: decimals, unit, font size in the record's raw unit, colours and the bound tag.
    ValueBox {
        decimals: usize,
        unit: String,
        font_size: f64,
        value_color: u32,
        background: Option<u32>,
        tag: String,
    },
    /// A bar graph with its full scale.
    Bar { full_scale: f64 },
    /// No `.dtx` record, or a kind this reader does not know.
    Unknown,
}

/// One object of the picture tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: String,
    pub kind: u32,
    /// Geometry with the inherited values already filled in (absolute picture coordinates).
    pub geom: Rect,
    /// Class-7 properties, first occurrence of each id.
    pub props: BTreeMap<u32, PropVal>,
    pub links: Vec<LinkInfo>,
    pub events: Vec<EventInfo>,
    /// End points of a line (kind 1): `x1, y1, x2, y2`.
    pub line: Option<[f64; 4]>,
    /// Vertices of a polyline or polygon (kinds 5 and 19).
    pub points: Vec<(f64, f64)>,
    pub widget: Option<Widget>,
    pub children: Vec<Node>,
}

impl Node {
    /// Static numeric value of a class-7 property.
    pub fn num(&self, prop: u32) -> Option<f64> {
        match self.props.get(&prop) {
            Some(PropVal::Num(value)) => Some(*value),
            _ => None,
        }
    }

    /// Static text value of a class-7 property.
    pub fn text(&self, prop: u32) -> Option<&str> {
        match self.props.get(&prop) {
            Some(PropVal::Text(value)) => Some(value),
            _ => None,
        }
    }

    /// Whether a class-7 property is linked to live data.
    pub fn has_link(&self, prop: u32) -> bool {
        self.links
            .iter()
            .any(|link| link.class == 7 && link.prop == prop)
    }

    /// The state key of the first link of a class-7 property.
    pub fn link_key(&self, prop: u32) -> Option<&str> {
        self.links
            .iter()
            .find(|link| link.class == 7 && link.prop == prop)
            .map(|link| link.key.as_str())
    }
}

/// A picture ready to draw: canvas size and the object tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub name: String,
    pub etag: String,
    pub width: f64,
    pub height: f64,
    pub roots: Vec<Node>,
    /// What the server could not read in this picture.
    pub warnings: Vec<String>,
    /// Number of objects in the tree (all levels).
    pub objects: usize,
}

impl Model {
    /// Read the JSON answer of `GET /pictures/{name}`.
    pub fn parse(value: &Value) -> Result<Self, String> {
        let schema = value.get("schema").and_then(Value::as_i64);
        if schema != Some(SCHEMA) {
            return Err(format!(
                "画面模型版本 {} 不支持，本客户端只读版本 {SCHEMA}",
                schema.map_or_else(|| "未知".to_owned(), |v| v.to_string())
            ));
        }
        let objects = value
            .get("objects")
            .and_then(Value::as_array)
            .ok_or_else(|| "画面模型缺少 objects".to_owned())?;
        let roots = objects
            .iter()
            .map(parse_node)
            .collect::<Result<Vec<_>, _>>()?;
        let canvas = value.get("canvas");
        let width = canvas.and_then(|c| c.get("width")).and_then(as_f64);
        let height = canvas.and_then(|c| c.get("height")).and_then(as_f64);
        let (width, height) = match (width, height) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h),
            _ => (1920.0, 1080.0),
        };
        let warnings = value
            .get("warnings")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let objects = count(&roots);
        Ok(Self {
            name: text_of(value, "name").unwrap_or_default(),
            etag: text_of(value, "etag").unwrap_or_default(),
            width,
            height,
            roots,
            warnings,
            objects,
        })
    }
}

fn count(nodes: &[Node]) -> usize {
    nodes.iter().map(|node| 1 + count(&node.children)).sum()
}

fn as_f64(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| v.is_finite())
}

fn text_of(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn number_of(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(as_f64)
}

/// A colour field (COLORREF); `null` or a missing field is `None`.
fn colour_of(value: &Value, key: &str) -> Option<u32> {
    number_of(value, key).map(|v| v.round().clamp(0.0, 16_777_215.0) as u32)
}

fn parse_node(value: &Value) -> Result<Node, String> {
    let id = match value.get("id") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => return Err("画面对象缺少 id".to_owned()),
    };
    let kind = value
        .get("kind")
        .and_then(Value::as_u64)
        .unwrap_or(u64::MAX) as u32;
    let geometry = value.get("geometry");
    let geom = Rect {
        x: geometry.and_then(|g| number_of(g, "x")).unwrap_or(0.0),
        y: geometry.and_then(|g| number_of(g, "y")).unwrap_or(0.0),
        w: geometry.and_then(|g| number_of(g, "w")).unwrap_or(0.0),
        h: geometry.and_then(|g| number_of(g, "h")).unwrap_or(0.0),
    };

    let mut props = BTreeMap::new();
    for prop in array(value, "props") {
        if prop.get("class").and_then(Value::as_u64) != Some(7) {
            continue;
        }
        let Some(id) = prop.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let parsed = match prop.get("value") {
            Some(value @ Value::Number(_)) => as_f64(value).map(PropVal::Num),
            Some(Value::String(text)) => Some(PropVal::Text(text.clone())),
            _ => None,
        };
        if let Some(parsed) = parsed {
            props.entry(id as u32).or_insert(parsed);
        }
    }

    let links = array(value, "links")
        .iter()
        .filter_map(|link| {
            let prop = link.get("prop")?;
            Some(LinkInfo {
                key: text_of(link, "key")?,
                class: prop.get("class").and_then(Value::as_u64)? as u32,
                prop: prop.get("id").and_then(Value::as_u64)? as u32,
                expression: link
                    .get("link")
                    .and_then(|l| text_of(l, "expression"))
                    .unwrap_or_default(),
                compile_error: text_of(link, "compile_error"),
            })
        })
        .collect();

    let events = array(value, "events")
        .iter()
        .filter_map(|event| {
            Some(EventInfo {
                kind: text_of(event, "kind")?,
                actions: event
                    .get("actions")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
            })
        })
        .collect();

    let line = value
        .get("line")
        .and_then(Value::as_array)
        .and_then(|values| {
            let numbers: Vec<f64> = values.iter().filter_map(as_f64).collect();
            <[f64; 4]>::try_from(numbers).ok()
        });
    let points = array(value, "points")
        .iter()
        .filter_map(|pair| {
            let pair = pair.as_array()?;
            Some((as_f64(pair.first()?)?, as_f64(pair.get(1)?)?))
        })
        .collect();

    let widget = value.get("widget").map(parse_widget);

    let children = array(value, "children")
        .iter()
        .map(parse_node)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Node {
        id,
        kind,
        geom,
        props,
        links,
        events,
        line,
        points,
        widget,
        children,
    })
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn parse_widget(value: &Value) -> Widget {
    match value.get("type").and_then(Value::as_str) {
        Some("button") => Widget::Button {
            caption: text_of(value, "caption").unwrap_or_default(),
            text_color: colour_of(value, "text_color").unwrap_or(0),
            face_color: colour_of(value, "face_color").unwrap_or(0),
            font_pt: number_of(value, "font_size").unwrap_or(10.0),
            font: text_of(value, "font").unwrap_or_default(),
        },
        Some("value_box") => Widget::ValueBox {
            decimals: number_of(value, "decimals").unwrap_or(2.0).clamp(0.0, 6.0) as usize,
            unit: text_of(value, "unit").unwrap_or_default(),
            font_size: number_of(value, "font_size").unwrap_or(10.0),
            value_color: colour_of(value, "value_color").unwrap_or(0),
            background: colour_of(value, "background").filter(|v| *v != 0),
            tag: text_of(value, "tag").unwrap_or_default(),
        },
        Some("bar") => Widget::Bar {
            full_scale: number_of(value, "full_scale").unwrap_or(0.0),
        },
        _ => Widget::Unknown,
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! A small synthetic model in the server's shape, used by the tests of this page.
    use serde_json::{json, Value};

    pub fn prop(id: u32, value: Value) -> Value {
        json!({"class": 7, "id": id, "value": value})
    }

    pub fn link(key: &str, prop: u32) -> Value {
        json!({
            "key": key,
            "prop": {"class": 7, "id": prop},
            "link": {"expression": "TI0001.AV"},
            "items": [],
            "instance_tag": null,
            "binding": false,
        })
    }

    pub fn object(id: &str, kind: u32, x: f64, y: f64, w: f64, h: f64) -> Value {
        json!({
            "id": id,
            "kind": kind,
            "kind_name": "rect",
            "name": null,
            "geometry": {"x": x, "y": y, "w": w, "h": h},
            "props": [],
            "links": [],
            "events": [],
            "children": [],
        })
    }

    /// A model with a canvas, a black rectangle with a linked fill, and a hidden object.
    pub fn sample() -> Value {
        let mut rect = object("1", 11, 10.0, 20.0, 100.0, 50.0);
        rect["props"] = json!([prop(28, json!(255)), prop(21, json!(1))]);
        rect["links"] = json!([link("1/7:28", 28)]);
        rect["events"] = json!([{"kind": "left_click", "id": 2, "actions": [{}]}]);

        let mut text = object("2", 31, 10.0, 80.0, 200.0, 20.0);
        text["props"] = json!([prop(100, json!("标题")), prop(103, json!(10))]);
        text["links"] = json!([link("2/7:100", 100)]);

        let mut hidden = object("3", 11, 0.0, 0.0, 5.0, 5.0);
        hidden["props"] = json!([prop(120, json!(0))]);
        hidden["links"] = json!([link("3/7:120", 120)]);

        json!({
            "schema": 1,
            "name": "SAMPLE",
            "etag": "\"abc\"",
            "canvas": {"width": 800, "height": 600},
            "color_format": "colorref_bgr",
            "objects": [{
                "id": "p0",
                "kind": 1001,
                "kind_name": "picture",
                "name": null,
                "geometry": {"x": 0, "y": 0, "w": 800, "h": 600},
                "props": [],
                "links": [],
                "events": [],
                "children": [rect, text, hidden],
            }],
            "stats": {"objects": 4},
            "warnings": ["sample warning"],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::sample;
    use super::*;

    #[test]
    fn reads_the_tree_geometry_props_links_and_events() {
        let model = Model::parse(&sample()).expect("sample parses");
        assert_eq!(model.name, "SAMPLE");
        assert_eq!((model.width, model.height), (800.0, 600.0));
        assert_eq!(model.objects, 4);
        assert_eq!(model.warnings, vec!["sample warning".to_owned()]);
        let root = &model.roots[0];
        assert_eq!(root.kind, 1001);
        let rect = &root.children[0];
        assert_eq!(rect.id, "1");
        assert_eq!(
            rect.geom,
            Rect {
                x: 10.0,
                y: 20.0,
                w: 100.0,
                h: 50.0
            }
        );
        assert_eq!(rect.num(28), Some(255.0));
        assert!(rect.has_link(28));
        assert_eq!(rect.link_key(28), Some("1/7:28"));
        assert_eq!(rect.events[0].kind, "left_click");
        let text = &root.children[1];
        assert_eq!(text.text(100), Some("标题"));
        assert_eq!(text.num(103), Some(10.0));
    }

    #[test]
    fn a_wrong_schema_is_refused_with_the_versions() {
        let mut value = sample();
        value["schema"] = serde_json::json!(2);
        let error = Model::parse(&value).unwrap_err();
        assert!(error.contains("版本 2"), "{error}");
    }

    #[test]
    fn a_missing_canvas_falls_back_to_a_full_screen() {
        let mut value = sample();
        value["canvas"] = serde_json::json!({"width": 0, "height": 0});
        let model = Model::parse(&value).expect("parses");
        assert_eq!((model.width, model.height), (1920.0, 1080.0));
    }

    #[test]
    fn a_line_needs_four_numbers_and_a_polyline_takes_pairs() {
        let value = serde_json::json!({
            "id": "5", "kind": 5,
            "geometry": {"x": 0, "y": 0, "w": 10, "h": 10},
            "props": [], "links": [], "events": [],
            "points": [[1, 2], [3.5, 4], [null, 9]],
            "children": [],
        });
        let node = parse_node(&value).expect("node parses");
        assert_eq!(node.points, vec![(1.0, 2.0), (3.5, 4.0)]);
        assert_eq!(node.line, None);
        let line = serde_json::json!({
            "id": "6", "kind": 1, "geometry": {}, "props": [], "links": [], "events": [],
            "line": [1, 2, 3, 4], "children": [],
        });
        assert_eq!(
            parse_node(&line).expect("parses").line,
            Some([1.0, 2.0, 3.0, 4.0])
        );
    }

    #[test]
    fn widgets_keep_their_record_fields() {
        let button = serde_json::json!({
            "type": "button", "caption": "启动", "text_color": 255, "face_color": null,
            "font_size": 9.0, "font": "宋体",
        });
        match parse_widget(&button) {
            Widget::Button {
                caption,
                text_color,
                face_color,
                font_pt,
                ..
            } => {
                assert_eq!(caption, "启动");
                assert_eq!(text_color, 255);
                assert_eq!(face_color, 0);
                assert_eq!(font_pt, 9.0);
            }
            other => panic!("expected a button, got {other:?}"),
        }
        let value_box = serde_json::json!({
            "type": "value_box", "tag": "T1", "decimals": 99, "unit": "kPa",
            "font_size": 12, "value_color": 16711680, "background": 0,
        });
        match parse_widget(&value_box) {
            Widget::ValueBox {
                decimals,
                background,
                value_color,
                ..
            } => {
                assert_eq!(decimals, 6, "decimals are clamped");
                assert_eq!(background, None, "a zero background is no background");
                assert_eq!(value_color, 16_711_680);
            }
            other => panic!("expected a value box, got {other:?}"),
        }
        assert_eq!(
            parse_widget(&serde_json::json!({"type": "other"})),
            Widget::Unknown
        );
    }
}
