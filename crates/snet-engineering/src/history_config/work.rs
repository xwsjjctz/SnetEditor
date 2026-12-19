//! Offline preview and copy operations.

use super::model::{self, CatalogPoint, HistView, Step};
use snet_protocol::history::DisplayLimit;
use snet_protocol::history_config::{
    edit_dl_db_copy, edit_hdb_cfg_copy, locate_hdb_cfg, DisplayLimitsFile, DlOp, HdbCfgImage, HdbOp,
};
use snet_protocol::project::parse_project_directory;
use snet_protocol::project_ops::{apply_plan, FsOp, OperationPlan};
use std::collections::BTreeSet;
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

/// The station folder with the history: `Data63` (operator station) when it has one, else the
/// first `DataNN` folder that does.
pub fn data_dir(root: &Path) -> Result<String, String> {
    if locate_hdb_cfg(root, "Data63").is_ok() {
        return Ok("Data63".into());
    }
    let mut names: Vec<String> = fs::read_dir(root)
        .map_err(|e| format!("读取工程目录失败：{e}"))?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.to_ascii_lowercase().starts_with("data"))
        .collect();
    names.sort();
    names
        .into_iter()
        .find(|name| locate_hdb_cfg(root, name).is_ok())
        .ok_or_else(|| "工程里没有 DataNN/His/hdb.cfg".to_owned())
}

fn hdb_path(root: &Path, data: &str) -> Result<PathBuf, String> {
    locate_hdb_cfg(root, data).map_err(text)
}

fn dl_path(root: &Path) -> PathBuf {
    root.join("Cfg").join("dl.db")
}

/// Read the point catalogue. A project without a readable point table still opens; the
/// warning says why the tags are missing.
fn catalog(root: &Path) -> (Vec<CatalogPoint>, Option<String>) {
    match parse_project_directory(root, None) {
        Ok(project) => (
            project
                .points
                .into_iter()
                .map(|p| CatalogPoint {
                    station: p.station as u16,
                    packed: p.packed_index,
                    tag: p.tag,
                    comment: p.comment.unwrap_or_default(),
                })
                .collect(),
            None,
        ),
        Err(error) => (
            Vec::new(),
            Some(format!("点表读不出，记录点只显示站号与索引：{error}")),
        ),
    }
}

fn limits_of(file: &Option<DisplayLimitsFile>) -> Vec<DisplayLimit> {
    file.as_ref()
        .map(|f| f.entries().to_vec())
        .unwrap_or_default()
}

/// What the page loads: the station, the view, the catalogue, and a warning if any.
#[derive(serde::Serialize)]
pub struct Loaded {
    pub data: String,
    pub view: HistView,
    pub catalog: Vec<CatalogPoint>,
    pub warning: Option<String>,
}

pub fn load(root: PathBuf) -> Result<Loaded, String> {
    let data = data_dir(&root)?;
    let raw = fs::read(hdb_path(&root, &data)?).map_err(text)?;
    let image = HdbCfgImage::from_file_bytes(&raw).map_err(text)?;
    let cfg = image.config().map_err(text)?;
    let dl = read_dl(&root)?;
    let (catalog, warning) = catalog(&root);
    let view = model::build_view(&cfg, &limits_of(&dl), &catalog, image.version_counter());
    Ok(Loaded {
        data,
        view,
        catalog,
        warning,
    })
}

fn read_dl(root: &Path) -> Result<Option<DisplayLimitsFile>, String> {
    let path = dl_path(root);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read(&path).map_err(text)?;
    DisplayLimitsFile::from_file_bytes(&raw)
        .map(Some)
        .map_err(|e| format!("读取 Cfg/dl.db 失败：{e}"))
}

/// The result of replaying the staged steps on a copy of the source in memory.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Replay {
    pub view: HistView,
    pub warnings: Vec<String>,
    /// Project-relative files a write would produce.
    pub written: Vec<String>,
    pub counter_problems: Vec<String>,
    pub points_before: usize,
    pub points_after: usize,
}

pub fn replay(
    root: PathBuf,
    data: String,
    catalog: Vec<CatalogPoint>,
    steps: Vec<Step>,
) -> Result<Replay, String> {
    let raw = fs::read(hdb_path(&root, &data)?).map_err(text)?;
    let mut image = HdbCfgImage::from_file_bytes(&raw).map_err(text)?;
    let points_before = image.point_count();
    let mut dl = read_dl(&root)?.unwrap_or_else(|| DisplayLimitsFile::new(image.project_id()));
    let mut warnings: BTreeSet<String> = BTreeSet::new();
    let (mut hdb_steps, mut dl_steps) = (false, false);
    for (i, step) in steps.iter().enumerate() {
        let fail = |e: String| {
            format!(
                "第 {} 步「{}」不成立：{e}",
                i + 1,
                step_text(step, &catalog)
            )
        };
        match step {
            Step::Hdb(op) => {
                hdb_steps = true;
                let outcome = image.apply(op).map_err(|e| fail(text(e)))?;
                warnings.extend(outcome.warnings);
            }
            Step::Dl(op) => {
                dl_steps = true;
                let outcome = match op {
                    DlOp::Set { info_id, max, min } => dl
                        .set_limit(*info_id, *max, *min)
                        .map_err(|e| fail(text(e)))?,
                    DlOp::Remove { info_id } => dl.remove_limit(*info_id),
                };
                warnings.extend(outcome.warnings);
            }
        }
    }
    let cfg = image.config().map_err(text)?;
    let view = model::build_view(&cfg, dl.entries(), &catalog, image.version_counter());
    let mut written = Vec::new();
    if hdb_steps {
        // The folder keeps the case it has on disk (`His` or `his`).
        let rel = hdb_path(&root, &data)?
            .strip_prefix(&root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| format!("{data}/his/hdb.cfg"));
        written.push(rel);
    }
    if dl_steps {
        written.push("Cfg/dl.db".to_owned());
    }
    Ok(Replay {
        view,
        warnings: warnings.into_iter().collect(),
        written,
        counter_problems: image.counter_problems(),
        points_before,
        points_after: image.point_count(),
    })
}

/// Text of a step for an error message (names the point by its tag when known).
fn step_text(step: &Step, catalog: &[CatalogPoint]) -> String {
    let names = |station: u16, packed: u16| {
        catalog
            .iter()
            .find(|p| p.station == station && p.packed == packed)
            .map(|p| p.tag.clone())
            .unwrap_or_else(|| model::key_text(station, packed))
    };
    step.label(&names)
}

/// The result of a write.
#[derive(Clone, Debug)]
pub struct Written {
    pub output: PathBuf,
    pub files: Vec<String>,
    pub warnings: Vec<String>,
}

/// Apply the steps and write the whole project to `target` (new, outside the source). Only the
/// history files differ from the source; they are written into the copy.
pub fn write_copy(
    root: PathBuf,
    data: String,
    steps: Vec<Step>,
    target: PathBuf,
) -> Result<Written, String> {
    if target.exists() {
        return Err(format!("目标已存在：{}", target.display()));
    }
    if target.starts_with(&root) {
        return Err("目标不能放在源工程里面".into());
    }
    let hdb_ops: Vec<HdbOp> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Hdb(op) => Some(op.clone()),
            _ => None,
        })
        .collect();
    let dl_ops: Vec<DlOp> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Dl(op) => Some(op.clone()),
            _ => None,
        })
        .collect();
    let scratch = Scratch::new("history")?;
    let mut fs_ops = Vec::new();
    let mut warnings = BTreeSet::new();
    let push_file = |out: &Path, path: &Path, fs_ops: &mut Vec<FsOp>| -> Result<String, String> {
        let rel = path
            .strip_prefix(out)
            .map_err(text)?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let bytes = fs::read(path).map_err(text)?;
        fs_ops.push(FsOp::WriteFile {
            rel: rel.clone(),
            len: bytes.len(),
            replaces: root.join(&rel).is_file(),
            bytes,
        });
        Ok(rel)
    };
    let mut files = Vec::new();
    if !hdb_ops.is_empty() {
        let out = scratch.0.join("hdb");
        let summary = edit_hdb_cfg_copy(&root, &out, &data, &hdb_ops).map_err(text)?;
        for outcome in &summary.outcomes {
            warnings.extend(outcome.warnings.iter().cloned());
        }
        files.push(push_file(&out, &summary.written, &mut fs_ops)?);
    }
    if !dl_ops.is_empty() {
        let out = scratch.0.join("dl");
        let summary = edit_dl_db_copy(&root, &out, &data, &dl_ops).map_err(text)?;
        for outcome in &summary.outcomes {
            warnings.extend(outcome.warnings.iter().cloned());
        }
        files.push(push_file(&out, &summary.written, &mut fs_ops)?);
    }
    let plan = OperationPlan {
        operation: "history_config_edit".to_owned(),
        ops: fs_ops,
        warnings: warnings.iter().cloned().collect(),
        verified_against_vendor: false,
    };
    let report = apply_plan(&plan, Some(&root), &target).map_err(|e| format!("写入失败：{e}"))?;
    Ok(Written {
        output: report.output,
        files,
        warnings: warnings.into_iter().collect(),
    })
}

/// Default name of the write target: a sibling of the project, with the current time.
pub fn default_target_for(root: &Path) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let parent = root.parent().map(Path::to_path_buf).unwrap_or_default();
    parent.join(format!("{name}_历史副本_{stamp}"))
}
