//! Vendor names for picture properties, object types, events and actions, read from the
//! UWin install (`Language/0/14.ini`, `Language/0/15.ini`), plus which property ids the
//! `snet pic render` renderer interprets.

use crate::picture::{Picture, PictureObject};
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

/// Class-7 property ids `render_svg` reads (geometry, fill, line, text, visibility, widget kind);
/// ids ≥ 1000 are vertices (`1000` count / x1, `1001+i` x, `1256+i` y …). 16 (旋转角度) is
/// listed because the only objects using it are lines, whose angle is already in their vertices.
pub const RENDERED_PROPS: &[u32] = &[
    1, 2, 3, 4, 5, 6, 16, 21, 22, 23, 24, 25, 28, 29, 40, 41, 42, 71, 80, 81, 82, 83, 84, 85, 100,
    101, 103, 105, 107, 108, 110, 117, 120, 135, 136, 138, 192, 310,
];

pub fn is_rendered(id: u32) -> bool {
    id >= 1000 || RENDERED_PROPS.contains(&id)
}

/// Names snet itself established (not in the vendor table).
fn snet_name(id: u32) -> Option<&'static str> {
    Some(match id {
        310 => "专用控件种类（snet：.dtx 结构体类型）",
        1000.. => "顶点坐标（snet）",
        _ => return None,
    })
}

#[derive(Clone, Debug, Default)]
pub struct PictureNames {
    sections: HashMap<String, HashMap<String, String>>,
}

impl PictureNames {
    /// `system_dir` is the install's `System` folder; the tables are in `../Language/0/`.
    pub fn load(system_dir: &Path) -> Result<Self> {
        let language = system_dir
            .parent()
            .context("--system-dir has no parent folder")?
            .join("Language")
            .join("0");
        let mut names = Self::default();
        for file in ["14.ini", "15.ini"] {
            let path = language.join(file);
            let bytes =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            names.add_ini(&encoding_rs::GBK.decode(&bytes).0);
        }
        Ok(names)
    }

    pub fn add_ini(&mut self, text: &str) {
        let mut section = String::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with(';') || line.is_empty() {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.to_owned();
            } else if let Some((key, value)) = line.split_once('=') {
                let value = value.trim();
                if !value.is_empty() {
                    self.sections
                        .entry(section.clone())
                        .or_default()
                        .insert(key.trim().to_owned(), value.to_owned());
                }
            }
        }
    }

    fn get(&self, section: &str, key: impl ToString) -> Option<&str> {
        self.sections
            .get(section)
            .and_then(|s| s.get(&key.to_string()))
            .map(String::as_str)
    }

    /// `[PropName]`, falling back to the names snet established.
    pub fn property(&self, id: u32) -> Option<&str> {
        self.get("PropName", id).or_else(|| snet_name(id))
    }

    /// `[PropGroupName]`: the first header line of a `<P>` block.
    pub fn group(&self, group: u32) -> Option<&str> {
        self.get("PropGroupName", group)
    }

    /// `[PropEnum<id>]` value name, e.g. property 21 value 4 = 渐变.
    pub fn enum_value(&self, id: u32, value: &str) -> Option<&str> {
        self.get(&format!("PropEnum{id}"), value.trim())
    }

    /// `[ObjBaseName]` (`rect`, `gallery`, `spec` …).
    pub fn kind(&self, kind: u32) -> Option<&str> {
        self.get("ObjBaseName", kind)
    }

    /// `[Action]` (1 赋值, 2 打开画面 … 9 登录).
    pub fn action(&self, action: u32) -> Option<&str> {
        self.get("Action", action)
    }

    /// `[Event]` (1 鼠标左键按下 …); how the two stored event numbers map onto it is unconfirmed.
    pub fn event(&self, event: u32) -> Option<&str> {
        self.get("Event", event)
    }

    /// `[ValTypeName]` of the second header line (3 整数型, 4 文本型, 5 开关型 …).
    pub fn value_type(&self, code: u32) -> Option<&str> {
        self.get("ValTypeName", code)
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PropertyUsage {
    pub class: u32,
    pub id: u32,
    /// First header line (`[PropGroupName]` index) as stored.
    pub group: Option<u32>,
    /// Second header line (`[ValTypeName]` code).
    pub value_type: Option<u32>,
    pub objects: usize,
    pub linked: usize,
    /// Up to five distinct values, in first-seen order.
    pub values: Vec<String>,
    pub rendered: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PictureUsage {
    pub objects: usize,
    pub kinds: BTreeMap<u32, usize>,
    pub properties: Vec<PropertyUsage>,
    /// `"<first> <second>"` event header numbers → count.
    pub events: BTreeMap<String, usize>,
    /// Action number → (stored display name, count).
    pub actions: BTreeMap<u32, (String, usize)>,
}

fn walk<'a>(objects: &'a [PictureObject], out: &mut Vec<&'a PictureObject>) {
    for object in objects {
        out.push(object);
        walk(&object.children, out);
    }
}

/// Every object of the picture, depth first.
pub fn all_objects(picture: &Picture) -> Vec<&PictureObject> {
    let mut out = Vec::new();
    walk(&picture.roots, &mut out);
    out
}

/// Count property / object-type / event / action usage over the whole picture.
pub fn usage(picture: &Picture) -> PictureUsage {
    let objects = all_objects(picture);
    let mut usage = PictureUsage {
        objects: objects.len(),
        ..PictureUsage::default()
    };
    let mut props: BTreeMap<(u32, u32), PropertyUsage> = BTreeMap::new();
    for object in &objects {
        *usage.kinds.entry(object.kind).or_default() += 1;
        for prop in &object.props {
            let entry = props
                .entry((prop.class, prop.id))
                .or_insert_with(|| PropertyUsage {
                    class: prop.class,
                    id: prop.id,
                    group: prop.fields.first().and_then(|f| f.trim().parse().ok()),
                    value_type: prop.fields.get(1).and_then(|f| f.trim().parse().ok()),
                    rendered: prop.class == 7 && is_rendered(prop.id),
                    ..PropertyUsage::default()
                });
            entry.objects += 1;
            entry.linked += usize::from(!prop.links.is_empty());
            if let Some(value) = prop.fields.last() {
                if entry.values.len() < 5 && !entry.values.contains(value) {
                    entry.values.push(value.clone());
                }
            }
        }
        let lines: Vec<&str> = object.events.iter().map(|l| l.trim()).collect();
        for (i, line) in lines.iter().enumerate() {
            match *line {
                "<E>" => {
                    let key = format!(
                        "{} {}",
                        lines.get(i + 1).unwrap_or(&""),
                        lines.get(i + 2).unwrap_or(&"")
                    );
                    *usage.events.entry(key).or_default() += 1;
                }
                "<A>" => {
                    if let Some(action) = lines.get(i + 2).and_then(|l| l.parse().ok()) {
                        let name = lines
                            .get(i + 4)
                            .map(|l| l.trim_matches('"').to_owned())
                            .unwrap_or_default();
                        let entry = usage.actions.entry(action).or_insert((name, 0));
                        entry.1 += 1;
                    }
                }
                _ => {}
            }
        }
    }
    usage.properties = props.into_values().collect();
    usage
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::parse_picture;

    const PIC: &str = "<O>\r\n11\r\n<Ps>\r\n<P>\r\n7\r\n21\r\n3\r\n3\r\n0\r\n26\r\n0\r\n4\r\n</P>\r\n\
        <P>\r\n7\r\n131\r\n7\r\n3\r\n7\r\n26\r\n0\r\n3\r\n</P>\r\n</Ps>\r\n<Es>\r\n<E>\r\n3\r\n2\r\n0\r\n0\r\n\
        <As>\r\n<A>\r\n20\r\n1\r\n10\r\n\"赋值\"\r\n</A>\r\n</As>\r\n</E>\r\n</Es>\r\n</O>\r\n";

    #[test]
    fn counts_properties_events_and_actions() {
        let picture = parse_picture(PIC).unwrap();
        let usage = usage(&picture);
        assert_eq!(usage.objects, 1);
        assert_eq!(usage.kinds.get(&11), Some(&1));
        let fill = usage.properties.iter().find(|p| p.id == 21).unwrap();
        assert_eq!(
            (fill.group, fill.value_type, fill.rendered),
            (Some(3), Some(3), true)
        );
        assert_eq!(fill.values, vec!["4".to_owned()]);
        let border = usage.properties.iter().find(|p| p.id == 131).unwrap();
        assert!(!border.rendered);
        assert_eq!(usage.events.get("3 2"), Some(&1));
        assert_eq!(usage.actions.get(&1), Some(&("赋值".to_owned(), 1)));
    }

    #[test]
    fn looks_up_vendor_names() {
        let mut names = PictureNames::default();
        names.add_ini(
            "[PropGroupName]\r\n3=填充\r\n[PropName]\r\n21=填充模式\r\n135=边界3D\r\n\
             [PropEnum21]\r\n4=渐变\r\n[ObjBaseName]\r\n11=rect\r\n[Action]\r\n1=赋值\r\n",
        );
        assert_eq!(names.property(21), Some("填充模式"));
        assert_eq!(names.group(3), Some("填充"));
        assert_eq!(names.enum_value(21, "4"), Some("渐变"));
        assert_eq!(names.kind(11), Some("rect"));
        assert_eq!(names.action(1), Some("赋值"));
        assert_eq!(names.property(1257), Some("顶点坐标（snet）"));
        assert_eq!(names.property(98), None);
    }
}
