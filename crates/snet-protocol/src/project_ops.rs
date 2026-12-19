//! Project and station life-cycle operations as plans: `new_project`, `add_station`,
//! `remove_station`, rename project / station.
//!
//! Each function reads through a [`ProjectFs`] (a project directory or an in-memory map) and
//! returns an [`OperationPlan`] listing the file-system changes, without touching anything.
//! [`apply_plan`] then writes a *new* directory: it copies the source, applies the plan to the
//! copy, re-reads every changed file, and renames the staging directory into place. The source
//! is never modified, and an existing target is never overwritten (same discipline as
//! `project_mapping::publish_copy`).
//!
//! What each operation changes follows the vendor project manager's behaviour (as observed in
//! saved projects) plus the side effects the other vendor tools have on their next save (link-auth
//! table, `StnLinkSf.cfg`). **No plan has been compared with files the vendor tool wrote**:
//! every plan says `verified_against_vendor: false` and carries warnings naming the unverified
//! parts. Details and evidence: local notes.

use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use crate::project_files::{
    companion_path, crc_companion, is_container, new_container, plain_of, repack_like,
    stamp_project_id, DataServiceCfgFile, InterStnSyncFile, LinkStation, OsRandom, ProjectCfgFile,
    RandomBytes, StationRecord, StnLinkSfAuthFile, StnLinkSfFile, MAX_CONTROL_STATION_ID,
    OPERATOR_STATION_ID, OPERATOR_TYPE,
};
use crate::project_mapping::manifest;

const PROJECT_CFG: &str = "ProjectCfg.cfg";
const DATA_SERVICE_CFG: &str = "DataServiceCfg.cfg";
const LINK_AUTH: &str = "Cfg/PrjStnLinkSfAuth.cfg";
const INTER_SYNC: &str = "Cfg/InterStnSync.cfg";

// ---------------------------------------------------------------------------------------------
// Read access
// ---------------------------------------------------------------------------------------------

/// Read access to a project: files by project-relative path (`/` separators).
pub trait ProjectFs {
    /// The raw on-disk bytes, or `None` if there is no such file.
    fn read(&self, rel: &str) -> Result<Option<Vec<u8>>>;
    fn dir_exists(&self, rel: &str) -> bool;
    /// Every file below directory `rel` (project-relative paths), empty if it does not exist.
    fn files_below(&self, rel: &str) -> Result<Vec<String>>;
}

/// A project directory on disk.
#[derive(Clone, Debug)]
pub struct DirFs(pub PathBuf);

impl DirFs {
    fn path(&self, rel: &str) -> PathBuf {
        rel.split('/')
            .filter(|part| !part.is_empty())
            .fold(self.0.clone(), |path, part| path.join(part))
    }
}

impl ProjectFs for DirFs {
    fn read(&self, rel: &str) -> Result<Option<Vec<u8>>> {
        match fs::read(self.path(rel)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => bail!("reading {rel}: {error}"),
        }
    }
    fn dir_exists(&self, rel: &str) -> bool {
        self.path(rel).is_dir()
    }
    fn files_below(&self, rel: &str) -> Result<Vec<String>> {
        fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
                if entry.file_type()?.is_dir() {
                    walk(&entry.path(), &name, out)?;
                } else {
                    out.push(name);
                }
            }
            Ok(())
        }
        let dir = self.path(rel);
        let mut out = Vec::new();
        if dir.is_dir() {
            walk(&dir, rel.trim_end_matches('/'), &mut out)?;
        }
        out.sort();
        Ok(out)
    }
}

/// An in-memory project (tests, dry runs).
#[derive(Clone, Debug, Default)]
pub struct MemFs {
    pub files: BTreeMap<String, Vec<u8>>,
    pub dirs: BTreeSet<String>,
}

impl MemFs {
    /// Build the in-memory project a plan would produce from an empty directory.
    pub fn from_plan(plan: &OperationPlan) -> Self {
        let mut mem = Self::default();
        mem.apply(plan);
        mem
    }
    /// Apply a plan to the in-memory project.
    pub fn apply(&mut self, plan: &OperationPlan) {
        for op in &plan.ops {
            match op {
                FsOp::MakeDir(rel) => {
                    self.dirs.insert(rel.clone());
                }
                FsOp::WriteFile { rel, bytes, .. } => {
                    self.files.insert(rel.clone(), bytes.clone());
                }
                FsOp::RemoveFile(rel) => {
                    self.files.remove(rel);
                }
                FsOp::RemoveDirAll(rel) => {
                    let prefix = format!("{rel}/");
                    self.files.retain(|name, _| !name.starts_with(&prefix));
                    self.dirs
                        .retain(|name| name != rel && !name.starts_with(&prefix));
                }
            }
        }
    }
}

impl ProjectFs for MemFs {
    fn read(&self, rel: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.files.get(rel).cloned())
    }
    fn dir_exists(&self, rel: &str) -> bool {
        let prefix = format!("{rel}/");
        self.dirs.contains(rel)
            || self.dirs.iter().any(|dir| dir.starts_with(&prefix))
            || self.files.keys().any(|name| name.starts_with(&prefix))
    }
    fn files_below(&self, rel: &str) -> Result<Vec<String>> {
        let prefix = format!("{}/", rel.trim_end_matches('/'));
        Ok(self
            .files
            .keys()
            .filter(|name| name.starts_with(&prefix))
            .cloned()
            .collect())
    }
}

// ---------------------------------------------------------------------------------------------
// Plans
// ---------------------------------------------------------------------------------------------

/// One file-system change, project-relative.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FsOp {
    MakeDir(String),
    /// `replaces: true` means a file must already exist there (it is rewritten).
    WriteFile {
        rel: String,
        #[serde(skip)]
        bytes: Vec<u8>,
        len: usize,
        replaces: bool,
    },
    RemoveFile(String),
    RemoveDirAll(String),
}

impl FsOp {
    fn write(rel: &str, bytes: Vec<u8>, replaces: bool) -> Self {
        let len = bytes.len();
        Self::WriteFile {
            rel: rel.to_owned(),
            bytes,
            len,
            replaces,
        }
    }
}

/// What an operation would do, and what is still unproven about it.
#[derive(Clone, Debug, Serialize)]
pub struct OperationPlan {
    pub operation: String,
    pub ops: Vec<FsOp>,
    pub warnings: Vec<String>,
    /// Always `false`: no operation here has been compared with a vendor-written reference save.
    pub verified_against_vendor: bool,
}

impl OperationPlan {
    fn new(operation: &str) -> Self {
        Self {
            operation: operation.to_owned(),
            ops: Vec::new(),
            warnings: vec![
                "not verified against the vendor tool: compare with a reference save before use"
                    .to_owned(),
            ],
            verified_against_vendor: false,
        }
    }
    fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }
    fn mkdir(&mut self, fs: &dyn ProjectFs, rel: &str) {
        if !fs.dir_exists(rel) && !self.ops.contains(&FsOp::MakeDir(rel.to_owned())) {
            self.ops.push(FsOp::MakeDir(rel.to_owned()));
        }
    }
    /// The last pending write of `rel`, for plans that touch a file twice.
    pub fn written(&self, rel: &str) -> Option<&[u8]> {
        self.ops.iter().rev().find_map(|op| match op {
            FsOp::WriteFile { rel: r, bytes, .. } if r == rel => Some(bytes.as_slice()),
            _ => None,
        })
    }
}

/// Clock, randomness and the new project path an operation works with.
pub struct OpContext<'a> {
    /// Unix seconds written into the modified (and, for a new project, created) time.
    pub now: u32,
    pub random: &'a mut dyn RandomBytes,
    /// Where the project will live; if it differs from the stored path, the path is rewritten
    /// and the dirty flag set, as the vendor does on open. `None` leaves the stored path alone.
    pub new_saved_path: Option<String>,
}

impl OpContext<'_> {
    pub fn system_time() -> u32 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as u32)
    }
}

/// A station to add.
#[derive(Clone, Debug)]
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct StationSpec {
    /// 0..=61 for control stations; the operator station is always 62.
    pub id: u8,
    /// `System/Info0.ini [CtlStnType]` code (100 UW500a ...) or 199 for the operator station.
    pub station_type: i32,
    pub name: String,
    pub comment: String,
    /// SNet base address (control stations, 1..=254); 0 for the operator station.
    pub snet_address: u8,
    /// 1 = single, 2 = redundant pair; 0 for the operator station.
    pub controllers: u32,
}

impl StationSpec {
    pub fn control(
        id: u8,
        station_type: i32,
        name: &str,
        snet_address: u8,
        controllers: u32,
    ) -> Self {
        Self {
            id,
            station_type,
            name: name.to_owned(),
            comment: String::new(),
            snet_address,
            controllers,
        }
    }
    pub fn operator(name: &str) -> Self {
        Self {
            id: OPERATOR_STATION_ID,
            station_type: OPERATOR_TYPE,
            name: name.to_owned(),
            comment: String::new(),
            snet_address: 0,
            controllers: 0,
        }
    }
    fn is_operator(&self) -> bool {
        self.station_type == OPERATOR_TYPE
    }
}

/// Folder name of station `id`: `Data01` for ID 0.
pub fn station_dir(id: u8) -> String {
    format!("Data{:02}", u32::from(id) + 1)
}

/// Sub-folders the vendor tool creates for a new station of `station_type`.
fn station_subdirs(station_type: i32) -> &'static [&'static str] {
    if station_type == OPERATOR_TYPE {
        &["rdb", "pic", "his", "device", "web"]
    } else {
        &["rdb", "apu"]
    }
}

fn validate_station(
    cfg: &ProjectCfgFile,
    spec: &StationSpec,
    plan: &mut OperationPlan,
) -> Result<StationRecord> {
    ensure!(
        !spec.name.trim().is_empty(),
        "station name must not be empty"
    );
    ensure!(
        cfg.station(spec.id).is_none(),
        "station ID {} is already in use",
        spec.id
    );
    for other in cfg.stations() {
        ensure!(
            other.name() != spec.name,
            "a station named {:?} already exists (ID {})",
            spec.name,
            other.id()
        );
    }
    if spec.is_operator() {
        ensure!(
            spec.id == OPERATOR_STATION_ID,
            "the operator station always has ID {OPERATOR_STATION_ID} (folder Data63)"
        );
        ensure!(
            spec.snet_address == 0 && spec.controllers == 0,
            "an operator station has no SNet address and no controllers"
        );
    } else {
        ensure!(
            crate::project_files::is_control_type(spec.station_type),
            "station type {} is neither a control station (100..=198) nor the operator station (199)",
            spec.station_type
        );
        ensure!(
            spec.id <= MAX_CONTROL_STATION_ID,
            "control station IDs are 0..={MAX_CONTROL_STATION_ID}"
        );
        ensure!(
            matches!(spec.controllers, 1 | 2),
            "controllers must be 1 (single) or 2 (redundant pair), not {}",
            spec.controllers
        );
        ensure!(
            spec.snet_address != 0,
            "a control station needs a non-zero SNet base address"
        );
        let first = u16::from(spec.snet_address);
        let last = first + spec.controllers as u16 - 1;
        ensure!(last <= 254, "SNet addresses {first}..{last} exceed 254");
        for other in cfg.stations().iter().filter(|s| !s.is_operator()) {
            let start = other.snet_address();
            let end = start + other.controllers();
            ensure!(
                u32::from(last) < start || end <= u32::from(first),
                "SNet addresses {first}..{last} overlap station {:?} ({start}..{})",
                other.name(),
                end.saturating_sub(1)
            );
        }
        plan.warn(
            "SNet address range check is snet's own (the vendor dialog's rule is not established)",
        );
    }
    StationRecord::new(
        spec.id,
        spec.station_type,
        &spec.name,
        &spec.comment,
        spec.snet_address,
        spec.controllers,
    )
}

fn load_cfg(fs: &dyn ProjectFs) -> Result<(ProjectCfgFile, Vec<u8>)> {
    let raw = fs
        .read(PROJECT_CFG)?
        .context("not a UWin project: ProjectCfg.cfg is missing")?;
    let cfg = ProjectCfgFile::parse(&plain_of(&raw)?).context("ProjectCfg.cfg")?;
    Ok((cfg, raw))
}

fn link_stations(cfg: &ProjectCfgFile) -> Vec<LinkStation> {
    cfg.stations()
        .iter()
        .filter(|s| !s.is_operator() && s.id() <= i32::from(MAX_CONTROL_STATION_ID))
        .map(|s| LinkStation {
            id: s.id() as u8,
            snet_base: s.snet_address() as u8,
            controllers: s.controllers() as u8,
        })
        .collect()
}

/// Record a save of `ProjectCfg.cfg`: modified time, save counter, dirty flag, stored path.
fn touch_cfg(cfg: &mut ProjectCfgFile, ctx: &OpContext, plan: &mut OperationPlan) -> Result<()> {
    cfg.set_modified(ctx.now);
    cfg.set_save_counter(cfg.save_counter().wrapping_add(1));
    cfg.set_dirty_flag(1);
    if let Some(path) = &ctx.new_saved_path {
        if cfg.saved_path() != *path {
            cfg.set_saved_path(path)?;
        }
    }
    plan.warn(
        "save counter (+0x00) is incremented by one; the vendor takes it from its module-version \
         service, so the exact value after a real save is unverified",
    );
    Ok(())
}

fn write_cfg(plan: &mut OperationPlan, cfg: &ProjectCfgFile, template_raw: &[u8]) -> Result<()> {
    let bytes = repack_like(template_raw, &cfg.to_bytes())?;
    plan.ops.push(FsOp::write(PROJECT_CFG, bytes, true));
    Ok(())
}

/// Plan the link-auth table and `StnLinkSf.cfg` of one control station after a change.
fn plan_link_files(
    fs: &dyn ProjectFs,
    plan: &mut OperationPlan,
    cfg: &ProjectCfgFile,
    changed_station: Option<u8>,
    random: &mut dyn RandomBytes,
) -> Result<()> {
    let stations = link_stations(cfg);
    let project_id = cfg.project_id();
    match fs.read(LINK_AUTH)? {
        Some(raw) => {
            let mut table = StnLinkSfAuthFile::parse(&plain_of(&raw)?).context(LINK_AUTH)?;
            if table.project_id() != project_id {
                plan.warn(format!(
                    "{LINK_AUTH} carries project ID {:#018x}, not this project's; left untouched",
                    table.project_id()
                ));
            } else {
                table.rebuild_entries(project_id, &stations);
                plan.ops.push(FsOp::write(
                    LINK_AUTH,
                    repack_like(&raw, &table.to_bytes())?,
                    true,
                ));
            }
        }
        None => {
            if !stations.is_empty() {
                plan.mkdir(fs, "Cfg");
                let table = StnLinkSfAuthFile::new(project_id, &stations);
                plan.ops.push(FsOp::write(
                    LINK_AUTH,
                    new_container(&table.to_bytes(), random)?,
                    false,
                ));
                plan.warn(format!(
                    "{LINK_AUTH} did not exist; created with the default matrix (the vendor creates \
                     it the first time a station's hardware configuration is saved)"
                ));
            }
        }
    }
    if let Some(id) = changed_station {
        let dir = station_dir(id);
        let rel = format!("{dir}/cfg/StnLinkSf.cfg");
        if fs.read(&rel)?.is_none() {
            plan.mkdir(fs, &format!("{dir}/cfg"));
            let file = StnLinkSfFile::new_empty(project_id, id).to_bytes();
            let hash = crc_companion(&file);
            plan.ops.push(FsOp::write(&rel, file, false));
            plan.ops.push(FsOp::write(
                &companion_path(&rel).expect("StnLinkSf has a .hash"),
                hash.to_vec(),
                false,
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// add_station
// ---------------------------------------------------------------------------------------------

/// Plan adding a station.
///
/// Vendor behaviour: create `DataNN` (an existing folder
/// is accepted) and its sub-folders (`rdb`, `apu` for a control station; `rdb`, `pic`, `his`,
/// `device`, `web` for the operator station), fill the 0x94-byte slot, count + 1, dirty flag,
/// work mode 1 (run). snet adds, for control stations, what the next hardware-configuration save
/// would generate: the station's entry in `Cfg/PrjStnLinkSfAuth.cfg` and an empty
/// `DataNN/cfg/StnLinkSf.cfg` + `.hash`. No point table, hardware design or algorithm file is
/// created: the vendor editors create those on first use.
pub fn plan_add_station(
    fs: &dyn ProjectFs,
    spec: &StationSpec,
    ctx: &mut OpContext,
) -> Result<OperationPlan> {
    let mut plan = OperationPlan::new("add_station");
    let (mut cfg, raw) = load_cfg(fs)?;
    let record = validate_station(&cfg, spec, &mut plan)?;
    let dir = station_dir(spec.id);
    if fs.dir_exists(&dir) {
        plan.warn(format!(
            "folder {dir} already exists; kept as is and only missing sub-folders are created (the \
             vendor accepts an existing folder; an operator station's folder survives its deletion)"
        ));
    }
    plan.mkdir(fs, &dir);
    for sub in station_subdirs(spec.station_type) {
        plan.mkdir(fs, &format!("{dir}/{sub}"));
    }
    cfg.set_station(&record)?;
    touch_cfg(&mut cfg, ctx, &mut plan)?;
    write_cfg(&mut plan, &cfg, &raw)?;
    if !spec.is_operator() {
        plan_link_files(fs, &mut plan, &cfg, Some(spec.id), ctx.random)?;
    }
    plan.warn(format!(
        "{dir} holds only folders (plus StnLinkSf.cfg for a control station): point tables, \
         DesignIO.cfg and algorithm files are created by the vendor editors, or by snet's own \
         editors, when first used"
    ));
    Ok(plan)
}

// ---------------------------------------------------------------------------------------------
// remove_station
// ---------------------------------------------------------------------------------------------

/// Options of [`plan_remove_station`].
#[derive(Clone, Copy, Debug, Default)]
pub struct RemoveOptions {
    /// Also delete the operator station's folder. The vendor leaves `Data63` in place
    /// (only the folder of control stations is deleted).
    pub delete_operator_folder: bool,
}

/// Plan removing a station.
///
/// Vendor behaviour: a control station's whole `DataNN` folder is deleted ("all files in
/// the station folder will be deleted"); an operator station's folder is kept. The slot is
/// zeroed to a free record, count - 1, dirty flag. snet additionally refreshes the link-auth
/// table (entry removed, its matrix row and column cleared) so the ID can be reused cleanly.
pub fn plan_remove_station(
    fs: &dyn ProjectFs,
    id: u8,
    options: RemoveOptions,
    ctx: &mut OpContext,
) -> Result<OperationPlan> {
    let mut plan = OperationPlan::new("remove_station");
    let (mut cfg, raw) = load_cfg(fs)?;
    let station = cfg
        .station(id)
        .with_context(|| format!("no station with ID {id}"))?;
    let dir = station_dir(id);
    if station.is_operator() && !options.delete_operator_folder {
        plan.warn(format!(
            "{dir} is kept, as the vendor does for an operator station; it still holds this \
             station's pictures, history and database"
        ));
    } else if fs.dir_exists(&dir) {
        let files = fs.files_below(&dir)?;
        plan.warn(format!(
            "{} file(s) under {dir} will be deleted; nothing is recoverable from the copy",
            files.len()
        ));
        plan.ops.push(FsOp::RemoveDirAll(dir.clone()));
    }
    cfg.clear_station(id)?;
    touch_cfg(&mut cfg, ctx, &mut plan)?;
    write_cfg(&mut plan, &cfg, &raw)?;
    if !station.is_operator() {
        if let Some(raw_table) = fs.read(LINK_AUTH)? {
            let mut table = StnLinkSfAuthFile::parse(&plain_of(&raw_table)?).context(LINK_AUTH)?;
            if table.project_id() == cfg.project_id() {
                let referenced = table
                    .cross_links()
                    .iter()
                    .filter(|(row, column, _)| *row == id || *column == id)
                    .count();
                table.clear_links_of(id);
                table.rebuild_entries(cfg.project_id(), &link_stations(&cfg));
                plan.ops.push(FsOp::write(
                    LINK_AUTH,
                    repack_like(&raw_table, &table.to_bytes())?,
                    true,
                ));
                if referenced > 0 {
                    plan.warn(format!(
                        "{referenced} cross-station authorisation(s) of station {id} were cleared in \
                         {LINK_AUTH}"
                    ));
                }
            } else {
                plan.warn(format!(
                    "{LINK_AUTH} belongs to another project ID; left untouched"
                ));
            }
        }
        plan.warn(
            "points in other stations that reference this station (inter-station reads/writes) \
             are not checked or rewritten",
        );
    }
    Ok(plan)
}

// ---------------------------------------------------------------------------------------------
// rename
// ---------------------------------------------------------------------------------------------

/// Plan changing the project's name and/or comment (the vendor's "project properties").
///
/// Only `ProjectCfg.cfg` carries the name (a scan of both sample projects finds it nowhere
/// else). The project *folder* is not part of the project: it is whatever directory the plan is
/// applied to, and the vendor's project list (`ProjectList.dat` in the install folder) is not
/// touched.
pub fn plan_rename_project(
    fs: &dyn ProjectFs,
    name: Option<&str>,
    comment: Option<&str>,
    ctx: &mut OpContext,
) -> Result<OperationPlan> {
    ensure!(
        name.is_some() || comment.is_some(),
        "nothing to rename: give a name and/or a comment"
    );
    let mut plan = OperationPlan::new("rename_project");
    let (mut cfg, raw) = load_cfg(fs)?;
    if let Some(name) = name {
        ensure!(!name.trim().is_empty(), "project name must not be empty");
        cfg.set_name(name)?;
    }
    if let Some(comment) = comment {
        cfg.set_comment(comment)?;
    }
    touch_cfg(&mut cfg, ctx, &mut plan)?;
    write_cfg(&mut plan, &cfg, &raw)?;
    Ok(plan)
}

/// Plan renaming a station and/or changing its comment (the vendor's "edit station", which
/// cannot change ID or type).
///
/// The name lives in the `ProjectCfg.cfg` slot and in the copy at the start of a control
/// station's `cfg/DesignIO.cfg` (offset 0x08, with its `.hash`). Point tags such as `CS1_...`
/// are free text and are not renamed.
pub fn plan_rename_station(
    fs: &dyn ProjectFs,
    id: u8,
    name: Option<&str>,
    comment: Option<&str>,
    ctx: &mut OpContext,
) -> Result<OperationPlan> {
    ensure!(
        name.is_some() || comment.is_some(),
        "nothing to rename: give a name and/or a comment"
    );
    let mut plan = OperationPlan::new("rename_station");
    let (mut cfg, raw) = load_cfg(fs)?;
    let mut record = cfg
        .station(id)
        .with_context(|| format!("no station with ID {id}"))?;
    let old_name = record.name();
    if let Some(new_name) = name {
        ensure!(
            !new_name.trim().is_empty(),
            "station name must not be empty"
        );
        for other in cfg.stations() {
            ensure!(
                other.id() == i32::from(id) || other.name() != new_name,
                "a station named {new_name:?} already exists (ID {})",
                other.id()
            );
        }
        record.set_name(new_name)?;
    }
    if let Some(comment) = comment {
        record.set_comment(comment)?;
    }
    cfg.set_station(&record)?;
    touch_cfg(&mut cfg, ctx, &mut plan)?;
    write_cfg(&mut plan, &cfg, &raw)?;

    if let (Some(new_name), false) = (name, record.is_operator()) {
        let rel = format!("{}/cfg/DesignIO.cfg", station_dir(id));
        if let Some(design_raw) = fs.read(&rel)? {
            let mut design = plain_of(&design_raw)?;
            ensure!(design.len() >= 0x28, "{rel} is too short");
            let stored = {
                let field = &design[0x08..0x28];
                let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
                encoding_rs::GBK.decode(&field[..end]).0.into_owned()
            };
            if stored == old_name {
                let (encoded, _, bad) = encoding_rs::GBK.encode(new_name);
                ensure!(
                    !bad && encoded.len() < 0x20,
                    "station name does not fit {rel}"
                );
                design[0x08..0x28].fill(0);
                design[0x08..0x08 + encoded.len()].copy_from_slice(&encoded);
                let hash_rel = companion_path(&rel).expect("DesignIO has a .hash");
                if let Some(hash) = fs.read(&hash_rel)? {
                    ensure!(
                        hash == crc_companion(&design_raw),
                        "{hash_rel} does not match {rel}; refusing to rewrite either"
                    );
                    let new_raw = repack_like(&design_raw, &design)?;
                    plan.ops.push(FsOp::write(
                        &hash_rel,
                        crc_companion(&new_raw).to_vec(),
                        true,
                    ));
                    plan.ops.push(FsOp::write(&rel, new_raw, true));
                } else {
                    plan.ops
                        .push(FsOp::write(&rel, repack_like(&design_raw, &design)?, true));
                }
            } else {
                plan.warn(format!(
                    "{rel} names the station {stored:?}, not {old_name:?}; left untouched"
                ));
            }
        } else {
            plan.warn(format!(
                "{rel} does not exist; only ProjectCfg.cfg was renamed"
            ));
        }
    }
    Ok(plan)
}

// ---------------------------------------------------------------------------------------------
// new_project
// ---------------------------------------------------------------------------------------------

/// A file carried over from a template project (never generated by snet): its decrypted content,
/// whether it is stored as an encrypted container, and whether it gets a `.hash`/`_c.db`.
#[derive(Clone, Debug)]
pub struct TemplateAsset {
    pub rel: String,
    pub plain: Vec<u8>,
    pub encrypted: bool,
    pub hash_companion: bool,
}

/// Root-level files the vendor creates lazily (first use of an editor) and that carry no
/// project-specific content beyond the ID stamp.
pub const LAZY_ROOT_FILES: &[&str] = &[
    "Cfg/Odb/General.cfg",
    "Cfg/Ft.cfg",
    "Event/CtlSys.st",
    "VSConfig.dat",
    "Cfg/struct.tmp",
];

impl TemplateAsset {
    /// Read `rels` from a project directory (read-only), keeping the missing ones out.
    pub fn harvest(root: &Path, rels: &[&str]) -> Result<Vec<Self>> {
        let fs = DirFs(root.to_path_buf());
        let mut assets = Vec::new();
        for rel in rels {
            let Some(raw) = fs.read(rel)? else { continue };
            let hash_companion = companion_path(rel)
                .map(|c| fs.read(&c))
                .transpose()?
                .flatten()
                .is_some();
            assets.push(Self {
                rel: (*rel).to_owned(),
                plain: plain_of(&raw).with_context(|| rel.to_string())?,
                encrypted: is_container(&raw),
                hash_companion,
            });
        }
        Ok(assets)
    }
}

/// Description of a project to generate.
#[derive(Clone, Debug)]
pub struct ProjectTemplate {
    pub name: String,
    pub comment: String,
    /// `ProjectCfg` type byte at record `+0x179` (0 in both samples).
    pub project_type: u8,
    /// High half of the project ID; `None` draws it from the context's randomness. (The vendor
    /// uses the first four bytes of the machine's network adapter address, else `rand()`.)
    pub id_high: Option<u32>,
    pub stations: Vec<StationSpec>,
    /// Write the link-auth table and each control station's `StnLinkSf.cfg`.
    pub link_files: bool,
    /// Write the 32-byte header-only `Cfg/InterStnSync.cfg`.
    pub inter_stn_sync: bool,
    pub assets: Vec<TemplateAsset>,
}

impl ProjectTemplate {
    /// A project with one UW500a control station (`CS1`, SNet 4, redundant) and the operator
    /// station `OS`, the shape of the sample projects.
    pub fn single_station(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            comment: String::new(),
            project_type: 0,
            id_high: None,
            stations: vec![
                StationSpec::control(0, 100, "CS1", 4, 2),
                StationSpec::operator("OS"),
            ],
            link_files: true,
            inter_stn_sync: false,
            assets: Vec::new(),
        }
    }
}

/// Plan a new project. The plan is complete: apply it with `source = None`.
///
/// Vendor behaviour: the tool writes only `ProjectCfg.cfg` and
/// `DataServiceCfg.cfg` plus the station folders; everything else appears when an editor first
/// needs it. The optional parts (link files, header-only `InterStnSync.cfg`, template assets
/// stamped with the new project ID) are snet additions that mimic that later state.
pub fn plan_new_project(template: &ProjectTemplate, ctx: &mut OpContext) -> Result<OperationPlan> {
    ensure!(
        !template.name.trim().is_empty(),
        "project name must not be empty"
    );
    let mut plan = OperationPlan::new("new_project");
    let high = match template.id_high {
        Some(high) => high,
        None => {
            let mut bytes = [0u8; 4];
            ctx.random.fill(&mut bytes);
            let high = u32::from_le_bytes(bytes);
            if high == 0 || high == u32::MAX {
                0x5A5A_5A5A
            } else {
                high
            }
        }
    };
    let project_id = u64::from(high) << 32 | u64::from(ctx.now);
    let mut cfg = ProjectCfgFile::new_project(
        &template.name,
        &template.comment,
        template.project_type,
        project_id,
        ctx.now,
        ctx.new_saved_path.as_deref().unwrap_or(""),
    )?;
    let mut specs = template.stations.clone();
    specs.sort_by_key(|spec| spec.id);
    for spec in &specs {
        let record = validate_station(&cfg, spec, &mut plan)?;
        cfg.set_station(&record)?;
    }
    let empty = MemFs::default();
    plan.ops.push(FsOp::write(
        PROJECT_CFG,
        new_container(&cfg.to_bytes(), ctx.random)?,
        false,
    ));
    plan.ops.push(FsOp::write(
        DATA_SERVICE_CFG,
        new_container(&DataServiceCfgFile::new_default().to_bytes(), ctx.random)?,
        false,
    ));
    for spec in &specs {
        let dir = station_dir(spec.id);
        plan.mkdir(&empty, &dir);
        for sub in station_subdirs(spec.station_type) {
            plan.mkdir(&empty, &format!("{dir}/{sub}"));
        }
    }
    if template.link_files {
        let stations = link_stations(&cfg);
        if !stations.is_empty() {
            plan.mkdir(&empty, "Cfg");
            plan.ops.push(FsOp::write(
                LINK_AUTH,
                new_container(
                    &StnLinkSfAuthFile::new(project_id, &stations).to_bytes(),
                    ctx.random,
                )?,
                false,
            ));
            for station in &stations {
                let rel = format!("{}/cfg/StnLinkSf.cfg", station_dir(station.id));
                plan.mkdir(&empty, &format!("{}/cfg", station_dir(station.id)));
                let file = StnLinkSfFile::new_empty(project_id, station.id).to_bytes();
                let hash = crc_companion(&file).to_vec();
                plan.ops.push(FsOp::write(&rel, file, false));
                plan.ops.push(FsOp::write(
                    &companion_path(&rel).expect("StnLinkSf has a .hash"),
                    hash,
                    false,
                ));
            }
        }
    }
    if template.inter_stn_sync {
        plan.mkdir(&empty, "Cfg");
        plan.ops.push(FsOp::write(
            INTER_SYNC,
            new_container(
                &InterStnSyncFile::new_empty(project_id).to_bytes(),
                ctx.random,
            )?,
            false,
        ));
    }
    for asset in &template.assets {
        ensure!(
            !plan
                .ops
                .iter()
                .any(|op| matches!(op, FsOp::WriteFile { rel, .. } if *rel == asset.rel)),
            "template asset {} duplicates a generated file",
            asset.rel
        );
        let mut plain = asset.plain.clone();
        if crate::project_files::project_id_offsets(&asset.rel).is_some() {
            stamp_project_id(&asset.rel, &mut plain, project_id)?;
        } else {
            plan.warn(format!(
                "{} carries no known project-ID field; copied unchanged",
                asset.rel
            ));
        }
        if let Some((parent, _)) = asset.rel.rsplit_once('/') {
            let mut path = String::new();
            for part in parent.split('/') {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(part);
                plan.mkdir(&empty, &path);
            }
        }
        let on_disk = if asset.encrypted {
            new_container(&plain, ctx.random)?
        } else {
            plain
        };
        if asset.hash_companion {
            if let Some(companion) = companion_path(&asset.rel) {
                plan.ops.push(FsOp::write(
                    &companion,
                    crc_companion(&on_disk).to_vec(),
                    false,
                ));
            }
        }
        plan.ops.push(FsOp::write(&asset.rel, on_disk, false));
    }
    plan.warn(
        "the project ID's high half is random unless the template fixes it (the vendor uses the \
         machine's adapter address)",
    );
    plan.warn(
        "DataServiceCfg.cfg uses the content of the sample projects (role 1, 0xFF filler); the \
         vendor's own initial buffer only sets the role dword",
    );
    plan.warn(
        "no user accounts: the user-file block of ProjectCfg.cfg is empty, so the first login \
         happens on a project without accounts",
    );
    Ok(plan)
}

// ---------------------------------------------------------------------------------------------
// Applying a plan
// ---------------------------------------------------------------------------------------------

/// What [`apply_plan`] did.
#[derive(Clone, Debug, Serialize)]
pub struct ApplyReport {
    pub output: PathBuf,
    pub written_files: Vec<String>,
    pub made_dirs: Vec<String>,
    pub removed_dirs: Vec<String>,
    pub removed_files: Vec<String>,
    pub verified_against_vendor: bool,
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let dest = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir(&dest)?;
            copy_tree(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

fn native(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|part| !part.is_empty())
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

/// Apply `plan` to a copy of `source` (or to an empty directory when `source` is `None`) and
/// publish it as the new directory `output`.
///
/// `output` must not exist and must lie outside `source`. The copy is staged next to `output`,
/// every written file is read back and compared, the source's manifest is compared before and
/// after, and only then is the staging directory renamed. A failure leaves nothing behind.
pub fn apply_plan(
    plan: &OperationPlan,
    source: Option<&Path>,
    output: &Path,
) -> Result<ApplyReport> {
    ensure!(
        !output.exists(),
        "output already exists; the source and existing directories are never overwritten"
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .context("output's parent directory must exist")?;
    let source = source.map(Path::canonicalize).transpose()?;
    if let Some(source) = &source {
        ensure!(
            !parent.starts_with(source),
            "output must be outside the source project"
        );
        ensure!(
            source.join(PROJECT_CFG).is_file(),
            "not a UWin project directory"
        );
    }
    let output = parent.join(output.file_name().context("output must name a directory")?);
    let staging = parent.join(format!(".snet-skel-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&staging)?;

    let result = (|| -> Result<ApplyReport> {
        let source_manifest = source.as_deref().map(manifest).transpose()?;
        if let Some(source) = &source {
            copy_tree(source, &staging)?;
            ensure!(
                manifest(&staging)? == *source_manifest.as_ref().expect("manifest"),
                "the copy differs from the source; stop UWin and retry"
            );
        }
        let mut report = ApplyReport {
            output: output.clone(),
            written_files: Vec::new(),
            made_dirs: Vec::new(),
            removed_dirs: Vec::new(),
            removed_files: Vec::new(),
            verified_against_vendor: false,
        };
        for op in &plan.ops {
            match op {
                FsOp::MakeDir(rel) => {
                    fs::create_dir_all(native(&staging, rel))?;
                    report.made_dirs.push(rel.clone());
                }
                FsOp::WriteFile {
                    rel,
                    bytes,
                    replaces,
                    ..
                } => {
                    let path = native(&staging, rel);
                    ensure!(
                        path.is_file() == *replaces,
                        "{rel}: plan expected the file to {}exist",
                        if *replaces { "" } else { "not " }
                    );
                    if let Some(dir) = path.parent() {
                        fs::create_dir_all(dir)?;
                    }
                    fs::write(&path, bytes)?;
                    report.written_files.push(rel.clone());
                }
                FsOp::RemoveFile(rel) => {
                    fs::remove_file(native(&staging, rel))?;
                    report.removed_files.push(rel.clone());
                }
                FsOp::RemoveDirAll(rel) => {
                    let path = native(&staging, rel);
                    ensure!(path.is_dir(), "{rel}: directory to remove is missing");
                    fs::remove_dir_all(path)?;
                    report.removed_dirs.push(rel.clone());
                }
            }
        }
        // Read back every file the plan wrote.
        for op in &plan.ops {
            if let FsOp::WriteFile { rel, bytes, .. } = op {
                ensure!(
                    fs::read(native(&staging, rel))? == *bytes,
                    "{rel} reads back differently from what was written"
                );
            }
        }
        if let Some(source_manifest) = &source_manifest {
            ensure!(
                manifest(source.as_deref().expect("source"))? == *source_manifest,
                "the source changed during the operation"
            );
            // Nothing outside the plan may differ from the source.
            let touched: BTreeSet<PathBuf> = plan
                .ops
                .iter()
                .filter_map(|op| match op {
                    FsOp::WriteFile { rel, .. } | FsOp::RemoveFile(rel) => {
                        Some(native(Path::new(""), rel))
                    }
                    _ => None,
                })
                .collect();
            let removed_dirs: Vec<PathBuf> = plan
                .ops
                .iter()
                .filter_map(|op| match op {
                    FsOp::RemoveDirAll(rel) => Some(native(Path::new(""), rel)),
                    _ => None,
                })
                .collect();
            let after = manifest(&staging)?;
            for (path, hash) in source_manifest {
                if touched.contains(path) || removed_dirs.iter().any(|dir| path.starts_with(dir)) {
                    continue;
                }
                ensure!(
                    after.get(path) == Some(hash),
                    "{} differs from the source but is not part of the plan",
                    path.display()
                );
            }
        }
        ensure!(!output.exists(), "output appeared during the operation");
        Ok(report)
    })();
    match result {
        Ok(report) => {
            fs::rename(&staging, &output).inspect_err(|_| {
                let _ = fs::remove_dir_all(&staging);
            })?;
            Ok(report)
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            Err(error)
        }
    }
}

/// Convenience for callers with nothing special: system clock and OS randomness.
pub fn with_default_context<T>(
    new_saved_path: Option<String>,
    run: impl FnOnce(&mut OpContext) -> Result<T>,
) -> Result<T> {
    let mut random = OsRandom;
    let mut ctx = OpContext {
        now: OpContext::system_time(),
        random: &mut random,
        new_saved_path,
    };
    run(&mut ctx)
}

// ---------------------------------------------------------------------------------------------
// Read-only round-trip survey
// ---------------------------------------------------------------------------------------------

/// Result of re-serialising one in-scope file in memory.
#[derive(Clone, Debug, Serialize)]
pub struct FileCheck {
    pub rel: String,
    pub on_disk_bytes: usize,
    pub encrypted: bool,
    /// Wire algorithm ID of each wrapped block (1 = AES-128); empty for plain files.
    pub block_algorithms: Vec<u8>,
    /// Decrypted content equals the typed model's serialisation (or, for opaque files, itself).
    pub plain_round_trip: bool,
    /// Re-packing the unchanged plaintext reproduces the on-disk bytes exactly.
    pub repack_identical: bool,
    /// The file carries the project ID at the documented offset(s) and it matches; `None` if the
    /// file has no ID field.
    pub project_id_matches: Option<bool>,
    /// The `.hash` / `_c.db` next to it matches the CRC-32 of the file; `None` if there is none.
    pub companion_matches: Option<bool>,
    pub typed_model: &'static str,
}

const SURVEY_ROOT_FILES: &[&str] = &[
    "ProjectCfg.cfg",
    "DataServiceCfg.cfg",
    "Cfg/PrjStnLinkSfAuth.cfg",
    "Cfg/InterStnSync.cfg",
    "Cfg/Ft.cfg",
    "Cfg/Odb/General.cfg",
    "Cfg/struct.tmp",
    "Event/CtlSys.st",
    "VSConfig.dat",
    "CurInfo.prop",
];
const SURVEY_STATION_FILES: &[&str] = &[
    "cfg/StnLinkSf.cfg",
    "cfg/CfgPos.cfg",
    "cfg/DesignIO.cfg",
    "web/WebSvrCfg.dat",
    "his/hdb.cfg",
];

/// Re-serialise every in-scope file of a project directory in memory and compare (read-only).
pub fn survey_in_scope_files(root: &Path) -> Result<Vec<FileCheck>> {
    let fs = DirFs(root.to_path_buf());
    let (cfg, _) = load_cfg(&fs)?;
    let project_id = cfg.project_id();
    let mut rels: Vec<String> = SURVEY_ROOT_FILES.iter().map(|s| (*s).to_owned()).collect();
    for station in cfg.stations() {
        let dir = station_dir(station.id() as u8);
        rels.extend(SURVEY_STATION_FILES.iter().map(|f| format!("{dir}/{f}")));
    }
    let mut checks = Vec::new();
    for rel in rels {
        let Some(raw) = fs.read(&rel)? else { continue };
        let plain = plain_of(&raw).with_context(|| rel.clone())?;
        let encrypted = is_container(&raw);
        let (typed_model, modelled) = match rel.as_str() {
            "ProjectCfg.cfg" => ("ProjectCfgFile", ProjectCfgFile::parse(&plain)?.to_bytes()),
            "DataServiceCfg.cfg" => (
                "DataServiceCfgFile",
                DataServiceCfgFile::parse(&plain)?.to_bytes(),
            ),
            "Cfg/PrjStnLinkSfAuth.cfg" => (
                "StnLinkSfAuthFile",
                StnLinkSfAuthFile::parse(&plain)?.to_bytes(),
            ),
            "Cfg/InterStnSync.cfg" => (
                "InterStnSyncFile",
                InterStnSyncFile::parse(&plain)?.to_bytes(),
            ),
            r if r.ends_with("/cfg/StnLinkSf.cfg") => {
                ("StnLinkSfFile", StnLinkSfFile::parse(&plain)?.to_bytes())
            }
            _ => ("opaque", plain.clone()),
        };
        let repack_identical = repack_like(&raw, &plain).is_ok_and(|packed| packed == raw);
        let project_id_matches = crate::project_files::project_id_offsets(&rel).map(|offsets| {
            offsets
                .iter()
                .all(|&at| plain.len() >= at + 8 && plain[at..at + 8] == project_id.to_le_bytes())
        });
        let companion_matches = companion_path(&rel)
            .map(|c| fs.read(&c))
            .transpose()?
            .flatten()
            .map(|stored| stored == crc_companion(&raw));
        checks.push(FileCheck {
            on_disk_bytes: raw.len(),
            encrypted,
            block_algorithms: if encrypted {
                crate::blackbox::project_file_block_algorithms(&raw)?
            } else {
                Vec::new()
            },
            plain_round_trip: modelled == plain,
            repack_identical,
            project_id_matches,
            companion_matches,
            typed_model,
            rel,
        });
    }
    Ok(checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_files::SeededRandom;

    fn ctx(random: &mut SeededRandom, now: u32) -> OpContext<'_> {
        OpContext {
            now,
            random,
            new_saved_path: None,
        }
    }

    fn template() -> ProjectTemplate {
        let mut template = ProjectTemplate::single_station("Demo");
        template.id_high = Some(0x0BAD_F00D);
        template.assets = vec![
            TemplateAsset {
                rel: "Cfg/Odb/General.cfg".into(),
                plain: vec![0; 64],
                encrypted: false,
                hash_companion: false,
            },
            TemplateAsset {
                rel: "Cfg/Ft.cfg".into(),
                plain: vec![9; 5000],
                encrypted: true,
                hash_companion: false,
            },
        ];
        template.inter_stn_sync = true;
        template
    }

    fn new_demo() -> (MemFs, u32) {
        let mut random = SeededRandom(1);
        let plan = plan_new_project(&template(), &mut ctx(&mut random, 1_700_000_000)).unwrap();
        (MemFs::from_plan(&plan), 1_700_000_000)
    }

    fn cfg_of(fs: &MemFs) -> ProjectCfgFile {
        load_cfg(fs).unwrap().0
    }

    #[test]
    fn new_project_lays_out_the_expected_files() {
        let mut random = SeededRandom(1);
        let plan = plan_new_project(&template(), &mut ctx(&mut random, 1_700_000_000)).unwrap();
        assert!(!plan.verified_against_vendor);
        assert!(plan.warnings[0].contains("not verified"));
        let fs = MemFs::from_plan(&plan);
        let id = 0x0BAD_F00D_0000_0000u64 | 1_700_000_000;
        let cfg = cfg_of(&fs);
        assert_eq!(cfg.project_id(), id);
        assert_eq!(cfg.name(), "Demo");
        assert_eq!(cfg.station_count_field(), 2);
        for dir in [
            "Data01/rdb",
            "Data01/apu",
            "Data63/rdb",
            "Data63/pic",
            "Data63/his",
            "Data63/device",
            "Data63/web",
            "Cfg",
            "Cfg/Odb",
            "Data01/cfg",
        ] {
            assert!(fs.dir_exists(dir), "{dir}");
        }
        assert!(!fs.dir_exists("Data01/pic"));
        for file in [
            "ProjectCfg.cfg",
            "DataServiceCfg.cfg",
            "Cfg/PrjStnLinkSfAuth.cfg",
            "Cfg/InterStnSync.cfg",
            "Cfg/Ft.cfg",
            "Cfg/Odb/General.cfg",
            "Data01/cfg/StnLinkSf.cfg",
            "Data01/cfg/StnLinkSf.cfg.hash",
        ] {
            assert!(fs.files.contains_key(file), "{file}");
        }
        assert!(!fs.files.contains_key("Data63/cfg/StnLinkSf.cfg"));
        // encrypted files decrypt to their model, plain ones are plain
        assert!(is_container(&fs.files["ProjectCfg.cfg"]));
        assert!(!is_container(&fs.files["Data01/cfg/StnLinkSf.cfg"]));
        let table = StnLinkSfAuthFile::parse(&plain_of(&fs.files[LINK_AUTH]).unwrap()).unwrap();
        assert_eq!(table.project_id(), id);
        assert_eq!(table.entry(0).unwrap().snet_base, 4);
        assert_eq!(table.control_station_count(), 1);
        let link = StnLinkSfFile::parse(&fs.files["Data01/cfg/StnLinkSf.cfg"]).unwrap();
        assert_eq!((link.project_id(), link.station_id()), (id, 0));
        assert_eq!(
            fs.files["Data01/cfg/StnLinkSf.cfg.hash"],
            crc_companion(&fs.files["Data01/cfg/StnLinkSf.cfg"])
        );
        // the stamped assets carry the new ID
        let general = &fs.files["Cfg/Odb/General.cfg"];
        assert_eq!(general[..8], id.to_le_bytes());
        let ft = plain_of(&fs.files["Cfg/Ft.cfg"]).unwrap();
        assert_eq!(ft[8..16], id.to_le_bytes());
        let sync = InterStnSyncFile::parse(&plain_of(&fs.files[INTER_SYNC]).unwrap()).unwrap();
        assert_eq!(sync.project_id(), id);
    }

    #[test]
    fn new_project_is_reproducible_with_the_same_seed() {
        let make = || {
            let mut random = SeededRandom(5);
            plan_new_project(&template(), &mut ctx(&mut random, 1_700_000_000)).unwrap()
        };
        let (a, b) = (make(), make());
        assert_eq!(a.ops, b.ops);
    }

    #[test]
    fn new_project_rejects_bad_stations() {
        let mut random = SeededRandom(1);
        let mut bad = template();
        bad.stations
            .push(StationSpec::control(0, 100, "Dup", 10, 2));
        assert!(
            plan_new_project(&bad, &mut ctx(&mut random, 1)).is_err(),
            "duplicate id"
        );
        let mut bad = template();
        bad.stations
            .push(StationSpec::control(1, 100, "CS1", 10, 2));
        assert!(
            plan_new_project(&bad, &mut ctx(&mut random, 1)).is_err(),
            "duplicate name"
        );
        let mut bad = template();
        bad.stations.push(StationSpec::control(1, 100, "B", 5, 2));
        assert!(
            plan_new_project(&bad, &mut ctx(&mut random, 1)).is_err(),
            "address overlap"
        );
        let mut bad = template();
        bad.stations.push(StationSpec::control(62, 100, "B", 10, 2));
        assert!(
            plan_new_project(&bad, &mut ctx(&mut random, 1)).is_err(),
            "id 62 is the operator"
        );
        let mut bad = template();
        bad.stations.push(StationSpec::control(2, 150, "B", 10, 2));
        assert!(
            plan_new_project(&bad, &mut ctx(&mut random, 1)).is_ok(),
            "any 100..=198 code"
        );
        let mut bad = template();
        bad.stations.push(StationSpec::control(2, 99, "B", 10, 2));
        assert!(plan_new_project(&bad, &mut ctx(&mut random, 1)).is_err());
        let mut bad = template();
        bad.stations.push(StationSpec::control(2, 100, "B", 250, 2));
        assert!(
            plan_new_project(&bad, &mut ctx(&mut random, 1)).is_ok(),
            "250..251 fits"
        );
        let mut bad = template();
        bad.stations.push(StationSpec::control(2, 100, "B", 254, 2));
        assert!(
            plan_new_project(&bad, &mut ctx(&mut random, 1)).is_err(),
            "254..255 does not"
        );
        let mut bad = template();
        bad.stations[1].snet_address = 3;
        assert!(
            plan_new_project(&bad, &mut ctx(&mut random, 1)).is_err(),
            "operator has no address"
        );
    }

    #[test]
    fn add_control_station_updates_cfg_links_and_folders() {
        let (mut fs, now) = new_demo();
        let before = fs.clone();
        let mut random = SeededRandom(2);
        let spec = StationSpec::control(3, 105, "CS4", 10, 1);
        let plan = plan_add_station(&fs, &spec, &mut ctx(&mut random, now + 60)).unwrap();
        assert!(!plan.verified_against_vendor);
        fs.apply(&plan);
        let cfg = cfg_of(&fs);
        let record = cfg.station(3).unwrap();
        assert_eq!(
            (record.name().as_str(), record.station_type()),
            ("CS4", 105)
        );
        assert_eq!(
            (
                record.snet_address(),
                record.controllers(),
                record.snet_mode()
            ),
            (10, 1, 1)
        );
        assert_eq!(cfg.station_count_field(), 3);
        assert_eq!(cfg.modified(), now + 60);
        assert_eq!(cfg.save_counter(), 2);
        assert_eq!(cfg.dirty_flag(), 1);
        assert!(fs.dir_exists("Data04/rdb") && fs.dir_exists("Data04/apu"));
        assert!(fs.files.contains_key("Data04/cfg/StnLinkSf.cfg"));
        let table = StnLinkSfAuthFile::parse(&plain_of(&fs.files[LINK_AUTH]).unwrap()).unwrap();
        assert_eq!(table.control_station_count(), 2);
        assert_eq!(table.entry(3).unwrap().snet_base, 10);
        // untouched files stay byte-identical, the project ID did not change
        for name in [
            "DataServiceCfg.cfg",
            "Data01/cfg/StnLinkSf.cfg",
            "Cfg/Ft.cfg",
        ] {
            assert_eq!(fs.files[name], before.files[name], "{name}");
        }
        assert_eq!(cfg.project_id(), cfg_of(&before).project_id());
        // the same ID or name twice is refused
        assert!(plan_add_station(&fs, &spec, &mut ctx(&mut random, 1)).is_err());
        let again = StationSpec::control(4, 105, "CS4", 20, 1);
        assert!(plan_add_station(&fs, &again, &mut ctx(&mut random, 1)).is_err());
    }

    #[test]
    fn add_operator_station_uses_the_operator_folders() {
        let mut random = SeededRandom(3);
        let mut template = ProjectTemplate::single_station("OnlyCs");
        template.stations.truncate(1);
        let plan = plan_new_project(&template, &mut ctx(&mut random, 100)).unwrap();
        let mut fs = MemFs::from_plan(&plan);
        let plan = plan_add_station(
            &fs,
            &StationSpec::operator("OS"),
            &mut ctx(&mut random, 200),
        )
        .unwrap();
        fs.apply(&plan);
        assert!(fs.dir_exists("Data63/web") && fs.dir_exists("Data63/device"));
        assert!(!fs.files.contains_key("Data63/cfg/StnLinkSf.cfg"));
        assert!(cfg_of(&fs).station(62).unwrap().is_operator());
        // an operator station on any other ID is refused
        let mut wrong = StationSpec::operator("OS2");
        wrong.id = 61;
        assert!(plan_add_station(&fs, &wrong, &mut ctx(&mut random, 300)).is_err());
    }

    #[test]
    fn remove_control_station_deletes_its_folder_and_links() {
        let (mut fs, now) = new_demo();
        let mut random = SeededRandom(2);
        let add = plan_add_station(
            &fs,
            &StationSpec::control(3, 100, "CS4", 10, 2),
            &mut ctx(&mut random, now + 1),
        )
        .unwrap();
        fs.apply(&add);
        fs.files
            .insert("Data04/apu/CtrlPrjSrc.iec".into(), vec![1, 2, 3]);
        // a cross link referencing station 3 is cleared
        let mut table = StnLinkSfAuthFile::parse(&plain_of(&fs.files[LINK_AUTH]).unwrap()).unwrap();
        table.set_auth(0, 3, 3);
        fs.files.insert(
            LINK_AUTH.into(),
            repack_like(&fs.files[LINK_AUTH], &table.to_bytes()).unwrap(),
        );
        let plan = plan_remove_station(
            &fs,
            3,
            RemoveOptions::default(),
            &mut ctx(&mut random, now + 2),
        )
        .unwrap();
        assert!(plan.warnings.iter().any(|w| w.contains("will be deleted")));
        assert!(plan.warnings.iter().any(|w| w.contains("cross-station")));
        fs.apply(&plan);
        assert!(!fs.dir_exists("Data04"));
        let cfg = cfg_of(&fs);
        assert_eq!(cfg.station(3), None);
        assert_eq!(cfg.station_count_field(), 2);
        let table = StnLinkSfAuthFile::parse(&plain_of(&fs.files[LINK_AUTH]).unwrap()).unwrap();
        assert_eq!(table.entry(3), None);
        assert_eq!(table.control_station_count(), 1);
        assert!(table.cross_links().is_empty());
        assert!(
            plan_remove_station(&fs, 3, RemoveOptions::default(), &mut ctx(&mut random, 1))
                .is_err()
        );
    }

    #[test]
    fn removing_the_operator_station_keeps_its_folder_like_the_vendor() {
        let (mut fs, now) = new_demo();
        fs.files.insert("Data63/pic/x.pic".into(), vec![1]);
        let mut random = SeededRandom(2);
        let plan = plan_remove_station(
            &fs,
            62,
            RemoveOptions::default(),
            &mut ctx(&mut random, now),
        )
        .unwrap();
        assert!(!plan
            .ops
            .iter()
            .any(|op| matches!(op, FsOp::RemoveDirAll(_))));
        fs.apply(&plan);
        assert!(fs.files.contains_key("Data63/pic/x.pic"));
        assert_eq!(cfg_of(&fs).station(62), None);
        // re-adding the operator station accepts the surviving folder
        let readd = plan_add_station(
            &fs,
            &StationSpec::operator("OS"),
            &mut ctx(&mut random, now + 1),
        )
        .unwrap();
        assert!(readd.warnings.iter().any(|w| w.contains("already exists")));
        // the opt-in removal deletes it
        let mut fs2 = new_demo().0;
        fs2.files.insert("Data63/pic/x.pic".into(), vec![1]);
        let plan = plan_remove_station(
            &fs2,
            62,
            RemoveOptions {
                delete_operator_folder: true,
            },
            &mut ctx(&mut random, now),
        )
        .unwrap();
        fs2.apply(&plan);
        assert!(!fs2.dir_exists("Data63"));
    }

    #[test]
    fn rename_project_changes_only_name_and_comment() {
        let (mut fs, now) = new_demo();
        let before = fs.clone();
        let mut random = SeededRandom(9);
        let mut context = ctx(&mut random, now + 5);
        context.new_saved_path = Some("D:\\Moved".into());
        let plan =
            plan_rename_project(&fs, Some("测试"), Some("new comment"), &mut context).unwrap();
        assert_eq!(plan.ops.len(), 1);
        fs.apply(&plan);
        let (old, new) = (cfg_of(&before), cfg_of(&fs));
        assert_eq!(
            (new.name().as_str(), new.comment().as_str()),
            ("测试", "new comment")
        );
        assert_eq!(new.project_id(), old.project_id());
        assert_eq!(new.saved_path(), "D:\\Moved");
        assert_eq!(new.stations(), old.stations());
        for (name, bytes) in &before.files {
            if name != "ProjectCfg.cfg" {
                assert_eq!(&fs.files[name], bytes, "{name}");
            }
        }
        assert!(plan_rename_project(&fs, None, None, &mut ctx(&mut random, 1)).is_err());
        assert!(
            plan_rename_project(&fs, Some(&"n".repeat(40)), None, &mut ctx(&mut random, 1))
                .is_err()
        );
    }

    #[test]
    fn rename_station_patches_the_design_io_copy_and_its_hash() {
        let (mut fs, now) = new_demo();
        let mut design = vec![0u8; 0x8CA4];
        design[0x08..0x0B].copy_from_slice(b"CS1");
        fs.files
            .insert("Data01/cfg/DesignIO.cfg".into(), design.clone());
        fs.files.insert(
            "Data01/cfg/DesignIO.cfg.hash".into(),
            crc_companion(&design).to_vec(),
        );
        let mut random = SeededRandom(9);
        let plan = plan_rename_station(
            &fs,
            0,
            Some("Boiler"),
            Some("c"),
            &mut ctx(&mut random, now + 5),
        )
        .unwrap();
        fs.apply(&plan);
        let cfg = cfg_of(&fs);
        assert_eq!(cfg.station(0).unwrap().name(), "Boiler");
        assert_eq!(cfg.station(0).unwrap().comment(), "c");
        let new_design = &fs.files["Data01/cfg/DesignIO.cfg"];
        assert_eq!(&new_design[0x08..0x10], b"Boiler\0\0");
        assert_eq!(new_design.len(), design.len());
        assert_eq!(
            fs.files["Data01/cfg/DesignIO.cfg.hash"],
            crc_companion(new_design)
        );
        // a stale hash blocks the rename
        fs.files
            .insert("Data01/cfg/DesignIO.cfg.hash".into(), vec![0; 4]);
        assert!(
            plan_rename_station(&fs, 0, Some("Other"), None, &mut ctx(&mut random, now)).is_err()
        );
        // duplicate names and unknown stations are refused
        assert!(plan_rename_station(&fs, 0, Some("OS"), None, &mut ctx(&mut random, now)).is_err());
        assert!(plan_rename_station(&fs, 9, Some("X"), None, &mut ctx(&mut random, now)).is_err());
    }

    #[test]
    fn apply_plan_writes_a_new_directory_and_never_touches_the_source() {
        let base = std::env::temp_dir().join(format!("snet-ops-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        let result = (|| -> Result<()> {
            let mut random = SeededRandom(11);
            let plan = plan_new_project(&template(), &mut ctx(&mut random, 1_700_000_000))?;
            let first = base.join("first");
            let report = apply_plan(&plan, None, &first)?;
            assert!(!report.verified_against_vendor);
            assert!(first.join("Data01").join("apu").is_dir());
            assert!(apply_plan(&plan, None, &first).is_err(), "never overwrites");

            // add + remove on a copy; the source's manifest is unchanged
            fs::write(first.join("Data01").join("apu").join("keep.bin"), [1, 2, 3])?;
            let before = manifest(&first)?;
            let source = DirFs(first.clone());
            let add = plan_add_station(
                &source,
                &StationSpec::control(2, 100, "CS3", 20, 2),
                &mut ctx(&mut random, 1_700_000_100),
            )?;
            let second = base.join("second");
            apply_plan(&add, Some(&first), &second)?;
            assert_eq!(manifest(&first)?, before);
            assert!(second.join("Data03").join("rdb").is_dir());
            assert!(second.join("Data01").join("apu").join("keep.bin").is_file());
            assert!(apply_plan(&add, Some(&first), &first.join("inside")).is_err());

            let remove = plan_remove_station(
                &DirFs(second.clone()),
                0,
                RemoveOptions::default(),
                &mut ctx(&mut random, 1_700_000_200),
            )?;
            let third = base.join("third");
            apply_plan(&remove, Some(&second), &third)?;
            assert!(!third.join("Data01").exists());
            assert!(second.join("Data01").exists());
            let survey = survey_in_scope_files(&third)?;
            assert!(survey
                .iter()
                .all(|c| c.plain_round_trip && c.repack_identical));
            assert!(survey
                .iter()
                .any(|c| c.rel == "ProjectCfg.cfg" && c.encrypted));
            Ok(())
        })();
        let _ = fs::remove_dir_all(&base);
        result.unwrap();
    }

    /// Read-only survey of real projects: `SNET_SURVEY_PROJECTS=dirA;dirB cargo test -p
    /// snet-protocol --lib real_projects -- --ignored --nocapture`. Nothing is written; every
    /// file is re-serialised in memory, and a few operations are planned (not applied) on the
    /// real directories to prove the planners accept real files.
    #[test]
    #[ignore = "needs real projects: set SNET_SURVEY_PROJECTS to a ;-separated list of directories"]
    fn real_projects_round_trip_in_memory() {
        let Ok(list) = std::env::var("SNET_SURVEY_PROJECTS") else {
            panic!("SNET_SURVEY_PROJECTS is not set");
        };
        for dir in list.split(';').filter(|d| !d.trim().is_empty()) {
            let root = Path::new(dir.trim());
            let survey = survey_in_scope_files(root).unwrap();
            println!("== {} ({} files)", root.display(), survey.len());
            for check in &survey {
                println!(
                    "{:<34} {:>8} B enc={:<5} alg={:?} model={:<20} plain_rt={} repack_identical={} id={:?} companion={:?}",
                    check.rel,
                    check.on_disk_bytes,
                    check.encrypted,
                    check.block_algorithms.iter().fold(std::collections::BTreeSet::new(), |mut set, a| { set.insert(*a); set }),
                    check.typed_model,
                    check.plain_round_trip,
                    check.repack_identical,
                    check.project_id_matches,
                    check.companion_matches
                );
                assert!(check.plain_round_trip, "{} does not round-trip", check.rel);
                assert!(check.repack_identical, "{} repack differs", check.rel);
                assert_ne!(check.project_id_matches, Some(false), "{} ID", check.rel);
                assert_ne!(
                    check.companion_matches,
                    Some(false),
                    "{} companion",
                    check.rel
                );
            }
            let fs = DirFs(root.to_path_buf());
            let mut random = SeededRandom(1);
            let mut context = OpContext {
                now: 1_800_000_000,
                random: &mut random,
                new_saved_path: None,
            };
            let free = (0..=MAX_CONTROL_STATION_ID)
                .find(|id| load_cfg(&fs).unwrap().0.station(*id).is_none())
                .unwrap();
            let add = plan_add_station(
                &fs,
                &StationSpec::control(free, 100, "ZZ_SURVEY", 120, 2),
                &mut context,
            )
            .unwrap();
            println!(
                "add_station plan: {} ops, {} warnings",
                add.ops.len(),
                add.warnings.len()
            );
            let rename = plan_rename_project(&fs, Some("Renamed"), None, &mut context).unwrap();
            assert_eq!(rename.ops.len(), 1);
            let first = load_cfg(&fs).unwrap().0.stations()[0].clone();
            let rename_station = plan_rename_station(
                &fs,
                first.id() as u8,
                Some("ZZ_RENAMED"),
                None,
                &mut context,
            )
            .unwrap();
            println!("rename_station plan: {} ops", rename_station.ops.len());
            let remove = plan_remove_station(
                &fs,
                first.id() as u8,
                RemoveOptions::default(),
                &mut context,
            )
            .unwrap();
            println!(
                "remove_station plan: {} ops, {} warnings",
                remove.ops.len(),
                remove.warnings.len()
            );
        }
    }

    /// Applies plans to temp copies of real projects: `SNET_SURVEY_PROJECTS` as above plus
    /// `SNET_SURVEY_TMP=<empty scratch dir outside every project>`. The sources are only read.
    #[test]
    #[ignore = "needs real projects and a scratch directory (SNET_SURVEY_PROJECTS, SNET_SURVEY_TMP)"]
    fn real_projects_apply_into_scratch_copies() {
        let list = std::env::var("SNET_SURVEY_PROJECTS").expect("SNET_SURVEY_PROJECTS");
        let tmp = PathBuf::from(std::env::var("SNET_SURVEY_TMP").expect("SNET_SURVEY_TMP"));
        for (index, dir) in list.split(';').filter(|d| !d.trim().is_empty()).enumerate() {
            let root = Path::new(dir.trim());
            let before = manifest(root).unwrap();
            let fs = DirFs(root.to_path_buf());
            let mut random = SeededRandom(7);
            let mut context = OpContext {
                now: 1_800_000_000,
                random: &mut random,
                new_saved_path: None,
            };
            let plan = plan_rename_project(&fs, Some("RenamedCopy"), Some("scratch"), &mut context)
                .unwrap();
            let out = tmp.join(format!("copy{index}"));
            let report = apply_plan(&plan, Some(root), &out).unwrap();
            println!(
                "applied to {} ({} files written)",
                report.output.display(),
                report.written_files.len()
            );
            assert_eq!(manifest(root).unwrap(), before, "source untouched");
            let cfg = load_cfg(&DirFs(out.clone())).unwrap().0;
            assert_eq!(cfg.name(), "RenamedCopy");
            let survey = survey_in_scope_files(&out).unwrap();
            assert!(survey.iter().all(|c| c.plain_round_trip));
        }
    }

    #[test]
    fn survey_reports_ids_and_companions_of_a_generated_project() {
        let base = std::env::temp_dir().join(format!("snet-survey-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        let result = (|| -> Result<()> {
            let mut random = SeededRandom(21);
            let plan = plan_new_project(&template(), &mut ctx(&mut random, 1_700_000_000))?;
            let out = base.join("p");
            apply_plan(&plan, None, &out)?;
            let survey = survey_in_scope_files(&out)?;
            let link = survey
                .iter()
                .find(|c| c.rel == "Data01/cfg/StnLinkSf.cfg")
                .unwrap();
            assert_eq!(link.companion_matches, Some(true));
            assert_eq!(link.project_id_matches, Some(true));
            assert!(survey.iter().all(|c| c.project_id_matches != Some(false)));
            Ok(())
        })();
        let _ = fs::remove_dir_all(&base);
        result.unwrap();
    }
}
