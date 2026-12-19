//! The render model of a picture (JSON for a native client) and the evaluation plan derived
//! from it (which links to evaluate, which widgets show live values, where each object is).

use super::eval::{compile_link, tag_by_index, tag_json};
use super::json::{event_json, link_json, num};
use crate::core::{TagId, TagRegistry};
use serde_json::{json, Value};
use snet_protocol::{
    expression::{Expr, Value as ExprValue},
    picture::{kind_name, Picture, PictureObject, PictureProp},
    picture_project::decode_gbk,
    picture_runtime::Link,
};
use std::{collections::HashMap, sync::Arc};

/// Bumped when the JSON shape changes, so cached ETags of older shapes stop matching.
pub const MODEL_SCHEMA: u32 = 1;

/// An extension property of a gallery instance (`9:10256…`): the template author's named
/// parameters (`NAME`, colours, flags). `.NAME` in an expression of the instance reads it.
#[derive(Clone, Debug)]
pub struct ExtProp {
    pub name: String,
    pub value_type: Option<i64>,
    /// The stored value.
    pub value: ExprValue,
    /// A link on the property makes its value dynamic.
    pub link: Option<(Link, Result<Expr, String>)>,
}

/// Binding of a gallery instance to a record point or algorithm block (`9:9999`): the cached
/// name and the packed index the editor stored, what they resolve to in this project, and
/// the instance's extension properties.
#[derive(Clone, Debug)]
pub struct Instance {
    pub cached_name: Option<String>,
    pub packed_index: Option<u32>,
    /// Name `.ATTR` items resolve against: the registry tag when found, else the cached name.
    pub tag: Option<String>,
    pub in_registry: bool,
    pub ext: Vec<ExtProp>,
}

pub struct PlannedLink {
    /// `<object id>/<class>:<prop>` (`#n` for a second link on the same property).
    pub key: String,
    pub link: Link,
    pub compiled: Result<Expr, String>,
    /// Value type of the property (`[ValTypeName]`), when the header carries one.
    pub prop_type: Option<i64>,
    pub instance: Option<Arc<Instance>>,
}

/// A `.dtx` widget that shows a live value (value box, bar): `<id>/widget:value`.
pub struct PlannedWidget {
    pub key: String,
    pub tag: Option<TagId>,
}

pub struct ObjectEntry {
    /// Index path from the picture's roots.
    pub path: Vec<usize>,
    pub instance: Option<Arc<Instance>>,
}

#[derive(Default)]
pub struct Plan {
    pub links: Vec<PlannedLink>,
    pub widgets: Vec<PlannedWidget>,
    pub objects: HashMap<String, ObjectEntry>,
}

pub fn object_at<'a>(picture: &'a Picture, path: &[usize]) -> Option<&'a PictureObject> {
    let (first, rest) = path.split_first()?;
    let mut object = picture.roots.get(*first)?;
    for index in rest {
        object = object.children.get(*index)?;
    }
    Some(object)
}

#[derive(Clone, Copy, Debug, Default)]
struct Geometry {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Picture size: the root object's, else its canvas child's, else a 1920x1080 screen
/// (same rule as the SVG renderer).
fn canvas_size(picture: &Picture) -> (f64, f64) {
    picture
        .roots
        .iter()
        .flat_map(|root| std::iter::once(root).chain(root.children.iter()))
        .find_map(|object| match (object.number(3), object.number(4)) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some((w, h)),
            _ => None,
        })
        .unwrap_or((1920.0, 1080.0))
}

fn walk<'a>(object: &'a PictureObject, visit: &mut dyn FnMut(&'a PictureObject)) {
    visit(object);
    for child in &object.children {
        walk(child, visit);
    }
}

/// Typed value of a stored property: quoted text stays text, numbers become numbers.
fn prop_value(raw: &str) -> Value {
    let text = raw.trim();
    if let Some(inner) = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return json!(inner);
    }
    if let Ok(integer) = text.parse::<i64>() {
        return json!(integer);
    }
    match text.parse::<f64>() {
        Ok(float) => num(float),
        Err(_) => json!(text),
    }
}

fn prop_type(prop: &PictureProp) -> Option<i64> {
    // The header is `group, value type, ...` followed by the value; a record with fewer than
    // two fields has no header.
    if prop.fields.len() < 3 {
        return None;
    }
    prop.fields.get(1)?.trim().parse().ok()
}

/// Stored value of an extension property by its value type (4 text, 0/9 float, else integer).
fn ext_value(value_type: Option<i64>, raw: &str) -> ExprValue {
    let text = raw.trim();
    let unquoted = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'));
    match (value_type, unquoted) {
        (Some(4), _) | (_, Some(_)) => ExprValue::Str(unquoted.unwrap_or(text).to_owned()),
        (Some(0 | 9), None) => ExprValue::Double(text.parse().unwrap_or(0.0)),
        (_, None) => match text.parse::<i64>() {
            Ok(v) => ExprValue::Int(v),
            Err(_) => ExprValue::Double(text.parse().unwrap_or(0.0)),
        },
    }
}

fn le_u32(record: &[u8], at: usize) -> Option<u32> {
    record
        .get(at..at + 4)
        .map(|bytes| u32::from_le_bytes(bytes.try_into().expect("4 bytes")))
}

fn record_text(record: &[u8], at: usize, len: usize) -> String {
    let Some(field) = record.get(at..at + len) else {
        return String::new();
    };
    let end = field.iter().position(|&b| b == 0).unwrap_or(len);
    decode_gbk(&field[..end])
}

struct Builder<'a> {
    registry: &'a TagRegistry,
    dtx: &'a HashMap<u32, Vec<u8>>,
    /// How many objects carry each instance id (only unique ids are used as object ids).
    id_counts: HashMap<u32, usize>,
    plan: Plan,
    objects: usize,
    events: usize,
    links: usize,
}

impl<'a> Builder<'a> {
    fn object_id(&self, object: &PictureObject, path: &[usize]) -> String {
        match object.instance_id() {
            Some(id) if self.id_counts.get(&id) == Some(&1) => id.to_string(),
            _ => format!(
                "p{}",
                path.iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join("-")
            ),
        }
    }

    /// The gallery-instance binding stored on this object, if any.
    fn binding(
        &self,
        object: &PictureObject,
        parent: Option<&Arc<Instance>>,
    ) -> Option<Arc<Instance>> {
        // Extension properties: `<P> 9 10256.. [group, type, ?, ?, "NAME", "", 0, value]`.
        let mut ext: Vec<ExtProp> = object
            .props
            .iter()
            .filter(|prop| prop.class == 9 && prop.id >= 10256)
            .filter_map(|prop| {
                let name = prop.fields.get(4)?.trim();
                let name = name.strip_prefix('"')?.strip_suffix('"')?.to_owned();
                let value_type = prop
                    .fields
                    .get(1)
                    .and_then(|f| f.trim().parse::<i64>().ok());
                let value = ext_value(value_type, prop.fields.last()?);
                let link = prop.links.first().map(|lines| {
                    let link = Link::parse(lines);
                    let compiled = compile_link(&link);
                    (link, compiled)
                });
                Some(ExtProp {
                    name,
                    value_type,
                    value,
                    link,
                })
            })
            .collect();
        let Some(prop) = object
            .props
            .iter()
            .find(|prop| prop.class == 9 && prop.id == 9999)
        else {
            // Parameters without a binding of their own (a group carrying template
            // parameters): they extend the enclosing instance.
            if ext.is_empty() {
                return None;
            }
            let parent = parent.map(|p| p.as_ref());
            ext.extend(parent.map(|p| p.ext.clone()).unwrap_or_default());
            return Some(Arc::new(Instance {
                cached_name: parent.and_then(|p| p.cached_name.clone()),
                packed_index: parent.and_then(|p| p.packed_index),
                tag: parent.and_then(|p| p.tag.clone()),
                in_registry: parent.is_some_and(|p| p.in_registry),
                ext,
            }));
        };
        let cached_name = prop
            .links
            .first()
            .map(|lines| Link::parse(lines).expression)
            .map(|name| {
                let name = name.trim();
                name.strip_suffix(".AV")
                    .or_else(|| name.strip_suffix(".av"))
                    .unwrap_or(name)
                    .to_owned()
            })
            .filter(|name| !name.is_empty());
        let packed_index = prop
            .fields
            .last()
            .and_then(|field| field.trim().parse::<u32>().ok());
        let by_name = cached_name
            .as_deref()
            .and_then(|name| self.registry.by_name(name));
        let by_index = packed_index.and_then(|index| tag_by_index(self.registry, index));
        let (tag, in_registry) = match by_name.or(by_index) {
            Some(tag) => (Some(tag.name.clone()), true),
            None => (cached_name.clone(), false),
        };
        Some(Arc::new(Instance {
            cached_name,
            packed_index,
            tag,
            in_registry,
            ext,
        }))
    }
    fn geometry_json(g: Geometry) -> Value {
        json!({"x": num(g.x), "y": num(g.y), "w": num(g.w), "h": num(g.h)})
    }

    /// Line end points (same reconstruction as the SVG renderer: an omitted coordinate is the
    /// other end plus/minus the box size in the direction of 7:16).
    fn line_ends(object: &PictureObject, g: Geometry) -> [f64; 4] {
        let [x1, y1, x2, y2] = [1000, 1001, 1002, 1003].map(|id| object.number(id));
        let angle = object.number(16).unwrap_or(0.0).to_radians();
        let (dx, dy) = (angle.cos(), -angle.sin());
        let sign = |v: f64| if v.abs() < 1e-9 { 0.0 } else { v.signum() };
        let w = object.number(3).unwrap_or(0.0);
        let h = object.number(4).unwrap_or(0.0);
        let axis = |a: Option<f64>, b: Option<f64>, size: f64, d: f64, origin: f64| match (a, b) {
            (Some(a), Some(b)) => (a, b),
            (None, Some(b)) => (b - sign(d) * size, b),
            (Some(a), None) => (a, a + sign(d) * size),
            (None, None) => (origin, origin + sign(d) * size),
        };
        let (x1, x2) = axis(x1, x2, w, dx, g.x);
        let (y1, y2) = axis(y1, y2, h, dy, g.y);
        [x1, y1, x2, y2]
    }

    fn points(object: &PictureObject) -> Value {
        let count = object.number(1000).unwrap_or(0.0).max(0.0) as u32;
        Value::Array(
            (0..count)
                .map(|i| {
                    json!([
                        num(object.number(1001 + i).unwrap_or(0.0)),
                        num(object.number(1256 + i).unwrap_or(0.0))
                    ])
                })
                .collect(),
        )
    }

    /// `.dtx` content of a special widget (kind 104) plus the live-value plan entry.
    fn widget(&mut self, object: &PictureObject, id: &str) -> Option<Value> {
        let kind = object.number(310).map(|v| v as i64);
        let record = object.instance_id().and_then(|iid| self.dtx.get(&iid));
        let Some(record) = record else {
            return Some(json!({"type": "unknown", "kind": kind, "record": false}));
        };
        let kind = kind.or(match record.len() {
            132 => Some(11201),
            208 => Some(30000),
            20 => Some(20001),
            _ => None,
        });
        let bound = |this: &Self, name: &str, index: Option<u32>| {
            this.registry
                .by_name(name)
                .filter(|_| !name.trim().is_empty())
                .or_else(|| index.and_then(|index| tag_by_index(this.registry, index)))
                .map(|tag| tag.id)
        };
        match kind {
            Some(11201) if record.len() >= 132 => Some(json!({
                "type": "button",
                "caption": record_text(record, 36, 64),
                "text_color": le_u32(record, 12),
                "face_color": le_u32(record, 16),
                "font_size": le_u32(record, 32).map(|v| f64::from(v) / 10.0),
                "font": record_text(record, 100, 32),
            })),
            Some(30000) if record.len() >= 208 => {
                let index = le_u32(record, 0);
                let tag_text = record_text(record, 112, 64);
                let tag = bound(self, &tag_text, index);
                self.plan.widgets.push(PlannedWidget {
                    key: format!("{id}/widget:value"),
                    tag,
                });
                Some(json!({
                    "type": "value_box",
                    "tag": tag_text,
                    "packed_index": index,
                    "bound_tag": tag.map(|id| tag_json(self.registry, id)),
                    "decimals": le_u32(record, 4),
                    "unit": record_text(record, 8, 32),
                    "font_size": le_u32(record, 48),
                    "value_color": le_u32(record, 92),
                    "alarm_color": le_u32(record, 96),
                    "background": le_u32(record, 176),
                }))
            }
            Some(20001) if record.len() >= 8 => {
                let index = le_u32(record, 4);
                let tag = bound(self, "", index);
                self.plan.widgets.push(PlannedWidget {
                    key: format!("{id}/widget:value"),
                    tag,
                });
                Some(json!({
                    "type": "bar",
                    "full_scale": le_u32(record, 0),
                    "packed_index": index,
                    "bound_tag": tag.map(|id| tag_json(self.registry, id)),
                }))
            }
            other => Some(json!({
                "type": "unknown", "kind": other, "record": true, "record_len": record.len(),
            })),
        }
    }

    fn node(
        &mut self,
        object: &PictureObject,
        path: &mut Vec<usize>,
        parent: Geometry,
        parent_instance: Option<&Arc<Instance>>,
    ) -> Value {
        let id = self.object_id(object, path);
        let g = Geometry {
            x: object.number(1).unwrap_or(parent.x),
            y: object.number(2).unwrap_or(parent.y),
            w: object.number(3).unwrap_or(parent.w),
            h: object.number(4).unwrap_or(parent.h),
        };
        let own_binding = self.binding(object, parent_instance);
        let instance = own_binding.as_ref().or(parent_instance);
        let instance_tag = instance.and_then(|inst| inst.tag.clone());
        let instance = instance.cloned();
        self.plan.objects.insert(
            id.clone(),
            ObjectEntry {
                path: path.clone(),
                instance: instance.clone(),
            },
        );
        self.objects += 1;

        let props: Vec<Value> = object
            .props
            .iter()
            .map(|prop| {
                let mut entry = json!({
                    "class": prop.class,
                    "id": prop.id,
                    "value": prop.fields.last().map(|raw| prop_value(raw)),
                });
                if let Some(value_type) = prop_type(prop) {
                    entry["value_type"] = json!(value_type);
                }
                entry
            })
            .collect();

        let mut links = Vec::new();
        for prop in &object.props {
            for (index, lines) in prop.links.iter().enumerate() {
                let link = Link::parse(lines);
                let key = if index == 0 {
                    format!("{id}/{}:{}", prop.class, prop.id)
                } else {
                    format!("{id}/{}:{}#{index}", prop.class, prop.id)
                };
                let compiled = compile_link(&link);
                let items: Vec<String> = compiled
                    .as_ref()
                    .map(|expr| {
                        let mut names: Vec<String> = expr
                            .items()
                            .iter()
                            .map(|item| item.display_name())
                            .collect();
                        names.dedup();
                        names
                    })
                    .unwrap_or_default();
                let binding = prop.class == 9 && prop.id == 9999;
                let mut entry = json!({
                    "key": key,
                    "prop": {"class": prop.class, "id": prop.id},
                    "link": link_json(&link),
                    "items": items,
                    "instance_tag": instance_tag,
                    "binding": binding,
                });
                if let Err(reason) = &compiled {
                    entry["compile_error"] = json!(reason);
                }
                links.push(entry);
                self.links += 1;
                if !binding {
                    self.plan.links.push(PlannedLink {
                        key,
                        link,
                        compiled,
                        prop_type: prop_type(prop),
                        instance: instance.clone(),
                    });
                }
            }
        }

        let events: Vec<Value> = object.typed_events().iter().map(event_json).collect();
        self.events += events.len();

        let mut node = json!({
            "id": id,
            "kind": object.kind,
            "kind_name": kind_name(object.kind),
            "name": object.value(191),
            "geometry": Self::geometry_json(g),
            "props": props,
            "links": links,
            "events": events,
        });
        if object.kind == 1 {
            node["line"] = json!(Self::line_ends(object, g).map(num));
        }
        if matches!(object.kind, 5 | 19) {
            node["points"] = Self::points(object);
        }
        if object.kind == 104 {
            if let Some(widget) = self.widget(object, &id) {
                node["widget"] = widget;
            }
        }
        if let Some(own) = &own_binding {
            node["instance"] = json!({
                "cached_name": own.cached_name,
                "packed_index": own.packed_index,
                "tag": own.tag,
                "in_registry": own.in_registry,
                "ext": own.ext.iter().map(|ext| json!({
                    "name": ext.name,
                    "value_type": ext.value_type,
                    "value": match &ext.value {
                        ExprValue::Int(v) => json!(v),
                        ExprValue::Double(v) => num(*v),
                        ExprValue::Str(s) => json!(s),
                    },
                    "dynamic": ext.link.is_some(),
                })).collect::<Vec<_>>(),
            });
        }

        let mut children = Vec::with_capacity(object.children.len());
        for (index, child) in object.children.iter().enumerate() {
            path.push(index);
            children.push(self.node(child, path, g, instance.as_ref()));
            path.pop();
        }
        node["children"] = Value::Array(children);
        node
    }
}

/// Build the model JSON and the evaluation plan of a parsed picture.
pub fn build(
    name: &str,
    etag: &str,
    picture: &Picture,
    dtx: &HashMap<u32, Vec<u8>>,
    registry: &TagRegistry,
    warnings: Vec<String>,
) -> (Value, Plan) {
    let mut id_counts: HashMap<u32, usize> = HashMap::new();
    for root in &picture.roots {
        walk(root, &mut |object| {
            if let Some(id) = object.instance_id() {
                *id_counts.entry(id).or_default() += 1;
            }
        });
    }
    let mut builder = Builder {
        registry,
        dtx,
        id_counts,
        plan: Plan::default(),
        objects: 0,
        events: 0,
        links: 0,
    };
    let mut objects = Vec::new();
    for (index, root) in picture.roots.iter().enumerate() {
        let mut path = vec![index];
        objects.push(builder.node(root, &mut path, Geometry::default(), None));
    }
    let (width, height) = canvas_size(picture);
    let model = json!({
        "schema": MODEL_SCHEMA,
        "name": name,
        "etag": etag,
        "canvas": {"width": num(width), "height": num(height)},
        "color_format": "colorref_bgr",
        "objects": objects,
        "stats": {
            "objects": builder.objects,
            "dynamic_links": builder.links,
            "events": builder.events,
            "widgets": builder.plan.widgets.len(),
        },
        "warnings": warnings,
    });
    (model, builder.plan)
}
