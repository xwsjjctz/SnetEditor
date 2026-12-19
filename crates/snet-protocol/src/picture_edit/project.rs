//! Project-level picture operations: create, delete, rename, copy, move pictures, edit the
//! group tree, and write the result into a **separate output directory** (never in place).
//!
//! The operations follow what the vendor editor does on save (new picture, delete, rename,
//! project save, group tree); see local notes. **None of it has been
//! compared with a vendor save yet** - every call returns an [`EditReport`] with `verified =
//! false` and the warnings that apply.
//!
//! Files of one picture: `<name>.pic` (BlackBox container), `.dtx` (special-widget records),
//! `.wtx` (window template), `.atx` and `.ppw` (not seen in the local projects; carried along
//! unchanged on rename and deleted with the picture).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use crate::{
    blackbox::{decode_project_file, reencode_project_file_resized},
    error::{Error, Result},
    picture::{decode_picture_text, Picture, PictureObject},
    picture_edit::{
        config::{DtxFile, GroupItem, PicGroupFile, PicProjectFile},
        ops::{
            canvas_id, colorref, find_path, object_at_mut, referenced_pictures,
            rename_picture_references, set_prop, EditReport, IdAlloc, PropValue,
        },
        serialize::PicDocument,
        widgets::prune_orphan_records,
    },
};

/// Extensions that belong to one picture (the vendor editor deletes exactly these).
pub const PICTURE_EXTENSIONS: [&str; 5] = ["pic", "atx", "dtx", "ppw", "wtx"];

/// Characters a picture name must not contain.
pub const INVALID_NAME_CHARS: &str = "/\\:*?\"<>|";

/// Longest picture name (lengths of 0x41 and more are refused).
pub const MAX_NAME_LEN: usize = 64;

/// Main (replace-style) or popup picture (`9:10003`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PictureKind {
    Main,
    Popup,
}

impl PictureKind {
    fn mode(self) -> u32 {
        match self {
            PictureKind::Main => 0,
            PictureKind::Popup => 1,
        }
    }
}

/// Parameters of [`PictureProject::new_picture`] (the "新建画面向导" fields).
#[derive(Clone, Debug)]
pub struct NewPicture {
    pub name: String,
    pub kind: PictureKind,
    /// Name of the group the picture goes into (`Root` for the top level).
    pub group: String,
    pub width: f64,
    pub height: f64,
    /// Window position; `None` = the editor default (main 0,0 / popup 3,20).
    pub position: Option<(f64, f64)>,
    /// Canvas (background) colour as COLORREF; default `0xC0C0C0`.
    pub background: i64,
    pub comment: String,
}

impl NewPicture {
    pub fn popup(name: &str, group: &str, width: f64, height: f64) -> Self {
        Self {
            name: name.to_owned(),
            kind: PictureKind::Popup,
            group: group.to_owned(),
            width,
            height,
            position: None,
            // Windows "silver" (0xC0C0C0), the editor's default popup background.
            background: colorref(0xC0, 0xC0, 0xC0),
            comment: String::new(),
        }
    }
    pub fn main(name: &str, width: f64, height: f64) -> Self {
        Self {
            kind: PictureKind::Main,
            group: "Root".to_owned(),
            ..Self::popup(name, "Root", width, height)
        }
    }
}

/// One loaded (or new) picture with its side files.
#[derive(Clone, Debug)]
pub struct Slot {
    pub doc: PicDocument,
    pub dtx: DtxFile,
    /// `.dtx` existed on disk when loaded (an emptied one is then deleted on save).
    had_dtx: bool,
    pub wtx: Option<Vec<u8>>,
    /// Extra files carried along on rename (`.atx`, `.ppw`): extension -> bytes.
    extra: BTreeMap<String, Vec<u8>>,
    /// BlackBox container whose keys the saved `.pic` reuses.
    template: Vec<u8>,
    dirty: bool,
    /// File base name on disk (`None` for a picture that does not exist there yet).
    disk_name: Option<String>,
}

/// What [`PictureProject::save_to`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SaveSummary {
    pub written: Vec<PathBuf>,
    /// Files of the source project that the vendor editor would have removed (not copied).
    pub deleted_files: Vec<String>,
    pub copied_unchanged: usize,
}

/// A `Data63/pic` directory opened for editing in memory.
#[derive(Debug)]
pub struct PictureProject {
    source: PathBuf,
    groups: PicGroupFile,
    project: PicProjectFile,
    groups_template: Vec<u8>,
    project_template: Vec<u8>,
    slots: BTreeMap<String, Slot>,
    /// Picture names whose files go away.
    removed: BTreeSet<String>,
    alloc: IdAlloc,
    next_serial: u32,
    groups_dirty: bool,
    project_dirty: bool,
}

fn read_container(path: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
    let bytes = fs::read(path)?;
    let plain = decode_project_file(&bytes)?;
    Ok((bytes, plain))
}

fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::InvalidArgument("picture name is empty".into()));
    }
    if name.chars().any(|c| INVALID_NAME_CHARS.contains(c)) {
        return Err(Error::InvalidArgument(format!(
            "picture name {name:?} contains one of {INVALID_NAME_CHARS}"
        )));
    }
    // The editor counts the GBK bytes of the name (a CString); the file name uses the same bytes.
    let bytes = crate::picture_edit::serialize::encode_text(name)?.len();
    if bytes > MAX_NAME_LEN {
        return Err(Error::InvalidArgument(format!(
            "picture name is {bytes} GBK bytes; the editor refuses more than {MAX_NAME_LEN}"
        )));
    }
    Ok(())
}

impl PictureProject {
    /// Open `<project>/Data63/pic` (read only; nothing is written until [`Self::save_to`]).
    pub fn open(source: impl AsRef<Path>) -> Result<Self> {
        let source = source.as_ref().to_path_buf();
        let (groups_template, plain) = read_container(&source.join("PicGroup.cfg"))?;
        let groups = PicGroupFile::parse(&plain)?;
        let (project_template, plain) = read_container(&source.join("PicProject.cfg"))?;
        let project = PicProjectFile::parse(&plain)?;
        let alloc = IdAlloc::new(groups.max_picture_id());
        let next_serial = groups.max_serial() + 1;
        Ok(Self {
            source,
            groups,
            project,
            groups_template,
            project_template,
            slots: BTreeMap::new(),
            removed: BTreeSet::new(),
            alloc,
            next_serial,
            groups_dirty: false,
            project_dirty: false,
        })
    }

    pub fn groups(&self) -> &PicGroupFile {
        &self.groups
    }
    pub fn project_settings(&self) -> &PicProjectFile {
        &self.project
    }
    pub fn id_alloc(&self) -> &IdAlloc {
        &self.alloc
    }

    /// Names of all pictures in group order.
    pub fn picture_names(&self) -> Vec<String> {
        self.groups
            .pictures()
            .map(|(_, item)| item.name.clone())
            .collect()
    }

    fn file(&self, base: &str, ext: &str) -> PathBuf {
        self.source.join(format!("{base}.{ext}"))
    }

    fn load_slot(&self, name: &str) -> Result<Slot> {
        let pic = self.file(name, "pic");
        let bytes = fs::read(&pic)
            .map_err(|e| Error::InvalidArgument(format!("cannot read {}: {e}", pic.display())))?;
        let text = decode_picture_text(&bytes)?;
        let doc = PicDocument::parse(&text)?;
        let dtx_path = self.file(name, "dtx");
        let (dtx, had_dtx) = match fs::read(&dtx_path) {
            Ok(b) => (DtxFile::parse(&b)?, true),
            Err(_) => (DtxFile::default(), false),
        };
        let wtx = fs::read(self.file(name, "wtx")).ok();
        let mut extra = BTreeMap::new();
        for ext in ["atx", "ppw"] {
            if let Ok(b) = fs::read(self.file(name, ext)) {
                extra.insert(ext.to_owned(), b);
            }
        }
        Ok(Slot {
            doc,
            dtx,
            had_dtx,
            wtx,
            extra,
            template: bytes,
            dirty: false,
            disk_name: Some(name.to_owned()),
        })
    }

    /// Load a picture (once) and borrow it.
    pub fn picture(&mut self, name: &str) -> Result<&Slot> {
        self.ensure_loaded(name)?;
        Ok(&self.slots[name])
    }

    fn ensure_loaded(&mut self, name: &str) -> Result<()> {
        if self.removed.contains(name) {
            return Err(Error::InvalidArgument(format!(
                "picture {name} was deleted in this session"
            )));
        }
        if !self.slots.contains_key(name) {
            if self.groups.find_picture(name).is_none() {
                return Err(Error::InvalidArgument(format!("no picture named {name}")));
            }
            let slot = self.load_slot(name)?;
            self.alloc.observe_picture(&slot.doc.picture);
            self.slots.insert(name.to_owned(), slot);
        }
        Ok(())
    }

    /// Edit one picture with a closure; the picture is marked changed when it succeeds. The
    /// `.dtx` of the picture and the id allocator are passed in.
    pub fn edit<F>(&mut self, name: &str, f: F) -> Result<EditReport>
    where
        F: FnOnce(&mut PicDocument, &mut DtxFile, &mut IdAlloc) -> Result<EditReport>,
    {
        self.ensure_loaded(name)?;
        let slot = self.slots.get_mut(name).expect("loaded");
        let mut report = f(&mut slot.doc, &mut slot.dtx, &mut self.alloc)?;
        let orphans = prune_orphan_records(&slot.doc, &mut slot.dtx);
        if orphans > 0 {
            report.warn(format!("{orphans} orphan .dtx record(s) removed"));
        }
        slot.dirty = true;
        // Side-file presence follows the content, as the vendor save does.
        let kinds = Self::kinds_present(&slot.doc.picture);
        if !kinds.contains(&201) && slot.wtx.take().is_some() {
            report
                .warn("no window control (201) left: .wtx dropped, as the vendor save deletes it");
        }
        if kinds.contains(&201) && slot.wtx.is_none() {
            report.warn("picture holds window controls (201) but has no .wtx; the editor needs one (copy it from a picture that has the same control)");
        }
        if !kinds.contains(&200) && slot.extra.remove("atx").is_some() {
            report.warn("no ActiveX object (200) left: .atx dropped");
        }
        if kinds.contains(&104) && slot.dtx.records.is_empty() {
            report.warn("picture holds special widgets (104) but no .dtx records");
        }
        // The group line mirrors the picture's mode, position and size.
        let (x, y, w, h) = Self::root_geometry(&slot.doc.picture);
        if let Some(root) = slot.doc.picture.roots.first() {
            let id = root.instance_id();
            let kind = Self::root_mode(root);
            let item = self
                .groups
                .sections
                .iter_mut()
                .find_map(|s| s.items.iter_mut().find(|i| i.name == name));
            if let Some(item) = item {
                let mut changed = false;
                let want = [(3, x), (4, y), (5, w), (6, h)];
                for (at, value) in want {
                    if let Some(value) = value {
                        let text = crate::picture_edit::fmt_g(value);
                        if item.fields.get(at).map(String::as_str) != Some(text.as_str()) {
                            item.fields[at] = text;
                            changed = true;
                        }
                    }
                }
                if let Some(kind) = kind {
                    if item.fields.get(1).map(String::as_str) != Some(kind.to_string().as_str()) {
                        item.fields[1] = kind.to_string();
                        changed = true;
                    }
                }
                if let Some(id) = id {
                    if item.id() != Some(id) {
                        item.set_id(id);
                        changed = true;
                    }
                }
                if changed {
                    self.groups_dirty = true;
                    report.warn(
                        "PicGroup.cfg line refreshed from the picture root (position/size/mode/id)",
                    );
                }
            }
        }
        Ok(report)
    }

    /// Object kinds that occur anywhere in the picture.
    fn kinds_present(picture: &Picture) -> BTreeSet<u32> {
        fn walk(object: &PictureObject, kinds: &mut BTreeSet<u32>) {
            kinds.insert(object.kind);
            for child in &object.children {
                walk(child, kinds);
            }
        }
        let mut kinds = BTreeSet::new();
        for root in &picture.roots {
            walk(root, &mut kinds);
        }
        kinds
    }

    fn root_geometry(picture: &Picture) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
        match picture.roots.first() {
            Some(root) => (
                root.number(1),
                root.number(2),
                root.number(3),
                root.number(4),
            ),
            None => (None, None, None, None),
        }
    }

    /// `9:10003` (picture mode) of a root: 1 popup, absent/0 main.
    fn root_mode(root: &PictureObject) -> Option<u32> {
        let value = root
            .props
            .iter()
            .find(|p| p.id == 10003)
            .and_then(|p| p.fields.last())
            .and_then(|v| v.trim().parse::<u32>().ok());
        Some(value.unwrap_or(0))
    }

    // -----------------------------------------------------------------------------------
    // Pictures
    // -----------------------------------------------------------------------------------

    fn any_template(&mut self) -> Result<Vec<u8>> {
        if let Some(slot) = self.slots.values().next() {
            return Ok(slot.template.clone());
        }
        let name = self
            .groups
            .pictures()
            .map(|(_, i)| i.name.clone())
            .find(|n| self.file(n, "pic").exists())
            .ok_or_else(|| {
                Error::InvalidArgument("project has no .pic to reuse keys from".into())
            })?;
        Ok(fs::read(self.file(&name, "pic"))?)
    }

    /// Create an empty picture (root `1001` + canvas `101`) and register it in a group.
    ///
    /// Recipe (as the vendor editor does it): create the root object,
    /// then the canvas with the next id (canvas `7:194` = root id); the wizard sets
    /// mode, size, name, comment; the canvas gets the background colour; then the
    /// group line is appended with the next serial.
    pub fn new_picture(&mut self, spec: &NewPicture) -> Result<(u32, EditReport)> {
        validate_name(&spec.name)?;
        if self.groups.find_picture(&spec.name).is_some() || self.slots.contains_key(&spec.name) {
            return Err(Error::InvalidArgument(format!(
                "picture {} already exists",
                spec.name
            )));
        }
        if self.file(&spec.name, "pic").exists() && !self.removed.contains(&spec.name) {
            return Err(Error::InvalidArgument(format!(
                "{}.pic already exists in the project folder (not listed in PicGroup.cfg)",
                spec.name
            )));
        }
        let gid = self
            .groups
            .group_by_name(&spec.group)
            .map(|g| g.gid)
            .ok_or_else(|| Error::InvalidArgument(format!("no group named {}", spec.group)))?;
        let template = self.any_template()?;
        let mut report = EditReport::default();

        let root_id = self.alloc.alloc();
        let canvas = self.alloc.alloc();
        let int = |v: u32| PropValue::Int(i64::from(v));
        let mut root = PictureObject {
            kind: 1001,
            ..PictureObject::default()
        };
        if let Some((x, y)) = spec.position {
            set_prop(&mut root, 1, PropValue::Float(x), None)?;
            set_prop(&mut root, 2, PropValue::Float(y), None)?;
        }
        set_prop(&mut root, 3, PropValue::Float(spec.width), None)?;
        set_prop(&mut root, 4, PropValue::Float(spec.height), None)?;
        set_prop(&mut root, 191, PropValue::Text(spec.name.clone()), None)?;
        set_prop(&mut root, 192, int(root_id), None)?;
        if !spec.comment.is_empty() {
            set_prop(&mut root, 193, PropValue::Text(spec.comment.clone()), None)?;
        }
        // 9:10002 (picture opened: the editor saves pictures while open) and 9:10003 (mode).
        let ext = |id: u32, valtype: &str, value: &str| crate::picture::PictureProp {
            class: 9,
            id,
            fields: ["17", valtype, "0", "11", "\"\"", "\"\"", "0", value]
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            links: Vec::new(),
        };
        root.props.push(ext(10002, "5", "1"));
        if spec.kind == PictureKind::Popup {
            root.props.push(ext(10003, "3", "1"));
        }
        let mut canvas_obj = PictureObject {
            kind: 101,
            ..PictureObject::default()
        };
        set_prop(&mut canvas_obj, 3, PropValue::Float(spec.width), None)?;
        set_prop(&mut canvas_obj, 4, PropValue::Float(spec.height), None)?;
        set_prop(&mut canvas_obj, 28, PropValue::Int(spec.background), None)?;
        set_prop(&mut canvas_obj, 134, PropValue::Int(0), None)?;
        set_prop(
            &mut canvas_obj,
            191,
            PropValue::Text(format!("canvas{canvas}")),
            None,
        )?;
        set_prop(&mut canvas_obj, 192, int(canvas), None)?;
        set_prop(&mut canvas_obj, 194, int(root_id), None)?;
        root.children.push(canvas_obj);

        let doc = PicDocument::new(Picture { roots: vec![root] });
        let (px, py) = spec.position.unwrap_or(match spec.kind {
            PictureKind::Main => (0.0, 0.0),
            PictureKind::Popup => (3.0, 20.0),
        });
        let item = GroupItem::new(
            &spec.name,
            root_id,
            spec.kind.mode(),
            px,
            py,
            spec.width,
            spec.height,
            self.next_serial,
        );
        self.next_serial += 1;
        self.groups.add_item(gid, item)?;
        self.groups_dirty = true;

        // The vendor save writes .wtx only for pictures that contain a
        // window control (kind 201), .dtx only with special widgets (104), .atx only with
        // ActiveX objects (200): an empty new picture has none of them.
        let wtx = None;
        self.slots.insert(
            spec.name.clone(),
            Slot {
                doc,
                dtx: DtxFile::default(),
                had_dtx: false,
                wtx,
                extra: BTreeMap::new(),
                template,
                dirty: true,
                disk_name: None,
            },
        );
        if spec.kind == PictureKind::Main {
            report.warn(
                "PicProject.cfg <prj_pic_order> was not touched; whether the editor appends a new main picture to it is unverified",
            );
        }
        report.warn("canvas/root property set copied from observed vendor pictures (popup form); main-picture form unverified");
        Ok((root_id, report))
    }

    /// Delete a picture: group line, files (all five extensions) and `PicProject.cfg`
    /// references. With `check_references` every other picture is scanned for actions that
    /// open it (loads the whole project).
    pub fn delete_picture(&mut self, name: &str, check_references: bool) -> Result<EditReport> {
        if self.groups.find_picture(name).is_none() {
            return Err(Error::InvalidArgument(format!("no picture named {name}")));
        }
        let mut report = EditReport::default();
        if check_references {
            for (picture, count) in self.references_to(name)? {
                if picture != name {
                    report.warn(format!(
                        "picture {picture} still has {count} action(s) that open/close {name}"
                    ));
                }
            }
        }
        self.groups.remove_item(name);
        self.groups_dirty = true;
        self.slots.remove(name);
        self.removed.insert(name.to_owned());
        self.forget_in_project_file(name, None, &mut report);
        Ok(report)
    }

    fn forget_in_project_file(&mut self, old: &str, new: Option<&str>, report: &mut EditReport) {
        let mut changed = false;
        match new {
            Some(new) => {
                for entry in &mut self.project.order {
                    if entry == old {
                        *entry = new.to_owned();
                        changed = true;
                    }
                }
                for at in [5usize, 6] {
                    if self.project.general.get(at).map(|v| v.trim_matches('"')) == Some(old) {
                        self.project.general[at] = format!("\"{new}\"");
                        changed = true;
                    }
                }
            }
            None => {
                let before = self.project.order.len();
                self.project.order.retain(|e| e != old);
                changed |= before != self.project.order.len();
                for at in [5usize, 6] {
                    if self.project.general.get(at).map(|v| v.trim_matches('"')) == Some(old) {
                        self.project.general[at] = "\"\"".to_owned();
                        changed = true;
                        report.warn(format!(
                            "{old} was the {} picture in PicProject.cfg; the field is now empty (set another one)",
                            if at == 5 { "startup" } else { "second" }
                        ));
                    }
                }
            }
        }
        if changed {
            self.project_dirty = true;
        }
    }

    /// Rename a picture: the five files, the group line, the root's `7:191` and (with
    /// `update_references`) every "open picture" action and `PicProject.cfg` mention.
    ///
    /// The editor renames while the picture is open and updates the in-memory name; the file
    /// keeps the old `7:191` until the picture is saved again - this function writes the new
    /// name straight into the file (the consistent state).
    pub fn rename_picture(
        &mut self,
        old: &str,
        new: &str,
        update_references: bool,
    ) -> Result<EditReport> {
        validate_name(new)?;
        if self.groups.find_picture(new).is_some() {
            return Err(Error::InvalidArgument(format!(
                "picture {new} already exists"
            )));
        }
        self.ensure_loaded(old)?;
        let mut report = EditReport::default();
        let mut references = 0;
        {
            let slot = self.slots.get_mut(old).expect("loaded");
            if let Some(root) = slot.doc.picture.roots.first_mut() {
                set_prop(root, 191, PropValue::Text(new.to_owned()), None)?;
            }
            slot.dirty = true;
        }
        self.groups.rename_item(old, new);
        self.groups_dirty = true;
        let mut slot = self.slots.remove(old).expect("loaded");
        // The old files are removed; from now on the picture lives under the new name.
        if slot.disk_name.take().is_some() {
            self.removed.insert(old.to_owned());
        }
        self.slots.insert(new.to_owned(), slot);
        if update_references {
            for name in self.picture_names() {
                if name == new {
                    continue;
                }
                self.ensure_loaded(&name)?;
                let slot = self.slots.get_mut(&name).expect("loaded");
                let changed = rename_picture_references(&mut slot.doc, old, new);
                if changed > 0 {
                    slot.dirty = true;
                    references += changed;
                }
            }
            let slot = self.slots.get_mut(new).expect("loaded");
            let own = rename_picture_references(&mut slot.doc, old, new);
            references += own;
            if references > 0 {
                report.warn(format!("{references} open/close-picture action(s) renamed"));
            }
        } else {
            report.warn("references (open-picture actions) were not updated");
        }
        self.forget_in_project_file(old, Some(new), &mut report);
        Ok(report)
    }

    /// Copy a picture to a new name (and group): the vendor "复制/粘贴画面". The copy gets a
    /// fresh root id and its own name; other object ids are kept (they only need to be unique
    /// inside one picture).
    pub fn copy_picture(
        &mut self,
        source: &str,
        new: &str,
        group: &str,
    ) -> Result<(u32, EditReport)> {
        validate_name(new)?;
        if self.groups.find_picture(new).is_some() {
            return Err(Error::InvalidArgument(format!(
                "picture {new} already exists"
            )));
        }
        let gid = self
            .groups
            .group_by_name(group)
            .map(|g| g.gid)
            .ok_or_else(|| Error::InvalidArgument(format!("no group named {group}")))?;
        self.ensure_loaded(source)?;
        let mut slot = self.slots[source].clone();
        let root_id = self.alloc.alloc();
        if let Some(root) = slot.doc.picture.roots.first_mut() {
            set_prop(root, 191, PropValue::Text(new.to_owned()), None)?;
            set_prop(root, 192, PropValue::Int(i64::from(root_id)), None)?;
        }
        slot.dirty = true;
        slot.disk_name = None;
        let src_item = self
            .groups
            .find_picture(source)
            .map(|(_, i)| i.clone())
            .ok_or_else(|| Error::InvalidArgument(format!("no picture named {source}")))?;
        let mut item = src_item;
        item.name = new.to_owned();
        item.set_id(root_id);
        if item.fields.len() > 8 {
            item.fields[8] = self.next_serial.to_string();
        }
        self.next_serial += 1;
        self.groups.add_item(gid, item)?;
        self.groups_dirty = true;
        self.slots.insert(new.to_owned(), slot);
        Ok((root_id, EditReport::default()))
    }

    /// Move a picture to another group (keeps id and serial).
    pub fn move_picture(&mut self, name: &str, group: &str) -> Result<EditReport> {
        let gid = self
            .groups
            .group_by_name(group)
            .map(|g| g.gid)
            .ok_or_else(|| Error::InvalidArgument(format!("no group named {group}")))?;
        let item = self
            .groups
            .remove_item(name)
            .ok_or_else(|| Error::InvalidArgument(format!("no picture named {name}")))?;
        self.groups.add_item(gid, item)?;
        self.groups_dirty = true;
        Ok(EditReport::default())
    }

    /// Set the picture the runtime opens first (`PicProject.cfg` value 6).
    pub fn set_startup_picture(&mut self, name: &str) -> Result<EditReport> {
        if self.groups.find_picture(name).is_none() {
            return Err(Error::InvalidArgument(format!("no picture named {name}")));
        }
        self.project.set_startup_picture(name);
        self.project_dirty = true;
        Ok(EditReport::default())
    }

    /// Replace the main-picture tab order (`<prj_pic_order>`). Every name must exist.
    pub fn set_picture_order(&mut self, names: &[&str]) -> Result<EditReport> {
        for name in names {
            if self.groups.find_picture(name).is_none() {
                return Err(Error::InvalidArgument(format!("no picture named {name}")));
            }
        }
        self.project.order = names.iter().map(|n| (*n).to_owned()).collect();
        self.project_dirty = true;
        Ok(EditReport::default())
    }

    /// Per picture: how many open/close-picture actions mention `name`. Loads every picture.
    pub fn references_to(&mut self, name: &str) -> Result<Vec<(String, usize)>> {
        let mut out = Vec::new();
        for picture in self.picture_names() {
            self.ensure_loaded(&picture)?;
            let slot = &self.slots[&picture];
            let count = referenced_pictures(&slot.doc.picture)
                .iter()
                .filter(|n| n.as_str() == name)
                .count();
            if count > 0 {
                out.push((picture, count));
            }
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------------------
    // Groups
    // -----------------------------------------------------------------------------------

    /// Add an empty group under `parent` (group name; `Root` for the top).
    pub fn add_group(&mut self, parent: &str, name: &str) -> Result<(u32, EditReport)> {
        let parent_gid = self
            .groups
            .group_by_name(parent)
            .map(|g| g.gid)
            .ok_or_else(|| Error::InvalidArgument(format!("no group named {parent}")))?;
        let gid = self.groups.add_group(parent_gid, name)?;
        self.groups_dirty = true;
        Ok((gid, EditReport::default()))
    }

    /// Delete a group with everything in it (`画面组中的画面也一同被删除`, help 2.1.3).
    pub fn delete_group(&mut self, name: &str) -> Result<EditReport> {
        let gid = self
            .groups
            .group_by_name(name)
            .map(|g| g.gid)
            .ok_or_else(|| Error::InvalidArgument(format!("no group named {name}")))?;
        let pictures = self.groups.remove_group(gid)?;
        self.groups_dirty = true;
        let mut report = EditReport::default();
        for picture in &pictures {
            self.slots.remove(picture);
            self.removed.insert(picture.clone());
            self.forget_in_project_file(picture, None, &mut report);
        }
        if !pictures.is_empty() {
            report.warn(format!(
                "{} picture(s) went with the group; open-picture actions elsewhere may now dangle",
                pictures.len()
            ));
        }
        Ok(report)
    }

    pub fn rename_group(&mut self, old: &str, new: &str) -> Result<EditReport> {
        let gid = self
            .groups
            .group_by_name(old)
            .map(|g| g.gid)
            .ok_or_else(|| Error::InvalidArgument(format!("no group named {old}")))?;
        if gid == 0 {
            return Err(Error::InvalidArgument(
                "the root group cannot be renamed".into(),
            ));
        }
        self.groups.rename_group(gid, new)?;
        self.groups_dirty = true;
        Ok(EditReport::default())
    }

    // -----------------------------------------------------------------------------------
    // Saving
    // -----------------------------------------------------------------------------------

    /// Write everything that changed into `out` (a new or empty directory, never the source).
    /// With `copy_unchanged` the rest of the source folder (gallery, untouched pictures,
    /// small config files) is copied too, minus the files of deleted/renamed pictures.
    pub fn save_to(&mut self, out: &Path, copy_unchanged: bool) -> Result<SaveSummary> {
        let src = fs::canonicalize(&self.source)?;
        fs::create_dir_all(out)?;
        let dst = fs::canonicalize(out)?;
        if dst == src || dst.starts_with(&src) || src.starts_with(&dst) {
            return Err(Error::InvalidArgument(
                "the output directory must be separate from the source directory".into(),
            ));
        }
        if fs::read_dir(out)?.next().is_some() {
            return Err(Error::InvalidArgument(
                "the output directory is not empty".into(),
            ));
        }
        let mut summary = SaveSummary::default();
        let mut written: BTreeSet<String> = BTreeSet::new();
        let mut write = |name: String, bytes: &[u8], summary: &mut SaveSummary| -> Result<()> {
            let path = out.join(&name);
            fs::write(&path, bytes)?;
            summary.written.push(path);
            written.insert(name);
            Ok(())
        };
        for (name, slot) in &self.slots {
            if !slot.dirty {
                continue;
            }
            let plain = slot.doc.to_bytes()?;
            let packed = reencode_project_file_resized(&slot.template, &plain)?;
            write(format!("{name}.pic"), &packed, &mut summary)?;
            if !slot.dtx.records.is_empty() {
                write(format!("{name}.dtx"), &slot.dtx.to_bytes(), &mut summary)?;
            }
            if let Some(wtx) = &slot.wtx {
                write(format!("{name}.wtx"), wtx, &mut summary)?;
            }
            for (ext, bytes) in &slot.extra {
                write(format!("{name}.{ext}"), bytes, &mut summary)?;
            }
        }
        if self.groups_dirty {
            let plain = self.groups.try_to_bytes()?;
            let packed = reencode_project_file_resized(&self.groups_template, &plain)?;
            write("PicGroup.cfg".to_owned(), &packed, &mut summary)?;
        }
        if self.project_dirty {
            let plain = self.project.to_bytes();
            let packed = reencode_project_file_resized(&self.project_template, &plain)?;
            // The editor writes PicProject.tmp and leaves it next to the .cfg.
            write("PicProject.cfg".to_owned(), &packed, &mut summary)?;
            write("PicProject.tmp".to_owned(), &packed, &mut summary)?;
        }
        // Files the editor would delete: five extensions of every removed base name.
        let mut gone: BTreeSet<String> = BTreeSet::new();
        for name in &self.removed {
            if self.slots.contains_key(name) {
                continue;
            }
            for ext in PICTURE_EXTENSIONS {
                let file = format!("{name}.{ext}");
                if self.source.join(&file).exists() && !written.contains(&file) {
                    gone.insert(file);
                }
            }
        }
        // A picture that lost its widgets loses the side file (the vendor save deletes it).
        for (name, slot) in &self.slots {
            if !slot.dirty {
                continue;
            }
            let on_disk = |ext: &str| self.source.join(format!("{name}.{ext}")).exists();
            if slot.dtx.records.is_empty() && (slot.had_dtx || on_disk("dtx")) && on_disk("dtx") {
                gone.insert(format!("{name}.dtx"));
            }
            if slot.wtx.is_none() && on_disk("wtx") {
                gone.insert(format!("{name}.wtx"));
            }
            if !slot.extra.contains_key("atx") && on_disk("atx") {
                gone.insert(format!("{name}.atx"));
            }
        }
        summary.deleted_files = gone.iter().cloned().collect();
        if copy_unchanged {
            summary.copied_unchanged = copy_tree(&self.source, out, &written, &gone)?;
        }
        Ok(summary)
    }

    /// The group/picture ids in the project (for reports).
    pub fn canvas_of(&mut self, name: &str) -> Result<Option<u32>> {
        self.ensure_loaded(name)?;
        Ok(canvas_id(&self.slots[name].doc.picture))
    }

    /// Object path helper for callers that want to poke at a picture directly.
    pub fn object_path(&mut self, name: &str, id: u32) -> Result<Option<Vec<usize>>> {
        self.ensure_loaded(name)?;
        let slot = self.slots.get_mut(name).expect("loaded");
        let path = find_path(&slot.doc.picture, id);
        if let Some(p) = &path {
            let _ = object_at_mut(&mut slot.doc.picture, p);
        }
        Ok(path)
    }
}

fn copy_tree(
    from: &Path,
    to: &Path,
    written: &BTreeSet<String>,
    gone: &BTreeSet<String>,
) -> Result<usize> {
    fn visit(
        root: &Path,
        dir: &Path,
        to: &Path,
        written: &BTreeSet<String>,
        gone: &BTreeSet<String>,
        count: &mut usize,
    ) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .expect("inside root")
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                fs::create_dir_all(to.join(&rel))?;
                visit(root, &path, to, written, gone, count)?;
            } else if !written.contains(&rel) && !gone.contains(&rel) {
                fs::copy(&path, to.join(&rel))?;
                *count += 1;
            }
        }
        Ok(())
    }
    let mut count = 0;
    visit(from, from, to, written, gone, &mut count)?;
    Ok(count)
}
