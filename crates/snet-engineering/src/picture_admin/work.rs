//! Offline preview and copy operations.

use super::model::{self, PicOp, Snapshot};
use snet_protocol::picture::render_svg;
use snet_protocol::picture_edit::{EditReport, NewPicture, PictureKind, PictureProject};
use snet_protocol::project_ops::{apply_plan, FsOp, OperationPlan};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A scratch folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "snet-engineering-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&path).map_err(|e| format!("无法创建临时目录：{e}"))?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// The station folder that holds the pictures: `Data63` (the operator station) when present,
/// otherwise the first `DataNN` folder with a `pic/PicProject.cfg`.
pub fn pic_dir(root: &Path) -> Result<(String, PathBuf), String> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(root).map_err(|e| format!("读取工程目录失败：{e}"))? {
        let entry = entry.map_err(text)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let dir = entry.path().join("pic");
        if name.to_ascii_lowercase().starts_with("data") && dir.join("PicProject.cfg").is_file() {
            found.push((name, dir));
        }
    }
    found.sort();
    found
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("Data63"))
        .or_else(|| found.first())
        .cloned()
        .ok_or_else(|| "工程里没有带 pic/PicProject.cfg 的 DataNN 目录".to_owned())
}

fn open(dir: &Path) -> Result<PictureProject, String> {
    PictureProject::open(dir).map_err(|e| format!("读取画面工程失败：{e}"))
}

/// Apply one queued step; returns the warnings it produced.
fn apply(project: &mut PictureProject, op: &PicOp) -> Result<Vec<String>, String> {
    model::check_op(
        op,
        &model::snapshot(project.groups(), project.project_settings()),
    )?;
    let mut report = EditReport::default();
    match op {
        PicOp::NewPicture {
            name,
            kind,
            group,
            width,
            height,
        } => {
            let spec = match kind {
                PictureKind::Main => NewPicture::main(name, *width, *height),
                PictureKind::Popup => NewPicture::popup(name, group, *width, *height),
            };
            let (_, r) = project.new_picture(&spec).map_err(text)?;
            report.merge(r);
        }
        PicOp::DeletePicture { name } => {
            report.merge(project.delete_picture(name, true).map_err(text)?);
        }
        PicOp::RenamePicture { from, to } => {
            report.merge(project.rename_picture(from, to, true).map_err(text)?);
        }
        PicOp::CopyPicture { from, to, group } => {
            let (_, r) = project.copy_picture(from, to, group).map_err(text)?;
            report.merge(r);
        }
        PicOp::MovePicture { name, group } => {
            report.merge(project.move_picture(name, group).map_err(text)?);
        }
        PicOp::AddGroup { parent, name } => {
            let (_, r) = project.add_group(parent, name).map_err(text)?;
            report.merge(r);
        }
        PicOp::DeleteGroup { name } => {
            report.merge(project.delete_group(name).map_err(text)?);
        }
        PicOp::RenameGroup { from, to } => {
            report.merge(project.rename_group(from, to).map_err(text)?);
        }
        PicOp::SetPopupTarget {
            picture,
            object,
            event,
            from,
            target,
        } => {
            report.merge(
                project
                    .set_popup_target(picture, *object, model::event_id(event)?, from, target)
                    .map_err(text)?,
            );
        }
        PicOp::SetStartup { name } => {
            report.merge(project.set_startup_picture(name).map_err(text)?);
        }
        PicOp::Action(op) => {
            let (_, warnings) = super::actions::apply_pic_op(project, op).map_err(text)?;
            return Ok(warnings);
        }
        PicOp::SetOrder { names } => {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            report.merge(project.set_picture_order(&refs).map_err(text)?);
        }
    }
    Ok(report.warnings)
}

fn apply_all(project: &mut PictureProject, ops: &[PicOp]) -> Result<Vec<String>, String> {
    let mut warnings = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let more = apply(project, op)
            .map_err(|e| format!("第 {} 步「{}」不成立：{e}", i + 1, op.label()))?;
        warnings.extend(more);
    }
    Ok(warnings)
}

/// What the source project holds, as the page shows it.
#[derive(serde::Serialize)]
pub struct Loaded {
    pub data: String,
    pub snapshot: Snapshot,
    pub pic_count: usize,
}

pub fn load(root: PathBuf) -> Result<Loaded, String> {
    let (data, dir) = pic_dir(&root)?;
    // Read-only catalogs may be plaintext. Only the copy writer needs container templates.
    use snet_protocol::{
        picture_edit::{PicGroupFile, PicProjectFile},
        project_files::plain_of,
    };
    let read = |name: &str| plain_of(&fs::read(dir.join(name)).map_err(text)?).map_err(text);
    let raw = read("PicGroup.cfg")?;
    // PicGroupFile expects CRLF. Preserve the original GBK bytes between lines.
    let mut lines = Vec::with_capacity(raw.len());
    for byte in raw {
        if byte == b'\n' && lines.last() != Some(&b'\r') {
            lines.push(b'\r');
        }
        lines.push(byte);
    }
    let groups = PicGroupFile::parse(&lines).map_err(text)?;
    let settings = PicProjectFile::parse(&read("PicProject.cfg")?).map_err(text)?;
    let snapshot = model::snapshot(&groups, &settings);
    let pic_count = snapshot.pictures.len();
    Ok(Loaded {
        data,
        snapshot,
        pic_count,
    })
}

/// The result of replaying the queue on a copy of the source.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Replay {
    pub data: String,
    pub snapshot: Snapshot,
    /// Warnings of the operations (for example "picture still has actions that open it").
    pub warnings: Vec<String>,
    /// Files a write would create or rewrite, project-relative to the station folder.
    pub written: Vec<String>,
    /// Files a write would delete.
    pub deleted: Vec<String>,
    /// SVG of the picture asked for, as it would be after the queue.
    pub svg: Option<String>,
    /// Why the picture asked for could not be rendered.
    pub svg_error: Option<String>,
}

fn render(project: &mut PictureProject, dir: &Path, name: &str) -> Result<String, String> {
    let slot = project
        .picture(name)
        .map_err(|e| format!("读取画面 {name} 失败：{e}"))?;
    let dtx: HashMap<u32, Vec<u8>> = slot
        .dtx
        .records
        .iter()
        .map(|record| (record.id, record.body.clone()))
        .collect();
    let gallery = dir.join("Gallery");
    let gallery = gallery.is_dir().then_some(gallery);
    Ok(render_svg(
        &slot.doc.picture,
        &dtx,
        gallery.as_deref(),
        &HashMap::new(),
    ))
}

/// Replay `ops` on a copy of the source, list what a write would change, and render `preview`
/// when asked. The source is only read.
pub fn replay(root: PathBuf, ops: Vec<PicOp>, preview: Option<String>) -> Result<Replay, String> {
    let (data, dir) = pic_dir(&root)?;
    let mut project = open(&dir)?;
    let warnings = apply_all(&mut project, &ops)?;
    let snapshot = model::snapshot(project.groups(), project.project_settings());
    let (svg, svg_error) = match preview {
        Some(name) => match render(&mut project, &dir, &name) {
            Ok(svg) => (Some(svg), None),
            Err(error) => (None, Some(error)),
        },
        None => (None, None),
    };
    let scratch = Scratch::new("replay")?;
    let summary = project
        .save_to(&scratch.0.join("pic"), false)
        .map_err(|e| format!("预览写入失败：{e}"))?;
    let written = summary
        .written
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    Ok(Replay {
        data,
        snapshot,
        warnings,
        written,
        deleted: summary.deleted_files,
        svg,
        svg_error,
    })
}

/// The result of a write.
#[derive(Clone, Debug)]
pub struct Written {
    pub output: PathBuf,
    pub files: Vec<String>,
    pub deleted: Vec<String>,
    pub warnings: Vec<String>,
}

/// Replay `ops` and write the whole project to `target`, a folder that must not exist yet and
/// must lie outside the source. The source is copied with every file, then the picture files
/// are replaced or removed in the copy.
pub fn write_copy(root: PathBuf, ops: Vec<PicOp>, target: PathBuf) -> Result<Written, String> {
    if target.exists() {
        return Err(format!("目标已存在：{}", target.display()));
    }
    if target.starts_with(&root) {
        return Err("目标不能放在源工程里面".into());
    }
    let (data, dir) = pic_dir(&root)?;
    let mut project = open(&dir)?;
    let warnings = apply_all(&mut project, &ops)?;
    let scratch = Scratch::new("write")?;
    let summary = project
        .save_to(&scratch.0.join("pic"), false)
        .map_err(|e| format!("生成画面文件失败：{e}"))?;

    let rel_dir = format!("{data}/pic");
    let mut fs_ops: Vec<FsOp> = summary
        .deleted_files
        .iter()
        .map(|name| FsOp::RemoveFile(format!("{rel_dir}/{name}")))
        .collect();
    for path in &summary.written {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or("保存的文件没有名字")?;
        let bytes = fs::read(path).map_err(text)?;
        fs_ops.push(FsOp::WriteFile {
            rel: format!("{rel_dir}/{name}"),
            len: bytes.len(),
            bytes,
            replaces: dir.join(&name).is_file(),
        });
    }
    let plan = OperationPlan {
        operation: "picture_admin_edit".to_owned(),
        ops: fs_ops,
        warnings: warnings.clone(),
        verified_against_vendor: false,
    };
    let report = apply_plan(&plan, Some(&root), &target).map_err(|e| format!("写入失败：{e}"))?;
    Ok(Written {
        output: report.output,
        files: report.written_files,
        deleted: report.removed_files,
        warnings,
    })
}

/// A default target folder name with the current local time.
pub fn default_target_for(root: &Path) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    model::default_target(root, &stamp)
}

/// Kind of a new picture from the choice in the form.
pub fn kind_of(main: bool) -> PictureKind {
    if main {
        PictureKind::Main
    } else {
        PictureKind::Popup
    }
}
