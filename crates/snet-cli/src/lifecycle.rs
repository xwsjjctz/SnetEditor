//! Library-level create / delete / edit operations exposed as offline CLI commands:
//! `project station|new|hardware-edit`, `history config-edit`, `apu structure`, `pic edit`.
//!
//! Every command follows the existing editors' discipline: **preview by default**, `--to
//! <NEW_DIR>` writes a verified *new* directory (never the source, never an existing
//! directory), a JSON `--spec` lists the operations, and the library's warnings plus the
//! "not verified against a vendor save" flag are always printed (text) or present
//! (`verified_against_vendor: false` in JSON). None of these operations has been compared
//! with a file the vendor tools wrote; use the copies for experiments only.

use crate::output::{print_json, OutputFormat};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use snet_protocol::{
    history_config::{self, DlOp, HdbOp},
    io_config::HardwareOp,
    io_config_project::{self, HardwareEditReport},
    picture_edit::PictureProject,
    project_files::{plain_of, OsRandom, ProjectCfgFile},
    project_ops::{
        self, DirFs, FsOp, MemFs, OpContext, OperationPlan, ProjectFs, ProjectTemplate,
        RemoveOptions, StationSpec, TemplateAsset, LAZY_ROOT_FILES,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// Printed with every result of these commands.
pub const UNVERIFIED_NOTE: &str = "未与厂商存盘核对 (verified_against_vendor: false): 只用于实验副本；在厂商工具里打开副本核对、编译后再用于现场";

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;

// ---------------------------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------------------------

/// Read a UTF-8 JSON spec (a leading BOM is accepted).
pub fn read_spec<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    serde_json::from_slice(bytes).with_context(|| format!("parsing spec {}", path.display()))
}

fn plain_path(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or(text)
}

fn mode_label(written: bool) -> &'static str {
    if written {
        "COPY WRITTEN"
    } else {
        "PREVIEW ONLY"
    }
}

fn mode_name(written: bool) -> &'static str {
    if written {
        "written"
    } else {
        "preview"
    }
}

/// `<canonical parent of to>/<name of to>`: where a not-yet-existing output will end up.
fn absolute_output(to: &Path) -> Result<PathBuf> {
    let parent = to
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .context("the parent directory of --to must exist")?;
    Ok(parent.join(to.file_name().context("--to must name a directory")?))
}

/// Fail early (before any work) when `to` cannot be a fresh output next to `source`.
fn check_fresh_output(source: &Path, to: &Path) -> Result<()> {
    ensure!(
        !to.exists(),
        "{} already exists; --to takes a new directory (nothing existing is overwritten)",
        to.display()
    );
    let absolute = absolute_output(to)?;
    let source = source.canonicalize()?;
    ensure!(
        !absolute.starts_with(&source),
        "--to must be outside the source project"
    );
    Ok(())
}

fn default_true() -> bool {
    true
}

/// A scratch directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!("snet-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path)?;
        Ok(Self(path.canonicalize()?))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// JSON wrapper shared by the commands.
#[derive(Serialize)]
struct Envelope<T: Serialize> {
    command: &'static str,
    mode: &'static str,
    verified_against_vendor: bool,
    output: Option<String>,
    warnings: Vec<String>,
    #[serde(flatten)]
    detail: T,
}

fn push_unique(into: &mut Vec<String>, items: impl IntoIterator<Item = String>) {
    for item in items {
        if !into.contains(&item) {
            into.push(item);
        }
    }
}

fn print_footer(warnings: &[String], output: Option<&Path>) {
    for warning in warnings {
        println!("  note: {warning}");
    }
    if let Some(path) = output {
        println!("Output: {}", plain_path(path));
    }
    println!("{UNVERIFIED_NOTE}");
}

// ---------------------------------------------------------------------------------------------
// Plans on a real directory: overlay of earlier operations
// ---------------------------------------------------------------------------------------------

/// A project directory plus the plans already made on top of it, so a later operation of the
/// same spec sees the result of the earlier ones without anything being written.
struct Overlay {
    base: DirFs,
    mem: MemFs,
    removed_files: BTreeSet<String>,
    removed_dirs: BTreeSet<String>,
}

impl Overlay {
    fn new(root: PathBuf) -> Self {
        Self {
            base: DirFs(root),
            mem: MemFs::default(),
            removed_files: BTreeSet::new(),
            removed_dirs: BTreeSet::new(),
        }
    }

    fn under_removed_dir(&self, rel: &str) -> bool {
        self.removed_dirs
            .iter()
            .any(|dir| rel == dir || rel.starts_with(&format!("{dir}/")))
    }

    /// Record `plan` as done. Removals are remembered for good (a re-created file or folder
    /// is found in `mem` first), so [`Self::net_plan`] can tell what really changes.
    fn apply(&mut self, plan: &OperationPlan) {
        for op in &plan.ops {
            match op {
                FsOp::RemoveFile(rel) => {
                    self.removed_files.insert(rel.clone());
                }
                FsOp::RemoveDirAll(rel) => {
                    self.removed_dirs.insert(rel.clone());
                }
                FsOp::MakeDir(_) | FsOp::WriteFile { .. } => {}
            }
        }
        self.mem.apply(plan);
    }

    /// The net effect of everything applied so far as one plan against the base directory:
    /// each file is written once (with its final content), so [`project_ops::apply_plan`]'s
    /// read-back check holds, and nothing created and deleted again shows up.
    fn net_plan(&self, operation: String, warnings: Vec<String>) -> OperationPlan {
        let mut ops = Vec::new();
        let top_removed: Vec<&String> = self
            .removed_dirs
            .iter()
            .filter(|dir| self.base.dir_exists(dir))
            .filter(|dir| {
                !self
                    .removed_dirs
                    .iter()
                    .any(|other| other != *dir && dir.starts_with(&format!("{other}/")))
            })
            .collect();
        for dir in &top_removed {
            ops.push(FsOp::RemoveDirAll((*dir).clone()));
        }
        let in_base = |rel: &str| self.base.read(rel).ok().flatten().is_some();
        for rel in &self.removed_files {
            // A rewritten file stays; a file below a removed folder goes with the folder.
            if self.mem.files.contains_key(rel) || self.under_removed_dir(rel) {
                continue;
            }
            if in_base(rel) {
                ops.push(FsOp::RemoveFile(rel.clone()));
            }
        }
        let mut dirs: Vec<&String> = self.mem.dirs.iter().collect();
        dirs.sort_by_key(|dir| dir.len());
        for dir in dirs {
            let survives_in_base = self.base.dir_exists(dir) && !self.under_removed_dir(dir);
            if !survives_in_base {
                ops.push(FsOp::MakeDir(dir.clone()));
            }
        }
        for (rel, bytes) in &self.mem.files {
            let replaces = !self.under_removed_dir(rel) && in_base(rel);
            ops.push(FsOp::WriteFile {
                rel: rel.clone(),
                len: bytes.len(),
                bytes: bytes.clone(),
                replaces,
            });
        }
        OperationPlan {
            operation,
            ops,
            warnings,
            verified_against_vendor: false,
        }
    }
}

impl ProjectFs for Overlay {
    fn read(&self, rel: &str) -> Result<Option<Vec<u8>>> {
        if let Some(bytes) = self.mem.read(rel)? {
            return Ok(Some(bytes));
        }
        if self.removed_files.contains(rel) || self.under_removed_dir(rel) {
            return Ok(None);
        }
        self.base.read(rel)
    }
    fn dir_exists(&self, rel: &str) -> bool {
        if self.mem.dir_exists(rel) {
            return true;
        }
        if self.under_removed_dir(rel) {
            return false;
        }
        self.base.dir_exists(rel)
    }
    fn files_below(&self, rel: &str) -> Result<Vec<String>> {
        let mut files: BTreeSet<String> = self.mem.files_below(rel)?.into_iter().collect();
        if !self.under_removed_dir(rel) {
            for file in self.base.files_below(rel)? {
                if !self.removed_files.contains(&file) && !self.under_removed_dir(&file) {
                    files.insert(file);
                }
            }
        }
        Ok(files.into_iter().collect())
    }
}

#[derive(Serialize)]
struct PlanDetail {
    operation: String,
    ops: Vec<Value>,
    applied: Option<project_ops::ApplyReport>,
}

/// JSON of one file-system operation (`FsOp`'s own derive cannot serialise its tuple variants).
fn op_json(op: &FsOp) -> Value {
    match op {
        FsOp::MakeDir(rel) => serde_json::json!({"op": "make_dir", "path": rel}),
        FsOp::WriteFile {
            rel, len, replaces, ..
        } => serde_json::json!({
            "op": if *replaces { "rewrite_file" } else { "create_file" },
            "path": rel,
            "bytes": len,
        }),
        FsOp::RemoveFile(rel) => serde_json::json!({"op": "remove_file", "path": rel}),
        FsOp::RemoveDirAll(rel) => serde_json::json!({"op": "remove_dir_all", "path": rel}),
    }
}

fn print_plan(plan: &OperationPlan) {
    for op in &plan.ops {
        match op {
            FsOp::MakeDir(rel) => println!("  {:<8}{rel}", "mkdir"),
            FsOp::WriteFile {
                rel, len, replaces, ..
            } => println!(
                "  {:<8}{rel} ({len} bytes)",
                if *replaces { "rewrite" } else { "create" }
            ),
            FsOp::RemoveFile(rel) => println!("  {:<8}{rel}", "delete"),
            FsOp::RemoveDirAll(rel) => println!("  {:<8}{rel}/ (whole folder)", "delete"),
        }
    }
}

fn finish_plan(
    command: &'static str,
    plan: OperationPlan,
    source: Option<&Path>,
    to: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let applied = match to {
        Some(to) => Some(project_ops::apply_plan(&plan, source, to)?),
        None => None,
    };
    let written = applied.is_some();
    let out_path = applied.as_ref().map(|a| a.output.clone());
    match output {
        OutputFormat::Json => print_json(&Envelope {
            command,
            mode: mode_name(written),
            verified_against_vendor: false,
            output: out_path.as_deref().map(plain_path),
            warnings: plan.warnings.clone(),
            detail: PlanDetail {
                operation: plan.operation.clone(),
                ops: plan.ops.iter().map(op_json).collect(),
                applied,
            },
        }),
        OutputFormat::Text => {
            println!(
                "{}: {} ({} file-system operations)",
                mode_label(written),
                plan.operation,
                plan.ops.len()
            );
            print_plan(&plan);
            print_footer(&plan.warnings, out_path.as_deref());
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// snet project station / new
// ---------------------------------------------------------------------------------------------

/// A station as written in a spec (`add_station` and `new`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationDef {
    /// The operator station (always ID 62, folder Data63).
    #[serde(default)]
    pub operator: bool,
    /// Control station ID 0..=61 (ignored for the operator station).
    pub id: Option<u8>,
    /// `System/Info0.ini [CtlStnType]` code; default 100 (UW500a).
    pub station_type: Option<i32>,
    pub name: String,
    #[serde(default)]
    pub comment: String,
    /// SNet base address (control stations).
    pub snet_address: Option<u8>,
    /// 1 = single, 2 = redundant pair (default 2).
    pub controllers: Option<u32>,
}

impl StationDef {
    pub fn to_spec(&self) -> Result<StationSpec> {
        let mut spec = if self.operator {
            ensure!(
                self.id.is_none() && self.snet_address.is_none() && self.controllers.is_none(),
                "an operator station takes only name and comment"
            );
            StationSpec::operator(&self.name)
        } else {
            StationSpec::control(
                self.id
                    .context("a control station needs \"id\" (0..=61; Data01 is ID 0)")?,
                self.station_type.unwrap_or(100),
                &self.name,
                self.snet_address
                    .context("a control station needs \"snet_address\"")?,
                self.controllers.unwrap_or(2),
            )
        };
        spec.comment = self.comment.clone();
        Ok(spec)
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum StationOp {
    AddStation(StationDef),
    RemoveStation {
        id: u8,
        #[serde(default)]
        delete_operator_folder: bool,
    },
    RenameStation {
        id: u8,
        name: Option<String>,
        comment: Option<String>,
    },
    RenameProject {
        name: Option<String>,
        comment: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationSpecFile {
    pub ops: Vec<StationOp>,
}

/// `snet project station`.
pub fn project_station(
    directory: &Path,
    spec: &Path,
    to: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let spec: StationSpecFile = read_spec(spec)?;
    ensure!(!spec.ops.is_empty(), "spec has no operations");
    let source = directory.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    let saved_path = match to {
        Some(to) => {
            check_fresh_output(&source, to)?;
            Some(plain_path(&absolute_output(to)?))
        }
        None => None,
    };
    let mut overlay = Overlay::new(source.clone());
    let mut warnings: Vec<String> = Vec::new();
    let mut names = Vec::new();
    for (n, op) in spec.ops.iter().enumerate() {
        let mut random = OsRandom;
        let mut ctx = OpContext {
            now: OpContext::system_time(),
            random: &mut random,
            new_saved_path: saved_path.clone(),
        };
        let plan = match op {
            StationOp::AddStation(def) => {
                project_ops::plan_add_station(&overlay, &def.to_spec()?, &mut ctx)
            }
            StationOp::RemoveStation {
                id,
                delete_operator_folder,
            } => project_ops::plan_remove_station(
                &overlay,
                *id,
                RemoveOptions {
                    delete_operator_folder: *delete_operator_folder,
                },
                &mut ctx,
            ),
            StationOp::RenameStation { id, name, comment } => project_ops::plan_rename_station(
                &overlay,
                *id,
                name.as_deref(),
                comment.as_deref(),
                &mut ctx,
            ),
            StationOp::RenameProject { name, comment } => project_ops::plan_rename_project(
                &overlay,
                name.as_deref(),
                comment.as_deref(),
                &mut ctx,
            ),
        }
        .with_context(|| format!("operation {} ({op:?})", n + 1))?;
        overlay.apply(&plan);
        names.push(plan.operation.clone());
        push_unique(&mut warnings, plan.warnings.clone());
    }
    // The net effect of all operations, one write per file.
    let merged = overlay.net_plan(names.join(" + "), warnings);
    finish_plan("project station", merged, Some(&source), to, output)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProjectSpec {
    pub name: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub project_type: u8,
    /// Default: one UW500a control station `CS1` (SNet 4, redundant) plus operator station `OS`.
    pub stations: Option<Vec<StationDef>>,
    #[serde(default = "default_true")]
    pub link_files: bool,
    #[serde(default)]
    pub inter_stn_sync: bool,
}

/// `snet project new`.
pub fn project_new(
    spec: &Path,
    template: Option<&Path>,
    to: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let spec: NewProjectSpec = read_spec(spec)?;
    let mut project = ProjectTemplate::single_station(&spec.name);
    project.comment = spec.comment.clone();
    project.project_type = spec.project_type;
    project.link_files = spec.link_files;
    project.inter_stn_sync = spec.inter_stn_sync;
    // The ID's high half stays random (`id_high: None`): the vendor derives it from the
    // network adapter, and snet never reads the machine's adapters.
    project.id_high = None;
    if let Some(stations) = &spec.stations {
        ensure!(!stations.is_empty(), "\"stations\" is empty");
        project.stations = stations
            .iter()
            .map(StationDef::to_spec)
            .collect::<Result<_>>()?;
    }
    let mut harvested = 0;
    if let Some(template) = template {
        ensure!(
            template.join("ProjectCfg.cfg").is_file(),
            "--template is not a UWin project directory"
        );
        project.assets = TemplateAsset::harvest(template, LAZY_ROOT_FILES)?;
        harvested = project.assets.len();
    }
    let saved_path = match to {
        Some(to) => {
            ensure!(
                !to.exists(),
                "{} already exists; --to takes a new directory",
                to.display()
            );
            Some(plain_path(&absolute_output(to)?))
        }
        None => None,
    };
    let mut random = OsRandom;
    let mut ctx = OpContext {
        now: OpContext::system_time(),
        random: &mut random,
        new_saved_path: saved_path,
    };
    let mut plan = project_ops::plan_new_project(&project, &mut ctx)?;
    if template.is_some() {
        plan.warnings.push(format!(
            "{harvested} root file(s) taken from --template (read-only) and stamped with the new project ID"
        ));
    }
    finish_plan("project new", plan, None, to, output)?;
    if let (Some(to), OutputFormat::Text) = (to, output) {
        if let Ok(raw) = fs::read(to.join("ProjectCfg.cfg")) {
            if let Ok(cfg) = plain_of(&raw).and_then(|plain| ProjectCfgFile::parse(&plain)) {
                println!("New project ID: {:#018X}", cfg.project_id());
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// snet project hardware-edit
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HardwareSpecFile {
    pub ops: Vec<HardwareOp>,
}

#[derive(Serialize)]
struct HardwareDetail {
    data_directory: String,
    steps: Vec<HardwareEditReport>,
}

/// `snet project hardware-edit`. Several ops are chained through scratch copies; only the last
/// step is published to `--to`.
pub fn project_hardware_edit(
    directory: &Path,
    data_directory: &str,
    spec: &Path,
    to: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let spec: HardwareSpecFile = read_spec(spec)?;
    ensure!(!spec.ops.is_empty(), "spec has no operations");
    let source = directory.canonicalize()?;
    if let Some(to) = to {
        check_fresh_output(&source, to)?;
    }
    let scratch = TempDir::new("hw")?;
    let mut current = source.clone();
    let mut steps = Vec::new();
    let last = spec.ops.len() - 1;
    let mut final_output = None;
    for (n, op) in spec.ops.iter().enumerate() {
        let target = if n < last {
            Some(scratch.path().join(format!("step{}", n + 1)))
        } else {
            to.map(Path::to_path_buf)
        };
        let mut report = io_config_project::edit_station_hardware(
            &current,
            data_directory,
            op,
            target.as_deref(),
        )
        .with_context(|| format!("operation {} ({op:?})", n + 1))?;
        if n == last {
            final_output = report.output.clone();
        } else if let Some(next) = &report.output {
            current = next.clone();
        }
        report.source = source.clone();
        report.output = if n == last {
            final_output.clone()
        } else {
            None
        };
        steps.push(report);
    }
    let written = final_output.is_some();
    let mut warnings = Vec::new();
    for step in &steps {
        push_unique(&mut warnings, step.warnings.clone());
    }
    match output {
        OutputFormat::Json => print_json(&Envelope {
            command: "project hardware-edit",
            mode: mode_name(written),
            verified_against_vendor: false,
            output: final_output.as_deref().map(plain_path),
            warnings,
            detail: HardwareDetail {
                data_directory: data_directory.to_owned(),
                steps,
            },
        }),
        OutputFormat::Text => {
            println!(
                "{}: {} hardware operation(s) on {data_directory}",
                mode_label(written),
                steps.len()
            );
            for (n, step) in steps.iter().enumerate() {
                println!(
                    "[{}/{}] {}",
                    n + 1,
                    steps.len(),
                    serde_json::to_string(&step.operation)?
                );
                println!(
                    "  slots written {:?}, cleared {:?}{}",
                    step.slots_written,
                    step.slots_cleared,
                    step.cabinet_position
                        .map(|p| format!(", cabinet position {p}"))
                        .unwrap_or_default()
                );
                println!("  affected point links: {}", step.affected_links.len());
                for link in &step.affected_links {
                    println!(
                        "    {} (index {}, slot {} ch {}): {:?} -> {:?} — {}",
                        link.tag,
                        link.packed_index,
                        link.slot,
                        link.channel,
                        link.impact,
                        link.action,
                        link.detail
                    );
                }
                println!("  rdb requirements (not written by this command):");
                for requirement in &step.rdb_requirements {
                    println!(
                        "    {}: {}{}",
                        requirement.operation,
                        requirement.requirement,
                        if requirement.files.is_empty() {
                            String::new()
                        } else {
                            format!(" [files: {}]", requirement.files.join(", "))
                        }
                    );
                }
                for file in &step.written_files {
                    println!("  file: {file}");
                }
            }
            println!("{}", io_config_project::VALIDATION);
            print_footer(&warnings, final_output.as_deref());
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// snet history config-edit
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryConfigSpec {
    #[serde(default)]
    pub ops: Vec<HdbOp>,
    #[serde(default)]
    pub dl_ops: Vec<DlOp>,
}

#[derive(Serialize)]
struct OutcomeLine {
    file: &'static str,
    operation: String,
    changed: bool,
    index: Option<u8>,
}

#[derive(Serialize)]
struct HistoryDetail {
    data_directory: String,
    outcomes: Vec<OutcomeLine>,
    hdb_points_before: Option<usize>,
    hdb_points_after: Option<usize>,
    hdb_version_counter_before: Option<u32>,
    hdb_version_counter_after: Option<u32>,
    counter_problems: Vec<String>,
    files: Vec<String>,
}

/// `snet history config-edit`.
pub fn history_config_edit(
    project: &Path,
    data: &str,
    spec: &Path,
    to: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let spec: HistoryConfigSpec = read_spec(spec)?;
    ensure!(
        !spec.ops.is_empty() || !spec.dl_ops.is_empty(),
        "spec has no operations"
    );
    let source = project.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    if let Some(to) = to {
        check_fresh_output(&source, to)?;
    }
    let scratch = TempDir::new("hist")?;
    // (project-relative path, new bytes) of every file the edits produce.
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut detail = HistoryDetail {
        data_directory: data.to_owned(),
        outcomes: Vec::new(),
        hdb_points_before: None,
        hdb_points_after: None,
        hdb_version_counter_before: None,
        hdb_version_counter_after: None,
        counter_problems: Vec::new(),
        files: Vec::new(),
    };
    let mut warnings = Vec::new();
    if !spec.ops.is_empty() {
        let out = scratch.path().join("hdb");
        let summary = history_config::edit_hdb_cfg_copy(&source, &out, data, &spec.ops)?;
        let rel = summary
            .written
            .strip_prefix(&out)
            .context("hdb.cfg landed outside the scratch directory")?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        files.push((rel, fs::read(&summary.written)?));
        detail.hdb_points_before = Some(summary.points_before);
        detail.hdb_points_after = Some(summary.points_after);
        detail.hdb_version_counter_before = Some(summary.version_counter_before);
        detail.hdb_version_counter_after = Some(summary.version_counter_after);
        detail.counter_problems = summary.counter_problems.clone();
        for (op, outcome) in spec.ops.iter().zip(&summary.outcomes) {
            detail.outcomes.push(OutcomeLine {
                file: "hdb.cfg",
                operation: serde_json::to_string(op)?,
                changed: outcome.changed,
                index: outcome.index,
            });
            push_unique(&mut warnings, outcome.warnings.clone());
        }
    }
    if !spec.dl_ops.is_empty() {
        let out = scratch.path().join("dl");
        let summary = history_config::edit_dl_db_copy(&source, &out, data, &spec.dl_ops)?;
        files.push(("Cfg/dl.db".to_owned(), fs::read(&summary.written)?));
        for (op, outcome) in spec.dl_ops.iter().zip(&summary.outcomes) {
            detail.outcomes.push(OutcomeLine {
                file: "dl.db",
                operation: serde_json::to_string(op)?,
                changed: outcome.changed,
                index: outcome.index,
            });
            push_unique(&mut warnings, outcome.warnings.clone());
        }
    }
    detail.files = files.iter().map(|(rel, _)| rel.clone()).collect();
    let mut out_path = None;
    if let Some(to) = to {
        let ops = files
            .iter()
            .map(|(rel, bytes)| FsOp::WriteFile {
                rel: rel.clone(),
                len: bytes.len(),
                bytes: bytes.clone(),
                replaces: rel
                    .split('/')
                    .fold(source.clone(), |path, part| path.join(part))
                    .is_file(),
            })
            .collect();
        let plan = OperationPlan {
            operation: "history_config_edit".to_owned(),
            ops,
            warnings: Vec::new(),
            verified_against_vendor: false,
        };
        out_path = Some(project_ops::apply_plan(&plan, Some(&source), to)?.output);
    }
    let written = out_path.is_some();
    match output {
        OutputFormat::Json => print_json(&Envelope {
            command: "history config-edit",
            mode: mode_name(written),
            verified_against_vendor: false,
            output: out_path.as_deref().map(plain_path),
            warnings,
            detail,
        }),
        OutputFormat::Text => {
            println!(
                "{}: {} history-config operation(s) on {data}",
                mode_label(written),
                detail.outcomes.len()
            );
            for line in &detail.outcomes {
                println!(
                    "  {} {}{}{}",
                    line.file,
                    line.operation,
                    if line.changed { "" } else { " (no change)" },
                    line.index
                        .map(|i| format!(" -> index {i}"))
                        .unwrap_or_default()
                );
            }
            if let (Some(before), Some(after)) = (detail.hdb_points_before, detail.hdb_points_after)
            {
                println!(
                    "  hdb.cfg recorded points {before} -> {after}, version counter {} -> {}",
                    detail.hdb_version_counter_before.unwrap_or_default(),
                    detail.hdb_version_counter_after.unwrap_or_default()
                );
            }
            for problem in &detail.counter_problems {
                println!("  counter problem: {problem}");
            }
            for file in &detail.files {
                println!("  file: {file}");
            }
            print_footer(&warnings, out_path.as_deref());
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// snet apu structure
// ---------------------------------------------------------------------------------------------

/// `snet apu structure`.
pub fn apu_structure(
    directory: &Path,
    location: &str,
    spec: &Path,
    to: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let spec: snet_apu::crud::StructureSpec = read_spec(spec)?;
    ensure!(!spec.ops.is_empty(), "spec has no operations");
    if let Some(to) = to {
        check_fresh_output(directory, to)?;
    }
    let report = snet_apu::crud::edit_structure(directory, location, &spec, to)?;
    let written = report.output.is_some();
    match output {
        OutputFormat::Json => {
            let mut value = serde_json::to_value(&report)?;
            if let Value::Object(map) = &mut value {
                map.insert("mode".into(), mode_name(written).into());
                map.insert("verified_against_vendor".into(), false.into());
            }
            print_json(&value)
        }
        OutputFormat::Text => {
            println!(
                "{}: {} structure operation(s) on {}/apu",
                mode_label(written),
                spec.ops.len(),
                report.location
            );
            for change in &report.changes {
                println!("  {change}");
            }
            for file in &report.written_files {
                println!("  file: {file}");
            }
            println!("{}", report.next_steps);
            print_footer(&report.warnings, report.output.as_deref());
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// snet pic edit
// ---------------------------------------------------------------------------------------------

use snet_engineering::picture_admin::actions::{apply_pic_op, PicOp};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PicSpecFile {
    pub ops: Vec<PicOp>,
}

#[derive(Serialize)]
struct PicStep {
    operation: String,
    result: String,
}

#[derive(Serialize)]
struct PicDetail {
    data_directory: String,
    steps: Vec<PicStep>,
    written_files: Vec<String>,
    deleted_files: Vec<String>,
}

/// `snet pic edit`.
pub fn pic_edit(
    project_dir: &Path,
    data: Option<&str>,
    spec: &Path,
    to: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let spec: PicSpecFile = read_spec(spec)?;
    ensure!(!spec.ops.is_empty(), "spec has no operations");
    let source = project_dir.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    if let Some(to) = to {
        check_fresh_output(&source, to)?;
    }
    let pic_dir = crate::picture_info::pic_dir(&source, data)?;
    let data_directory = pic_dir
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .context("picture folder has no station folder")?;
    let rel_dir = format!("{data_directory}/pic");

    let mut project = PictureProject::open(&pic_dir)?;
    let mut steps = Vec::new();
    let mut warnings = Vec::new();
    for (n, op) in spec.ops.iter().enumerate() {
        let (result, op_warnings) = apply_pic_op(&mut project, op)
            .with_context(|| format!("operation {} ({op:?})", n + 1))?;
        push_unique(&mut warnings, op_warnings);
        steps.push(PicStep {
            operation: serde_json::to_string(op)?,
            result,
        });
    }
    // Serialise into a scratch directory: the preview lists exactly what would be written.
    let scratch = TempDir::new("pic")?;
    let out = scratch.path().join("pic");
    let summary = project.save_to(&out, false)?;
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for path in &summary.written {
        let name = path
            .file_name()
            .context("saved file has no name")?
            .to_string_lossy()
            .into_owned();
        files.insert(name, fs::read(path)?);
    }
    let mut out_path = None;
    if let Some(to) = to {
        let mut ops: Vec<FsOp> = summary
            .deleted_files
            .iter()
            .map(|name| FsOp::RemoveFile(format!("{rel_dir}/{name}")))
            .collect();
        for (name, bytes) in &files {
            ops.push(FsOp::WriteFile {
                rel: format!("{rel_dir}/{name}"),
                len: bytes.len(),
                bytes: bytes.clone(),
                replaces: pic_dir.join(name).is_file(),
            });
        }
        let plan = OperationPlan {
            operation: "pic_edit".to_owned(),
            ops,
            warnings: Vec::new(),
            verified_against_vendor: false,
        };
        out_path = Some(project_ops::apply_plan(&plan, Some(&source), to)?.output);
    }
    let written = out_path.is_some();
    let detail = PicDetail {
        data_directory,
        steps,
        written_files: files
            .keys()
            .map(|name| format!("{rel_dir}/{name}"))
            .collect(),
        deleted_files: summary
            .deleted_files
            .iter()
            .map(|name| format!("{rel_dir}/{name}"))
            .collect(),
    };
    match output {
        OutputFormat::Json => print_json(&Envelope {
            command: "pic edit",
            mode: mode_name(written),
            verified_against_vendor: false,
            output: out_path.as_deref().map(plain_path),
            warnings,
            detail,
        }),
        OutputFormat::Text => {
            println!(
                "{}: {} picture operation(s) in {}",
                mode_label(written),
                detail.steps.len(),
                rel_dir
            );
            for step in &detail.steps {
                println!("  {} -> {}", step.operation, step.result);
            }
            for file in &detail.written_files {
                println!("  write  {file}");
            }
            for file in &detail.deleted_files {
                println!("  delete {file}");
            }
            if detail.written_files.is_empty() && detail.deleted_files.is_empty() {
                println!("  no file changes");
            }
            print_footer(&warnings, out_path.as_deref());
            Ok(())
        }
    }
}
