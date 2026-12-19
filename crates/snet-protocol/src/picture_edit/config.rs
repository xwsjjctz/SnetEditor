//! Writers for the picture project index files: `PicGroup.cfg`, `PicProject.cfg` and the
//! `.dtx` widget records.
//!
//! * `PicGroup.cfg`: INI text with CRLF line ends. Section `[Name*gid]` lists the pictures of a
//!   group, one `name=id␁kind␁str␁x␁y␁w␁h␁0␁serial␁0␁0` line each (`␁` = 0x01); after all
//!   picture sections come the tree sections `[<Name*gid>]` listing child groups as
//!   `childgid=ChildName␁`.
//! * `PicProject.cfg`: `<prj>` text, count lines padded to five columns.
//! * `.dtx`: `[instance id u32][length u32][struct]` records, no file header.

use crate::error::{Error, Result};
use crate::picture_edit::serialize::encode_text;
use encoding_rs::GB18030;

/// Field separator inside a `PicGroup.cfg` picture line.
pub const FIELD_SEP: char = '\u{1}';

// ---------------------------------------------------------------------------------------
// PicGroup.cfg
// ---------------------------------------------------------------------------------------

/// One picture line of a group section.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupItem {
    pub name: String,
    /// Fields after `=`, split at `␁`, exactly as stored.
    pub fields: Vec<String>,
}

impl GroupItem {
    /// Build a line the way the editor does (item field order, see module docs).
    pub fn new(
        name: &str,
        id: u32,
        kind: u32,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        serial: u32,
    ) -> Self {
        let g = crate::picture_edit::fmt_g;
        Self {
            name: name.to_owned(),
            fields: vec![
                id.to_string(),
                kind.to_string(),
                String::new(),
                g(x),
                g(y),
                g(width),
                g(height),
                "0".into(),
                serial.to_string(),
                "0".into(),
                "0".into(),
            ],
        }
    }

    fn number(&self, at: usize) -> Option<u32> {
        self.fields.get(at).and_then(|f| f.trim().parse().ok())
    }

    /// Instance id of the picture's root object (`7:192`).
    pub fn id(&self) -> Option<u32> {
        self.number(0)
    }
    /// 0 main picture, 1 popup.
    pub fn kind(&self) -> Option<u32> {
        self.number(1)
    }
    /// Running serial number (16-bit).
    pub fn serial(&self) -> Option<u32> {
        self.number(8)
    }
    pub fn set_id(&mut self, id: u32) {
        if let Some(f) = self.fields.get_mut(0) {
            *f = id.to_string();
        }
    }
}

/// A `[Name*gid]` section.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupSection {
    pub name: String,
    pub gid: u32,
    pub items: Vec<GroupItem>,
}

/// A `[<Name*gid>]` tree section: the child groups of a group.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupTree {
    pub name: String,
    pub gid: u32,
    /// `(child gid, child name)`.
    pub children: Vec<(u32, String)>,
}

/// `PicGroup.cfg`.
#[derive(Clone, Debug, PartialEq)]
pub struct PicGroupFile {
    pub sections: Vec<GroupSection>,
    pub tree: Vec<GroupTree>,
}

fn split_head(head: &str) -> Option<(String, u32)> {
    let (name, gid) = head.rsplit_once('*')?;
    Some((name.to_owned(), gid.parse().ok()?))
}

impl PicGroupFile {
    /// Parse the decrypted bytes (GBK, CRLF).
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (text, _, _) = GB18030.decode(bytes);
        let mut sections: Vec<GroupSection> = Vec::new();
        let mut tree: Vec<GroupTree> = Vec::new();
        let mut in_tree = false;
        for line in text.split("\r\n") {
            if line.is_empty() {
                continue;
            }
            if let Some(head) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                if let Some(inner) = head.strip_prefix('<').and_then(|h| h.strip_suffix('>')) {
                    let (name, gid) = split_head(inner).ok_or_else(|| {
                        Error::InvalidArgument(format!("bad group tree section {line}"))
                    })?;
                    tree.push(GroupTree {
                        name,
                        gid,
                        children: Vec::new(),
                    });
                    in_tree = true;
                } else {
                    let (name, gid) = split_head(head).ok_or_else(|| {
                        Error::InvalidArgument(format!("bad group section {line}"))
                    })?;
                    sections.push(GroupSection {
                        name,
                        gid,
                        items: Vec::new(),
                    });
                    in_tree = false;
                }
            } else if let Some((name, rest)) = line.split_once('=') {
                if in_tree {
                    let tree = tree.last_mut().ok_or_else(|| {
                        Error::InvalidArgument("tree entry before a tree section".into())
                    })?;
                    let gid = name
                        .parse()
                        .map_err(|_| Error::InvalidArgument(format!("bad child gid in {line}")))?;
                    tree.children
                        .push((gid, rest.trim_end_matches(FIELD_SEP).to_owned()));
                } else {
                    let section = sections.last_mut().ok_or_else(|| {
                        Error::InvalidArgument("picture line before a group section".into())
                    })?;
                    section.items.push(GroupItem {
                        name: name.to_owned(),
                        fields: rest.split(FIELD_SEP).map(str::to_owned).collect(),
                    });
                }
            } else {
                return Err(Error::InvalidArgument(format!(
                    "unrecognised PicGroup.cfg line {line:?}"
                )));
            }
        }
        Ok(Self { sections, tree })
    }

    /// Text form (CRLF line ends).
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for section in &self.sections {
            out.push_str(&format!("[{}*{}]\r\n", section.name, section.gid));
            for item in &section.items {
                out.push_str(&item.name);
                out.push('=');
                out.push_str(&item.fields.join(&FIELD_SEP.to_string()));
                out.push_str("\r\n");
            }
        }
        for tree in &self.tree {
            out.push_str(&format!("[<{}*{}>]\r\n", tree.name, tree.gid));
            for (gid, name) in &tree.children {
                out.push_str(&format!("{gid}={name}{FIELD_SEP}\r\n"));
            }
        }
        out
    }

    /// GBK bytes of [`PicGroupFile::to_text`]. Panics only if a name is not GBK-encodable;
    /// use [`PicGroupFile::try_to_bytes`] for edited data.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.try_to_bytes().expect("GBK encodable group file")
    }

    pub fn try_to_bytes(&self) -> Result<Vec<u8>> {
        encode_text(&self.to_text())
    }

    /// Every picture item with its section index.
    pub fn pictures(&self) -> impl Iterator<Item = (&GroupSection, &GroupItem)> {
        self.sections
            .iter()
            .flat_map(|section| section.items.iter().map(move |item| (section, item)))
    }

    /// Largest picture id in the file (the new GUID base).
    pub fn max_picture_id(&self) -> u32 {
        self.pictures()
            .filter_map(|(_, item)| item.id())
            .max()
            .unwrap_or(0)
    }

    /// Largest serial in the file (base of the next serial).
    pub fn max_serial(&self) -> u32 {
        self.pictures()
            .filter_map(|(_, item)| item.serial())
            .max()
            .unwrap_or(0)
    }

    /// Largest group id.
    pub fn max_gid(&self) -> u32 {
        self.sections.iter().map(|s| s.gid).max().unwrap_or(0)
    }

    pub fn find_picture(&self, name: &str) -> Option<(&GroupSection, &GroupItem)> {
        self.pictures().find(|(_, item)| item.name == name)
    }

    pub fn section(&self, name: &str) -> Option<&GroupSection> {
        self.sections.iter().find(|s| s.name == name)
    }
}

// ---------------------------------------------------------------------------------------
// PicProject.cfg
// ---------------------------------------------------------------------------------------

/// `PicProject.cfg`: kept as lines so unknown settings survive untouched.
#[derive(Clone, Debug, PartialEq)]
pub struct PicProjectFile {
    /// `<prj_general>` value lines after the count line (strings keep their quotes).
    pub general: Vec<String>,
    /// `<prj_pic_order>` picture names (quotes removed).
    pub order: Vec<String>,
    /// `<prj_pic_user>` lines after the count line.
    pub user: Vec<String>,
}

/// Count lines in this file are padded to five columns (`"52   "`, `"2    "`).
const PROJECT_COUNT_WIDTH: usize = 5;

impl PicProjectFile {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (text, _, _) = GB18030.decode(bytes);
        let lines: Vec<&str> = text.split('\n').collect();
        let section = |tag: &str| -> Result<Vec<String>> {
            let open = format!("<{tag}>");
            let close = format!("</{tag}>");
            let start = lines
                .iter()
                .position(|l| *l == open)
                .ok_or_else(|| Error::InvalidArgument(format!("PicProject.cfg lacks <{tag}>")))?;
            let end = lines[start..]
                .iter()
                .position(|l| *l == close)
                .ok_or_else(|| Error::InvalidArgument(format!("PicProject.cfg lacks </{tag}>")))?
                + start;
            // Skip the count line.
            let values = lines.get(start + 2..end).ok_or_else(|| {
                Error::InvalidArgument(format!("PicProject.cfg lacks a count in <{tag}>"))
            })?;
            Ok(values.iter().map(|l| (*l).to_owned()).collect())
        };
        Ok(Self {
            general: section("prj_general")?,
            order: section("prj_pic_order")?
                .into_iter()
                .map(|l| l.trim_matches('"').to_owned())
                .collect(),
            user: section("prj_pic_user")?,
        })
    }

    /// Startup picture (value 6 of the section counting the count line as 0; empty = none).
    pub fn startup_picture(&self) -> Option<String> {
        self.general
            .get(5)
            .map(|v| v.trim_matches('"').to_owned())
            .filter(|v| !v.is_empty())
    }

    /// Second picture name (value 7); role unconfirmed.
    pub fn second_picture(&self) -> Option<String> {
        self.general
            .get(6)
            .map(|v| v.trim_matches('"').to_owned())
            .filter(|v| !v.is_empty())
    }

    /// Replace the startup picture name.
    pub fn set_startup_picture(&mut self, name: &str) {
        if let Some(v) = self.general.get_mut(5) {
            *v = format!("\"{name}\"");
        }
    }

    pub fn to_text(&self) -> String {
        let count = |n: usize| format!("{n:<PROJECT_COUNT_WIDTH$}");
        let mut out = String::from("<prj>\n<prj_general>\n");
        out.push_str(&count(self.general.len()));
        out.push('\n');
        for line in &self.general {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("</prj_general>\n<prj_pic_order>\n");
        out.push_str(&count(self.order.len()));
        out.push('\n');
        for name in &self.order {
            out.push_str(&format!("\"{name}\"\n"));
        }
        out.push_str("</prj_pic_order>\n<prj_pic_user>\n");
        out.push_str(&count(self.user.len()));
        out.push('\n');
        for line in &self.user {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("</prj_pic_user>\n</prj>\n");
        out
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        encode_text(&self.to_text()).expect("GBK encodable project file")
    }
}

// ---------------------------------------------------------------------------------------
// .dtx
// ---------------------------------------------------------------------------------------

/// One `.dtx` record: the widget's instance id (`7:192`) and its struct bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DtxRecord {
    pub id: u32,
    pub body: Vec<u8>,
}

/// A `.dtx` file as an ordered record list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DtxFile {
    pub records: Vec<DtxRecord>,
}

impl DtxFile {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut records = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            if at + 8 > bytes.len() {
                return Err(Error::InvalidArgument(format!(
                    ".dtx truncated header at {at}"
                )));
            }
            let id = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
            let len =
                u32::from_le_bytes(bytes[at + 4..at + 8].try_into().expect("4 bytes")) as usize;
            let end = at + 8 + len;
            if end > bytes.len() {
                return Err(Error::InvalidArgument(format!(
                    ".dtx record {id} at {at} overruns the file"
                )));
            }
            records.push(DtxRecord {
                id,
                body: bytes[at + 8..end].to_vec(),
            });
            at = end;
        }
        Ok(Self { records })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for record in &self.records {
            out.extend_from_slice(&record.id.to_le_bytes());
            out.extend_from_slice(&(record.body.len() as u32).to_le_bytes());
            out.extend_from_slice(&record.body);
        }
        out
    }

    pub fn get(&self, id: u32) -> Option<&DtxRecord> {
        self.records.iter().find(|r| r.id == id)
    }

    /// Remove every record of `id`; returns how many went.
    pub fn remove(&mut self, id: u32) -> usize {
        let before = self.records.len();
        self.records.retain(|r| r.id != id);
        before - self.records.len()
    }
}
