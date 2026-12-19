//! Operator-station picture project files next to the `.pic` files (`DataNN/pic/`), read-only:
//! `PicProject.cfg`, `PicGroup.cfg`, `Gallery/*/*.glr`, `*.wtx` and the small INI files.
//! Use `snet pic project` to inspect these files.

use anyhow::Result;
use serde::Serialize;

/// GBK bytes to text (the picture project files are GBK).
pub fn decode_gbk(bytes: &[u8]) -> String {
    encoding_rs::GBK.decode(bytes).0.into_owned()
}

/// `PicProject.cfg` (`CRPTUWN1` container, then text `<prj><prj_general>…`).
#[derive(Clone, Debug, Default, Serialize)]
pub struct PicProject {
    /// `<prj_general>` values in file order (strings unquoted). `[0]` is their count (52).
    pub general: Vec<String>,
    /// `general[6]`: the picture the runtime opens first (matches the first “打开画面”
    /// after every “启动画面运行系统” in the operation log of both sample projects).
    pub startup_picture: Option<String>,
    /// `general[7]`, a second picture name (画面A / 画面C); role unconfirmed.
    pub second_picture: Option<String>,
    /// `<prj_pic_order>`: main pictures in tab order.
    pub order: Vec<String>,
    /// `<prj_pic_user>` values.
    pub user: Vec<String>,
}

fn section<'a>(lines: &'a [&'a str], tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let Some(start) = lines.iter().position(|l| *l == open) else {
        return Vec::new();
    };
    lines[start + 1..]
        .iter()
        .take_while(|l| **l != close)
        .map(|l| l.trim().trim_matches('"').to_owned())
        .collect()
}

impl PicProject {
    /// `text` is the decrypted file.
    pub fn parse(text: &str) -> Self {
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let general = section(&lines, "prj_general");
        let order = section(&lines, "prj_pic_order");
        let named = |i: usize| general.get(i).filter(|v| !v.is_empty()).cloned();
        Self {
            startup_picture: named(6),
            second_picture: named(7),
            // First entry is the count.
            order: order.into_iter().skip(1).collect(),
            user: section(&lines, "prj_pic_user"),
            general,
        }
    }
}

/// One picture line of `PicGroup.cfg`: `name=id␁kind␁␁a␁b␁width␁height␁0␁serial␁0␁0`.
#[derive(Clone, Debug, Serialize)]
pub struct PicEntry {
    pub name: String,
    /// The picture's instance id (`7:192` of its root object).
    pub id: Option<u32>,
    /// 0 = main picture, 1 = popup.
    pub kind: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub serial: Option<u32>,
    /// All `␁`-separated fields after `=`, as stored.
    pub fields: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PicGroup {
    /// `[Root*0]` → ("Root", 0).
    pub name: String,
    pub index: Option<u32>,
    pub pictures: Vec<PicEntry>,
}

/// `PicGroup.cfg` (`43 02` container, then GBK text).
pub fn parse_pic_groups(text: &str) -> Vec<PicGroup> {
    let mut groups: Vec<PicGroup> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(head) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let (name, index) = match head.rsplit_once('*') {
                Some((name, index)) => (name, index.parse().ok()),
                None => (head, None),
            };
            groups.push(PicGroup {
                name: name.to_owned(),
                index,
                pictures: Vec::new(),
            });
        } else if let Some((name, rest)) = line.split_once('=') {
            let fields: Vec<String> = rest.split('\u{1}').map(str::to_owned).collect();
            let num = |i: usize| fields.get(i).and_then(|f| f.trim().parse().ok());
            let entry = PicEntry {
                name: name.to_owned(),
                id: num(0),
                kind: num(1),
                width: num(5),
                height: num(6),
                serial: num(8),
                fields: fields.clone(),
            };
            match groups.last_mut() {
                Some(group) => group.pictures.push(entry),
                None => groups.push(PicGroup {
                    name: String::new(),
                    index: None,
                    pictures: vec![entry],
                }),
            }
        }
    }
    groups
}

/// A `.glr` gallery library: same object text as a `.pic`, after a `<sfz>` header.
#[derive(Clone, Debug, Serialize)]
pub struct GalleryItem {
    pub name: String,
    /// `7:198` group name inside the library.
    pub group: String,
    pub width: f64,
    pub height: f64,
    pub objects: usize,
}

pub fn gallery_items(text: &str) -> Result<Vec<GalleryItem>> {
    let picture = crate::picture::parse_picture(text)?;
    Ok(picture
        .roots
        .iter()
        .map(|root| {
            let mut count = 0;
            let mut stack = vec![root];
            while let Some(object) = stack.pop() {
                count += 1;
                stack.extend(object.children.iter());
            }
            GalleryItem {
                name: root
                    .value(191)
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_owned(),
                group: root
                    .value(198)
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_owned(),
                width: root.number(3).unwrap_or(0.0),
                height: root.number(4).unwrap_or(0.0),
                objects: count,
            }
        })
        .collect())
}

/// A `.wtx` window template: `pro1.07a` header; ASCII names found in it (button captions such
/// as `Switch` / `Back`, font names). An all-zero body means an empty template.
#[derive(Clone, Debug, Serialize)]
pub struct WindowTemplate {
    pub version: String,
    pub bytes: usize,
    pub empty: bool,
    pub names: Vec<String>,
}

pub fn parse_wtx(bytes: &[u8]) -> WindowTemplate {
    let header = &bytes[..bytes.len().min(16)];
    let end = header.iter().position(|&b| b == 0).unwrap_or(header.len());
    let body = &bytes[header.len()..];
    let mut names = Vec::new();
    let mut run = Vec::new();
    for &b in body.iter().chain(std::iter::once(&0)) {
        if b.is_ascii_alphabetic() || (b.is_ascii_alphanumeric() || b == b'_') && !run.is_empty() {
            run.push(b);
        } else {
            if run.len() >= 4 {
                let name = String::from_utf8_lossy(&run).into_owned();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            run.clear();
        }
    }
    WindowTemplate {
        version: String::from_utf8_lossy(&header[..end]).into_owned(),
        bytes: bytes.len(),
        empty: body.iter().all(|&b| b == 0),
        names,
    }
}

/// `key=value` lines of a small INI file, with their section (`keyboard.cfg` …).
pub fn ini_entries(text: &str) -> Vec<(String, String, String)> {
    let mut section = String::new();
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_owned();
        } else if let Some((key, value)) = line.split_once('=') {
            out.push((
                section.clone(),
                key.trim().to_owned(),
                value.trim().to_owned(),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pic_project_and_groups() {
        let project = PicProject::parse(
            "<prj>\n<prj_general>\n52   \n3274\n\"20080822\"\n\"OS\"\n\"\"\n\"\"\n\"画面B\"\n\"画面A\"\n100\n</prj_general>\n\
             <prj_pic_order>\n2    \n\"画面A\"\n\"画面B\"\n</prj_pic_order>\n<prj_pic_user>\n0    \n</prj_pic_user>\n</prj>\n",
        );
        assert_eq!(project.startup_picture.as_deref(), Some("画面B"));
        assert_eq!(project.second_picture.as_deref(), Some("画面A"));
        assert_eq!(project.order, vec!["画面A", "画面B"]);

        let groups = parse_pic_groups(
            "[Root*0]\r\n画面A=1880669037\u{1}0\u{1}\u{1}0\u{1}0\u{1}1920\u{1}1080\u{1}0\u{1}263\u{1}0\u{1}0\r\n\
             [PRG001*4]\r\nS01TAG0101=1880673342\u{1}1\u{1}\u{1}3\u{1}20\u{1}180\u{1}380\u{1}0\u{1}278\u{1}0\u{1}0\r\n",
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(
            (groups[1].name.as_str(), groups[1].index),
            ("PRG001", Some(4))
        );
        let popup = &groups[1].pictures[0];
        assert_eq!((popup.id, popup.kind), (Some(1880673342), Some(1)));
        assert_eq!(
            (popup.width, popup.height, popup.serial),
            (Some(180), Some(380), Some(278))
        );
    }

    #[test]
    fn reads_wtx_and_ini() {
        let mut wtx = b"pro1.07a".to_vec();
        wtx.resize(16, 0);
        wtx.extend_from_slice(b"\0\0Switch\0\0\x07Back\0SimSong\0");
        let template = parse_wtx(&wtx);
        assert_eq!(template.version, "pro1.07a");
        assert!(!template.empty);
        assert_eq!(template.names, vec!["Switch", "Back", "SimSong"]);
        assert!(
            parse_wtx(
                &[b'p'; 16]
                    .iter()
                    .copied()
                    .chain([0; 80])
                    .collect::<Vec<_>>()
            )
            .empty
        );
        assert_eq!(
            ini_entries("[Disable]\r\nalt_f4=0\r\n"),
            vec![("Disable".into(), "alt_f4".into(), "0".into())]
        );
    }
}
