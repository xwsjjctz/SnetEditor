//! Read-only references from parsed picture objects.
use serde::Serialize;
use snet_protocol::picture::{decode_picture_text, parse_picture, PictureObject};
use snet_protocol::picture_runtime::{parse_events, ActionOp};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Debug, Default, Serialize)]
pub struct PictureIndex {
    pub refs: Vec<PictureRef>,
    pub issues: Vec<PictureIssue>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct PictureRef {
    pub tag: String,
    pub picture: String,
    pub object_path: String,
    pub object_id: Option<u32>,
    pub kind: u32,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub source: String,
    pub expression: String,
    pub popups: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct PictureIssue {
    pub tag: String,
    pub picture: String,
    pub severity: String,
    pub message: String,
}

fn matching_tags<'a>(text: &str, tags: &'a BTreeMap<String, String>) -> Vec<&'a String> {
    let upper = text.to_ascii_uppercase();
    let mut matched = std::collections::BTreeSet::new();
    for word in upper.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-')) {
        if word.is_empty() {
            continue;
        }
        // Prefer a complete catalog name such as LV-01. Otherwise the minus
        // sign may separate two operands in an expression.
        if let Some((tag, _)) = tags.get_key_value(word) {
            matched.insert(tag);
        } else if word.contains('-') {
            for part in word.split('-').filter(|s| !s.is_empty()) {
                if let Some((tag, _)) = tags.get_key_value(part) {
                    matched.insert(tag);
                }
            }
        }
    }
    matched.into_iter().collect()
}
fn walk(
    obj: &PictureObject,
    picture: &str,
    path: String,
    tags: &BTreeMap<String, String>,
    out: &mut PictureIndex,
) {
    let popups: Vec<String> = parse_events(&obj.events)
        .into_iter()
        .flat_map(|event| event.actions)
        .filter_map(|action| match action.op {
            ActionOp::OpenPicture { name } | ActionOp::OpenGalleryWindow { name, .. }
                if !name.is_empty() =>
            {
                Some(name)
            }
            _ => None,
        })
        .collect();
    for popup in &popups {
        if let Some(name) = popup
            .to_ascii_uppercase()
            .strip_prefix("S02")
            .and_then(|n| tags.get_key_value(n))
        {
            out.refs.push(PictureRef {
                tag: name.0.clone(),
                picture: picture.into(),
                object_path: path.clone(),
                object_id: obj.instance_id(),
                kind: obj.kind,
                x: obj.number(1),
                y: obj.number(2),
                source: "popup name".into(),
                expression: popup.clone(),
                popups: popups.clone(),
            });
        }
    }
    let mut scan = |source: String, text: &str| {
        for tag in matching_tags(text, tags) {
            out.refs.push(PictureRef {
                tag: tag.clone(),
                picture: picture.into(),
                object_path: path.clone(),
                object_id: obj.instance_id(),
                kind: obj.kind,
                x: obj.number(1),
                y: obj.number(2),
                source: source.clone(),
                expression: text.into(),
                popups: popups.clone(),
            });
        }
    };
    for prop in &obj.props {
        for field in &prop.fields {
            scan(format!("property {}:{}", prop.class, prop.id), field);
        }
        for link in &prop.links {
            for line in link {
                scan(format!("link {}:{}", prop.class, prop.id), line);
            }
        }
    }
    for event in &obj.events {
        scan("event".into(), event);
    }
    let linked: std::collections::BTreeSet<_> = obj
        .props
        .iter()
        .flat_map(|p| &p.links)
        .flatten()
        .flat_map(|line| matching_tags(line, tags))
        .cloned()
        .collect();
    let modes: Vec<_> = linked.iter().filter(|t| t.ends_with("_AM")).collect();
    let values: Vec<_> = linked.iter().filter(|t| !t.ends_with("_AM")).collect();
    if modes.len() == 1
        && values.len() == 1
        && modes[0].strip_suffix("_AM") != Some(values[0].as_str())
    {
        out.issues.push(PictureIssue {
            tag: values[0].clone(),
            picture: picture.into(),
            severity: "review".into(),
            message: format!(
                "Object {path}: value {} and mode {} have different base names; check the binding",
                values[0], modes[0]
            ),
        });
    }
    for (i, child) in obj.children.iter().enumerate() {
        walk(child, picture, format!("{path}/{i}"), tags, out);
    }
}
pub(crate) fn record_text(record: &[u8], start: usize, len: usize) -> Option<String> {
    let data = record.get(start..start + len)?;
    let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
    Some(
        encoding_rs::GB18030
            .decode(&data[..end])
            .0
            .trim()
            .to_owned(),
    )
}
fn audit_group(
    obj: &PictureObject,
    picture: &str,
    path: &str,
    tags: &BTreeMap<String, String>,
    dtx: &std::collections::HashMap<u32, Vec<u8>>,
    out: &mut PictureIndex,
) {
    if let Some(record) = obj
        .instance_id()
        .and_then(|id| dtx.get(&id))
        .filter(|r| r.len() == 208)
    {
        if let Some(target) = record_text(record, 112, 64) {
            let popups: Vec<String> = parse_events(&obj.events)
                .into_iter()
                .flat_map(|e| e.actions)
                .filter_map(|a| match a.op {
                    ActionOp::OpenPicture { name } | ActionOp::OpenGalleryWindow { name, .. } => {
                        Some(name)
                    }
                    _ => None,
                })
                .collect();
            for tag in matching_tags(&target, tags) {
                out.refs.push(PictureRef {
                    tag: tag.clone(),
                    picture: picture.into(),
                    object_path: path.into(),
                    object_id: obj.instance_id(),
                    kind: obj.kind,
                    x: obj.number(1),
                    y: obj.number(2),
                    source: "dtx value".into(),
                    expression: target.clone(),
                    popups: popups.clone(),
                });
            }
        }
    }
    // Compare only direct siblings in small explicit groups, not the entire picture.
    if (2..=12).contains(&obj.children.len()) && obj.kind != 1001 {
        let mut bars = std::collections::BTreeSet::new();
        let mut values = std::collections::BTreeSet::new();
        let mut popups = std::collections::BTreeSet::new();
        for child in &obj.children {
            for id in [24, 25] {
                if let Some(target) = child.link_target(id) {
                    bars.extend(matching_tags(&target, tags).into_iter().cloned());
                }
            }
            if let Some(record) = child
                .instance_id()
                .and_then(|id| dtx.get(&id))
                .filter(|r| r.len() == 208)
            {
                if let Some(target) = record_text(record, 112, 64) {
                    for tag in matching_tags(&target, tags) {
                        values.insert(tag.clone());
                        if let (Some(shown), Some(expected)) =
                            (record_text(record, 8, 32), tags.get(tag))
                        {
                            if !shown.is_empty()
                                && !expected.is_empty()
                                && !shown.eq_ignore_ascii_case(expected.trim())
                            {
                                out.issues.push(PictureIssue { tag: tag.clone(), picture: picture.into(), severity: "review".into(), message: format!("Group {path}: displayed unit {shown:?} differs from point unit {expected:?}") });
                            }
                        }
                    }
                }
            }
            for event in parse_events(&child.events) {
                for action in event.actions {
                    if let ActionOp::OpenPicture { name }
                    | ActionOp::OpenGalleryWindow { name, .. } = action.op
                    {
                        popups.insert(name.to_ascii_uppercase());
                    }
                }
            }
        }
        if bars.len() == 1 && values.len() == 1 && bars != values {
            let value = values.iter().next().unwrap();
            out.issues.push(PictureIssue {
                tag: value.clone(),
                picture: picture.into(),
                severity: "review".into(),
                message: format!(
                    "Group {path}: numeric value {value} and level bar {} use different tags",
                    bars.iter().next().unwrap()
                ),
            });
        }
        if values.len() == 1 && popups.len() == 1 {
            let tag = values.iter().next().unwrap();
            let popup = popups.iter().next().unwrap();
            // Restrict naming inference to the observed S02 + LV + digits convention.
            if tag.starts_with("LV")
                && tag[2..].chars().all(|c| c.is_ascii_digit())
                && tag.len() > 2
            {
                if let Some(target) = popup.strip_prefix("S02LV") {
                    if !target.is_empty()
                        && target.chars().all(|c| c.is_ascii_digit())
                        && target != &tag[2..]
                    {
                        out.issues.push(PictureIssue {
                            tag: tag.clone(),
                            picture: picture.into(),
                            severity: "review".into(),
                            message: format!(
                                "Group {path}: value {tag} opens {popup}; target suffix differs"
                            ),
                        });
                    }
                }
            }
        }
    }
    for (i, child) in obj.children.iter().enumerate() {
        audit_group(child, picture, &format!("{path}/{i}"), tags, dtx, out);
    }
}
/// Shared deterministic discovery, retaining original paths (including extension case).
pub(crate) fn picture_files(
    root: &Path,
    warnings: &mut Vec<String>,
) -> Vec<(String, std::path::PathBuf)> {
    fn entries(dir: &Path, warnings: &mut Vec<String>) -> Vec<std::path::PathBuf> {
        let iter = match fs::read_dir(dir) {
            Ok(iter) => iter,
            Err(error) => {
                warnings.push(format!("{}: {error}", dir.display()));
                return Vec::new();
            }
        };
        let mut paths = Vec::new();
        for entry in iter {
            match entry {
                Ok(entry) => paths.push(entry.path()),
                Err(error) => warnings.push(format!("{}: {error}", dir.display())),
            }
        }
        paths.sort();
        paths
    }
    let mut result = Vec::new();
    for station in entries(root, warnings) {
        let Some(name) = station.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.to_ascii_lowercase().starts_with("data") {
            continue;
        }
        let dir = station.join("pic");
        if !dir.is_dir() {
            continue;
        }
        for file in entries(&dir, warnings) {
            if !file
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("pic"))
            {
                continue;
            }
            if let Some(stem) = file.file_stem().and_then(|s| s.to_str()) {
                result.push((format!("{name}/{stem}"), file));
            } else {
                warnings.push(format!("{}: invalid picture name", file.display()));
            }
        }
    }
    result
}

/// Scan all DataNN/pic folders, retaining individual parse errors as warnings.
pub fn build(root: &Path, tags: &BTreeMap<String, String>) -> PictureIndex {
    let mut out = PictureIndex::default();
    for (name, file) in picture_files(root, &mut out.warnings) {
        let parsed = fs::read(&file)
            .map_err(|e| e.to_string())
            .and_then(|bytes| decode_picture_text(&bytes).map_err(|e| e.to_string()))
            .and_then(|text| parse_picture(&text).map_err(|e| e.to_string()));
        match parsed {
            Ok(pic) => {
                let dtx_path = file.with_extension("dtx");
                let dtx = match fs::read(&dtx_path) {
                    Ok(bytes) => match snet_protocol::picture::parse_dtx(&bytes) {
                        Ok(records) => records,
                        Err(e) => {
                            out.warnings.push(format!("{}: {e}", dtx_path.display()));
                            Default::default()
                        }
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
                    Err(e) => {
                        out.warnings.push(format!("{}: {e}", dtx_path.display()));
                        Default::default()
                    }
                };
                for (i, obj) in pic.roots.iter().enumerate() {
                    walk(obj, &name, i.to_string(), tags, &mut out);
                    audit_group(obj, &name, &i.to_string(), tags, &dtx, &mut out);
                }
            }
            Err(e) => out.warnings.push(format!("{}: {e}", file.display())),
        }
    }
    out
}
/// Add position markers to an existing SVG; references without finite coordinates are skipped.
pub fn annotate_svg(svg: &str, refs: &[&PictureRef]) -> Option<String> {
    let end = svg.rfind("</svg>")?;
    let mut overlay = String::from("<g fill=\"none\" stroke=\"#ff3030\" stroke-width=\"3\">");
    for r in refs {
        if let (Some(x), Some(y)) = (r.x, r.y) {
            if x.is_finite() && y.is_finite() {
                overlay.push_str(&format!("<circle cx=\"{x}\" cy=\"{y}\" r=\"9\"/>"));
            }
        }
    }
    overlay.push_str("</g>");
    Some(format!("{}{}{}", &svg[..end], overlay, &svg[end..]))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn svg_marker() {
        let r = PictureRef {
            tag: "T".into(),
            picture: "P".into(),
            object_path: "0".into(),
            object_id: None,
            kind: 1,
            x: Some(12.0),
            y: Some(13.0),
            source: "link".into(),
            expression: "T.AV".into(),
            popups: vec![],
        };
        assert!(annotate_svg("<svg></svg>", &[&r])
            .unwrap()
            .contains("cx=\"12\" cy=\"13\""));
        assert!(annotate_svg("bad", &[]).is_none());
    }
    #[test]
    fn mismatched_mode_is_reviewed() {
        use snet_protocol::picture::PictureProp;
        let tags = BTreeMap::from([
            ("PUMP".into(), String::new()),
            ("VALVE_AM".into(), String::new()),
        ]);
        let object = PictureObject {
            props: vec![PictureProp {
                links: vec![vec!["PUMP.AV".into()], vec!["VALVE_AM.AV".into()]],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut out = PictureIndex::default();
        walk(&object, "P", "0".into(), &tags, &mut out);
        assert_eq!(out.issues.len(), 1);
        assert_eq!(out.issues[0].severity, "review");
    }
    #[test]
    fn group_audit_checks_bar_popup_and_unit() {
        use snet_protocol::picture::PictureProp;
        let prop = |id, value: &str, link: Option<&str>| PictureProp {
            class: 7,
            id,
            fields: vec![value.into()],
            links: link
                .map(|s| vec![vec!["5".into(), s.into()]])
                .unwrap_or_default(),
        };
        let value = PictureObject {
            props: vec![prop(192, "42", None)],
            ..Default::default()
        };
        let bar = PictureObject {
            props: vec![prop(24, "50", Some("LI02.AV"))],
            ..Default::default()
        };
        let event = "<E>\n3\n1\n0\n0\n<As>\n<A>\n20\n2\n1\n\"x\"\n\"\"\n\"\"\n\"\"\n\"\"\n1\n4\n\"S02LV02\"\n0\n2\n</A>\n</As>\n</E>";
        let button = PictureObject {
            events: event.lines().map(str::to_owned).collect(),
            ..Default::default()
        };
        let group = PictureObject {
            kind: 100,
            children: vec![value, bar, button],
            ..Default::default()
        };
        let mut record = vec![0; 208];
        record[8..9].copy_from_slice(b"%");
        record[112..116].copy_from_slice(b"LV01");
        let dtx = std::collections::HashMap::from([(42, record)]);
        let tags = BTreeMap::from([("LV01".into(), "bar".into()), ("LI02".into(), "%".into())]);
        let mut out = PictureIndex::default();
        audit_group(&group, "P", "0", &tags, &dtx, &mut out);
        assert_eq!(out.issues.len(), 3, "{:?}", out.issues);
        assert!(out.issues.iter().all(|i| i.severity == "review"));
    }
    #[test]
    fn token_boundaries() {
        let tags = BTreeMap::from([("PUMP".into(), String::new())]);
        assert_eq!(matching_tags("a + pump.AV", &tags).len(), 1);
        assert!(matching_tags("PUMP_2.AV", &tags).is_empty());
        let tags = BTreeMap::from([
            ("LV-01".into(), String::new()),
            ("LV".into(), String::new()),
            ("PV".into(), String::new()),
        ]);
        assert_eq!(matching_tags("lv-01.AV", &tags), vec!["LV-01"]);
        assert_eq!(matching_tags("LV-PV", &tags), vec!["LV", "PV"]);
    }
    #[test]
    fn nested_objects_and_events() {
        let tags = BTreeMap::from([("PUMP".to_string(), String::new())]);
        let mut out = PictureIndex::default();
        let object = PictureObject {
            children: vec![PictureObject {
                events: vec!["PUMP.AV = 1".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        walk(&object, "test", "0".into(), &tags, &mut out);
        assert_eq!(out.refs.len(), 1);
        assert_eq!(out.refs[0].object_path, "0/0");
    }
}

/// Render a referenced picture and overlay reference markers.
pub fn marked(root: &Path, picture: &str, refs: &[&PictureRef]) -> Result<String, String> {
    if refs.is_empty() || refs.iter().any(|r| r.picture != picture) {
        return Err("picture must match the supplied references".into());
    }
    let (pic, dtx) = load_picture(root, picture)?;
    let svg = snet_protocol::picture::render_svg(&pic, &dtx, None, &Default::default());
    annotate_svg(&svg, refs).ok_or_else(|| "invalid SVG".into())
}

/// Load exactly one picture key in the same namespace as `pic find`.
pub type LoadedPicture = (
    snet_protocol::picture::Picture,
    std::collections::HashMap<u32, Vec<u8>>,
);

pub fn load_picture(root: &Path, picture: &str) -> Result<LoadedPicture, String> {
    let mut parts = picture.split('/');
    let station = parts.next().unwrap_or("");
    let name = parts.next().unwrap_or("");
    if parts.next().is_some()
        || !station.to_ascii_lowercase().starts_with("data")
        || !station.chars().all(|c| c.is_ascii_alphanumeric())
        || name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':'])
    {
        return Err("invalid picture name".into());
    }
    let dir = root.join(station).join("pic");
    load_file(&dir.join(format!("{name}.pic")))
}

pub(crate) fn load_file(path: &Path) -> Result<LoadedPicture, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let pic = parse_picture(&decode_picture_text(&bytes).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let dtx = match fs::read(path.with_extension("dtx")) {
        Ok(bytes) => snet_protocol::picture::parse_dtx(&bytes).map_err(|e| e.to_string())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e.to_string()),
    };
    Ok((pic, dtx))
}
