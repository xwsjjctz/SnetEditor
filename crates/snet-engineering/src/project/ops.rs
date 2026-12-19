//! Engineering operations of the project page: station add / remove / rename, project rename and
//! new project. Each one is planned (`snet_protocol::project_ops`), shown as its file-system
//! plan, and written to a NEW directory with `apply_plan`. Nothing here writes into the source.
//!
//! The library marks every plan `verified_against_vendor: false`; the page shows that as the
//! `未核对` badge next to each result.

use snet_protocol::project_ops::{
    apply_plan, plan_add_station, plan_new_project, plan_remove_station, plan_rename_project,
    plan_rename_station, with_default_context, ApplyReport, DirFs, FsOp, OperationPlan,
    ProjectTemplate, RemoveOptions, StationSpec, TemplateAsset, LAZY_ROOT_FILES,
};
use std::path::{Path, PathBuf};

/// One station or project-level operation, as the form describes it.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum StationAction {
    Add(StationSpec),
    Remove {
        id: u8,
        delete_operator_folder: bool,
    },
    Rename {
        id: u8,
        name: Option<String>,
        comment: Option<String>,
    },
    RenameProject {
        name: Option<String>,
        comment: Option<String>,
    },
}

impl StationAction {
    /// Short Chinese name, for the plan title and the change set.
    pub fn label(&self) -> String {
        match self {
            Self::Add(spec) if spec.controllers == 0 => {
                format!("新增操作站 {}", spec.name)
            }
            Self::Add(spec) => format!("新增控制站 {}（ID {}）", spec.name, spec.id),
            Self::Remove { id, .. } => format!("删除站 ID {id}"),
            Self::Rename { id, .. } => format!("修改站 ID {id}"),
            Self::RenameProject { .. } => "修改工程名或注释".to_owned(),
        }
    }
}

/// A new project to create. The stations are the template's: `CS1` (UW500a, redundant) and `OS`.
#[derive(Clone, Debug, PartialEq)]
pub struct NewProject {
    pub name: String,
    pub comment: String,
    /// An existing UWin project whose root files (lazy editors' files) are copied in.
    pub template: Option<PathBuf>,
}

/// Plan `action` against the project at `source`, as it would be written to `target`.
pub fn plan_station_action(
    source: &Path,
    action: &StationAction,
    target: &Path,
) -> Result<OperationPlan, String> {
    let fs = DirFs(source.to_path_buf());
    let saved = Some(display_path(target));
    with_default_context(saved, |ctx| match action {
        StationAction::Add(spec) => plan_add_station(&fs, spec, ctx),
        StationAction::Remove {
            id,
            delete_operator_folder,
        } => plan_remove_station(
            &fs,
            *id,
            RemoveOptions {
                delete_operator_folder: *delete_operator_folder,
            },
            ctx,
        ),
        StationAction::Rename { id, name, comment } => {
            plan_rename_station(&fs, *id, name.as_deref(), comment.as_deref(), ctx)
        }
        StationAction::RenameProject { name, comment } => {
            plan_rename_project(&fs, name.as_deref(), comment.as_deref(), ctx)
        }
    })
    .map_err(|error| error.to_string())
}

/// Plan a new project that will live at `target`.
pub fn plan_new(project: &NewProject, target: &Path) -> Result<OperationPlan, String> {
    let mut template = ProjectTemplate::single_station(project.name.trim());
    template.comment = project.comment.clone();
    if let Some(dir) = &project.template {
        if !dir.join("ProjectCfg.cfg").is_file() {
            return Err(format!(
                "模板 {} 不是 UWin 工程目录（没有 ProjectCfg.cfg）",
                display_path(dir)
            ));
        }
        template.assets =
            TemplateAsset::harvest(dir, LAZY_ROOT_FILES).map_err(|error| error.to_string())?;
    }
    let assets = template.assets.len();
    let saved = Some(display_path(target));
    let mut plan = with_default_context(saved, |ctx| plan_new_project(&template, ctx))
        .map_err(|error| error.to_string())?;
    if assets > 0 {
        plan.warnings.push(format!(
            "{assets} 个根文件取自模板（只读），并已盖上新工程的 ID"
        ));
    }
    Ok(plan)
}

/// Write `plan` to the new directory `target`. `source` is `None` for a new project.
pub fn write_plan(
    plan: &OperationPlan,
    source: Option<&Path>,
    target: &Path,
) -> Result<ApplyReport, String> {
    apply_plan(plan, source, target).map_err(|error| error.to_string())
}

/// The target directory the operator typed, checked before anything is planned: it must be a new
/// name whose parent exists, and it must not lie inside the source project. Returns the absolute
/// form (canonical parent plus name).
pub fn check_target(source: Option<&Path>, text: &str) -> Result<PathBuf, String> {
    let text = text.trim().trim_matches('"').trim();
    if text.is_empty() {
        return Err("请填写新目录的完整路径（这个目录现在还不存在）".to_owned());
    }
    let path = PathBuf::from(text);
    let Some(name) = path.file_name() else {
        return Err("目标路径要以新目录的名字结尾".to_owned());
    };
    if path.exists() {
        return Err(format!(
            "{} 已经存在；写入只能写到新目录，已存在的目录不会被覆盖",
            display_path(&path)
        ));
    }
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let parent = parent
        .canonicalize()
        .map_err(|_| format!("上级目录 {} 不存在", parent.display()))?;
    let absolute = parent.join(name);
    if let Some(source) = source {
        let source = source.canonicalize().map_err(|error| error.to_string())?;
        if absolute.starts_with(&source) {
            return Err("目标不能放在源工程目录里面".to_owned());
        }
    }
    Ok(absolute)
}

/// Each file-system step of a plan, in Chinese, one line each.
pub fn plan_lines(plan: &OperationPlan) -> Vec<String> {
    plan.ops
        .iter()
        .map(|op| match op {
            FsOp::MakeDir(rel) => format!("新建目录  {rel}"),
            FsOp::WriteFile {
                rel, len, replaces, ..
            } => format!(
                "{}  {rel}（{len} 字节）",
                if *replaces { "改写" } else { "新建" }
            ),
            FsOp::RemoveFile(rel) => format!("删除文件  {rel}"),
            FsOp::RemoveDirAll(rel) => format!("删除目录  {rel}/（整个目录）"),
        })
        .collect()
}

/// A path without the `\\?\` prefix that canonical Windows paths carry.
pub fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::{project_config::ProjectConfig, project_files::plain_of};
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn scratch(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "snet-engineering-ops-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn read_config(root: &Path) -> ProjectConfig {
        let raw = fs::read(root.join("ProjectCfg.cfg")).expect("ProjectCfg.cfg");
        let plain = plain_of(&raw).expect("decrypt");
        ProjectConfig::parse(&plain).expect("parse")
    }

    fn synthetic_project(dir: &Path) -> PathBuf {
        let root = dir.join("source");
        let plan = plan_new(
            &NewProject {
                name: "测试工程".to_owned(),
                comment: "synthetic".to_owned(),
                template: None,
            },
            &root,
        )
        .expect("plan new project");
        write_plan(&plan, None, &root).expect("write new project");
        root
    }

    #[test]
    fn a_new_project_is_written_to_a_fresh_directory_and_reads_back() {
        let dir = scratch("new");
        let target = dir.join("made");
        let plan = plan_new(
            &NewProject {
                name: "测试工程".to_owned(),
                comment: String::new(),
                template: None,
            },
            &target,
        )
        .expect("plan");
        assert!(plan
            .ops
            .iter()
            .any(|op| matches!(op, FsOp::WriteFile { rel, .. } if rel == "ProjectCfg.cfg")));
        assert!(!plan.verified_against_vendor);
        write_plan(&plan, None, &target).expect("write");
        let config = read_config(&target);
        assert_eq!(config.name, "测试工程");
        assert_eq!(config.stations.len(), 2, "CS1 and OS");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn adding_a_station_writes_a_copy_and_leaves_the_source_alone() {
        let dir = scratch("station");
        let source = synthetic_project(&dir);
        let before = fs::read(source.join("ProjectCfg.cfg")).expect("before");
        let target = dir.join("copy");
        // CS1 of the new project holds SNet addresses 4 and 5 (redundant pair); 10 is free.
        let action = StationAction::Add(StationSpec::control(1, 100, "CS2", 10, 2));
        let plan = plan_station_action(&source, &action, &target).expect("plan");
        write_plan(&plan, Some(&source), &target).expect("write copy");
        assert_eq!(read_config(&target).stations.len(), 3);
        assert_eq!(
            fs::read(source.join("ProjectCfg.cfg")).expect("after"),
            before,
            "the source is never changed"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_target_must_be_new_named_and_outside_the_source() {
        let dir = scratch("target");
        let source = synthetic_project(&dir);
        assert!(check_target(Some(&source), "").is_err());
        assert!(
            check_target(Some(&source), &source.display().to_string()).is_err(),
            "exists"
        );
        let inside = source.join("nested");
        assert!(check_target(Some(&source), &inside.display().to_string()).is_err());
        let fresh = dir.join("fresh");
        let absolute = check_target(Some(&source), &fresh.display().to_string()).expect("fresh");
        assert!(absolute.ends_with("fresh"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn plan_lines_describe_each_step() {
        let dir = scratch("lines");
        let target = dir.join("made");
        let plan = plan_new(
            &NewProject {
                name: "测试工程".to_owned(),
                comment: String::new(),
                template: None,
            },
            &target,
        )
        .expect("plan");
        let lines = plan_lines(&plan);
        assert_eq!(lines.len(), plan.ops.len());
        assert!(lines.iter().any(|line| line.contains("ProjectCfg.cfg")));
        fs::remove_dir_all(&dir).ok();
    }
}
