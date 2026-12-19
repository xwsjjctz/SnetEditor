//! Offline record-point and point-group edits in `DataNN/rdb`. Never overwrites the source project.
//!
//! Formats used by the typed readers and writers in [`super::rdb_files`].
//! See `docs/offline-save-validation.md` for independent comparison of edits.
//!
//! | file | enc | header | record | what a new point adds |
//! |---|---|---|---|---|
//! | `base.db` | no | 76 B, count `+8` | 52 B, **sorted by packed index** | `[idx u16][flags u16][initial 4][tag 32][unit u32 = -1][0 ×8]`; flags `0x0120` float, `0x0160` int |
//! | `curinfo.db` | no | 76 B | 8192 × 4 B, slot = packed index | the initial value (f32 / i32) |
//! | `info.db` | yes | 72 B, count `+4` | 68 B, in index order | `[idx u32][description 64 GBK]` (only points with a description) |
//! | `dev_v1.db` / `dev.db` | no | 72 B, count `+4` | 68 / 64 B, in index order | only when a range is set: conversion on, high, low, 1.0 |
//! | `alarm.db` | no | 72 B, count `+4` | 40 B, in index order | only when the alarm is enabled |
//! | `dgrp.db` | yes | 72 B, count `+4` | `[id u32][name 16][n u32][0 ×136][idx u32 ×n]`, sorted by id | the point joins one group |
//!
//! New packed indices and group ids take the lowest free value (the tool fills gaps, also the
//! ones left by deleted points). The tool also bumps header counters on every save
//! (`base.db +4` VS and `+0x14` OptVS, `dgrp.db u16 +10`, `curinfo.db +4`); they are bumped
//! here (by one, or by the number of deletions / attribute edits when that is larger).
//! `*_c.db` hold the CRC32 of the plain file and are recomputed.
//!
//! Operations added later and **not yet verified against a vendor save** (each one adds a
//! warning to the report; reference saves are listed in local notes:
//! `delete_points`, `delete_groups`, and everything in `point_attributes` (unit, retain,
//! feature id, alarm settings, conversion enable / range / K1 / K2 / reverse).
use super::alarm_config::{apply_alarm_edit, value_type_from_base_flags, AlarmEdit, AlarmRecord};
use super::project::{ProjectValueType, UnitCatalog};
use super::project_mapping::{encrypted, manifest, publish_copy, read_plain, ProjectEdit};
use super::project_range::{apply_conversion_edit, ConversionEdit};
use super::rdb_files::{
    parse_base_db, parse_dev_db, parse_dev_v1_db, parse_feature_text, parse_info_db, AlarmFile,
    BaseDb, BaseRecord, BaseValueType, Conversion, CurInfoDb, DevDb, DevLegacyRecord, DevV1Db,
    DevV1Record, DgrpDb, DgrpGroup, InfoRecord, FLAG_RETAIN,
};
use super::{blackbox::reencode_project_file_resized, crc32};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

#[cfg(test)]
const HEADER: usize = 72;
const CURINFO_HEADER: usize = 76;
const CURINFO_SLOTS: usize = 8192;
const GROUP_FIXED: usize = 160;
const FIRST_GROUP_ID: u32 = 0x100;
/// The tool hands out at most 128 groups (it gives up after id slot 0x7F).
const MAX_GROUPS: u32 = 0x80;
const FLAGS_FLOAT: u16 = 0x0120;
const FLAGS_INT: u16 = 0x0160;

// ---------------------------------------------------------------------------------------
// Spec and report
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PointsSpec {
    #[serde(default)]
    pub add_groups: Vec<String>,
    #[serde(default)]
    pub rename_groups: Vec<GroupRename>,
    #[serde(default)]
    pub add_points: Vec<NewPoint>,
    #[serde(default)]
    pub set_points: Vec<PointChange>,
    /// Delete points by tag (done first, so their packed indices can be reused by
    /// `add_points`). Not yet verified against a vendor save.
    #[serde(default)]
    pub delete_points: Vec<String>,
    /// Delete groups by name (done last; the group must be empty by then, like the tool
    /// insists). Not yet verified against a vendor save.
    #[serde(default)]
    pub delete_groups: Vec<String>,
    /// Unit / retain / feature id / alarm / conversion settings of existing points or of
    /// points added in the same spec. Not yet verified against a vendor save.
    #[serde(default)]
    pub point_attributes: Vec<PointAttributes>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupRename {
    pub from: String,
    pub to: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PointType {
    Float,
    Int,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NewPoint {
    pub tag: String,
    #[serde(rename = "type")]
    pub value_type: PointType,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub initial: Option<f64>,
    /// `[low, high]`; float points only. Adds a conversion record like the tool does.
    #[serde(default)]
    pub range: Option<[f32; 2]>,
    #[serde(default)]
    pub group: Option<String>,
    /// Enable the alarm with the tool's default switch-alarm record (int points).
    #[serde(default)]
    pub alarm: bool,
    /// Enable the alarm by copying another point's alarm record (limits and flags).
    #[serde(default)]
    pub alarm_like: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PointChange {
    pub tag: String,
    #[serde(default)]
    pub rename: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub initial: Option<f64>,
    /// Move the point to this group (removing it from its current one).
    #[serde(default)]
    pub group: Option<String>,
}

/// A unit in a request: the packed id of `System/unit_0.ut` (e.g. `2049`), or its symbol
/// (`"℃"`, needs the unit table).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum UnitSpec {
    Id(u32),
    Name(String),
}

/// Attributes of the point dialog beyond tag / type / value / comment / group. Every field
/// that is left out stays as it is.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PointAttributes {
    /// An existing point, or one added in the same spec.
    pub tag: String,
    /// 工程单位 (`base.db +0x28`). Not for string points.
    #[serde(default)]
    pub unit: Option<UnitSpec>,
    /// Remove the unit.
    #[serde(default)]
    pub clear_unit: bool,
    /// 掉电保持 (`base.db` flags bit 5).
    #[serde(default)]
    pub retain: Option<bool>,
    /// 特征标识 / feature id text, `ABCD EFGH` or `ABCD ????` (`base.db +0x2C`, 8 bytes).
    #[serde(default)]
    pub feature: Option<String>,
    /// Alarm enable / level / limits / switch type (`alarm.db`).
    #[serde(default)]
    pub alarm: Option<AlarmEdit>,
    /// Conversion enable / range / K1 / K2 / reverse action (`dev_v1.db` + `dev.db`).
    #[serde(default)]
    pub conversion: Option<ConversionEdit>,
}

#[derive(Debug, Serialize)]
pub struct PointsReport {
    pub source: PathBuf,
    pub data_directory: String,
    pub output: Option<PathBuf>,
    pub added_groups: Vec<(String, u32)>,
    pub renamed_groups: Vec<(String, String)>,
    pub added_points: Vec<(String, u16)>,
    pub changed_points: Vec<String>,
    /// Deleted points with the packed index they freed.
    pub deleted_points: Vec<(String, u16)>,
    /// Deleted groups with the id they freed.
    pub deleted_groups: Vec<(String, u32)>,
    /// One line per point whose attributes (`point_attributes`) changed.
    pub attribute_changes: Vec<String>,
    /// Operations of this run that have not been verified byte for byte against a vendor save.
    pub unverified_operations: Vec<&'static str>,
    pub written_files: Vec<String>,
    pub warnings: Vec<String>,
    pub validation: &'static str,
}

// ---------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"))
}

fn gbk_field(text: &str, len: usize, what: &str) -> Result<Vec<u8>> {
    let (bytes, _, bad) = encoding_rs::GBK.encode(text);
    ensure!(!bad, "{what} {text:?} has characters outside GBK");
    ensure!(
        bytes.len() < len,
        "{what} {text:?} is {} bytes in GBK; at most {} allowed",
        bytes.len(),
        len - 1
    );
    let mut field = vec![0; len];
    field[..bytes.len()].copy_from_slice(&bytes);
    Ok(field)
}

fn c_text(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    encoding_rs::GBK.decode(&field[..end]).0.into_owned()
}

fn check_tag(tag: &str) -> Result<()> {
    ensure!(
        !tag.is_empty()
            && tag.len() <= 31
            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !tag.as_bytes()[0].is_ascii_digit(),
        "tag {tag:?}: use 1–31 ASCII letters, digits or '_', not starting with a digit"
    );
    Ok(())
}

fn check_group_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 15
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "group {name:?}: use 1–15 ASCII letters, digits or '_'"
    );
    Ok(())
}

fn initial_bytes(value_type: PointType, value: f64, tag: &str) -> Result<[u8; 4]> {
    ensure!(value.is_finite(), "{tag}: initial value is not finite");
    Ok(match value_type {
        PointType::Float => (value as f32).to_le_bytes(),
        PointType::Int => {
            ensure!(
                value.fract() == 0.0 && value >= i32::MIN as f64 && value <= i32::MAX as f64,
                "{tag}: integer point needs a whole initial value"
            );
            (value as i32).to_le_bytes()
        }
    })
}

type Group = DgrpGroup;

fn parse_groups(plain: &[u8]) -> Result<Vec<Group>> {
    Ok(DgrpDb::parse(plain)?.groups)
}

/// A point group of `dgrp.db`: id, name and the packed indices of its member points.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PointGroup {
    pub id: u32,
    pub name: String,
    pub members: Vec<u16>,
}

/// Parse a plain `dgrp.db` into its groups. Members that do not fit a packed index are dropped.
pub fn parse_point_groups(plain: &[u8]) -> Result<Vec<PointGroup>> {
    Ok(parse_groups(plain)?
        .into_iter()
        .map(|group| PointGroup {
            id: group.id,
            name: c_text(&group.name),
            members: group
                .members
                .into_iter()
                .filter_map(|member| u16::try_from(member).ok())
                .collect(),
        })
        .collect())
}

/// Read `<DataNN>/rdb/dgrp.db` (plain or encrypted). Read-only; a missing file is an empty
/// list.
pub fn read_point_groups(rdb_directory: &Path) -> Result<Vec<PointGroup>> {
    let path = rdb_directory.join("dgrp.db");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let plain = read_plain(&path).with_context(|| format!("read {}", path.display()))?;
    parse_point_groups(&plain).with_context(|| format!("parse {}", path.display()))
}

#[cfg(test)]
fn render_groups(header: &[u8], groups: &[Group]) -> Vec<u8> {
    DgrpDb {
        header: header[..HEADER].to_vec(),
        groups: groups.to_vec(),
    }
    .to_bytes()
}

/// A loaded rdb file: original bytes (maybe encrypted) and plaintext.
struct RdbFile {
    name: &'static str,
    original: Vec<u8>,
    plain: Vec<u8>,
}

impl RdbFile {
    fn load(rdb: &Path, name: &'static str) -> Result<Self> {
        let path = rdb.join(name);
        let original = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let plain = read_plain(&path)?;
        Ok(Self {
            name,
            original,
            plain,
        })
    }
}

fn index_of(by_tag: &HashMap<String, u16>, tag: &str) -> Result<u16> {
    by_tag
        .get(&tag.to_ascii_uppercase())
        .copied()
        .with_context(|| format!("unknown point {tag}"))
}

fn value_type_of(record: &BaseRecord) -> ProjectValueType {
    value_type_from_base_flags(record.flags)
}

fn require_unique<I: IntoIterator<Item = u32>>(indices: I, what: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for index in indices {
        ensure!(
            seen.insert(index),
            "{what} has two records for point index {index}"
        );
    }
    Ok(())
}

/// Insert (or replace) a point's alarm record keeping the point records in index order;
/// system records stay where they are.
fn upsert_alarm(alarm: &mut AlarmFile, record: AlarmRecord) {
    if let Some(slot) = alarm
        .records
        .iter_mut()
        .find(|r| !r.system && r.index == record.index)
    {
        *slot = record;
        return;
    }
    let points = alarm.records.iter().filter(|r| !r.system).count();
    let sorted = alarm.records[..points]
        .windows(2)
        .all(|pair| pair[0].index <= pair[1].index);
    let at = if sorted {
        alarm.records[..points].partition_point(|r| r.index <= record.index)
    } else {
        points
    };
    alarm.records.insert(at, record);
}

fn remove_alarm(alarm: &mut AlarmFile, index: u16) -> bool {
    let before = alarm.records.len();
    alarm.records.retain(|r| r.system || r.index != index);
    alarm.records.len() != before
}

fn alarm_of(alarm: &AlarmFile, index: u16) -> Option<&AlarmRecord> {
    alarm.point_records().find(|r| r.index == index)
}

fn resolve_unit(spec: &UnitSpec, units: Option<&UnitCatalog>, tag: &str) -> Result<u32> {
    match spec {
        UnitSpec::Id(id) => {
            ensure!(
                *id < 0x8000,
                "{tag}: unit id {id} is not a symbol id (points store ids below 0x8000)"
            );
            if let Some(units) = units {
                ensure!(
                    units.get(*id).is_some(),
                    "{tag}: unit id {id} is not in the unit table"
                );
            }
            Ok(*id)
        }
        UnitSpec::Name(name) => {
            let units = units.with_context(|| {
                format!("{tag}: unit {name:?} by name needs the unit table (System/unit_0.ut); pass the id instead")
            })?;
            let ids = units.find_symbol(name);
            match ids.as_slice() {
                [] => bail!("{tag}: no unit with symbol {name:?} in the unit table"),
                [id] => Ok(*id),
                many => {
                    bail!("{tag}: unit symbol {name:?} is ambiguous (ids {many:?}); give the id")
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Main entry
// ---------------------------------------------------------------------------------------

pub fn edit_points(
    source: &Path,
    data_directory: &str,
    spec: &PointsSpec,
    output: Option<&Path>,
) -> Result<PointsReport> {
    edit_points_with_units(source, data_directory, spec, output, None)
}

/// Like [`edit_points`], with the unit table (`System/unit_0.ut`) so units can be given by
/// symbol and unit ids are checked.
pub fn edit_points_with_units(
    source: &Path,
    data_directory: &str,
    spec: &PointsSpec,
    output: Option<&Path>,
    units: Option<&UnitCatalog>,
) -> Result<PointsReport> {
    ensure!(
        !spec.add_groups.is_empty()
            || !spec.rename_groups.is_empty()
            || !spec.add_points.is_empty()
            || !spec.set_points.is_empty()
            || !spec.delete_points.is_empty()
            || !spec.delete_groups.is_empty()
            || !spec.point_attributes.is_empty(),
        "spec changes nothing"
    );
    let digits = data_directory
        .strip_prefix("Data")
        .context("expected DataNN directory")?;
    ensure!(
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
        "expected DataNN directory"
    );
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    let source_manifest = manifest(&source)?;
    let rdb = source.join(data_directory).join("rdb");

    let mut base = RdbFile::load(&rdb, "base.db")?;
    let mut curinfo_file = RdbFile::load(&rdb, "curinfo.db")?;
    let mut info_file = RdbFile::load(&rdb, "info.db")?;
    let mut dev_v1_file = RdbFile::load(&rdb, "dev_v1.db")?;
    let mut dev_file = RdbFile::load(&rdb, "dev.db")?;
    let mut alarm_file = RdbFile::load(&rdb, "alarm.db")?;
    let mut dgrp_file = RdbFile::load(&rdb, "dgrp.db")?;
    let mut base_db: BaseDb = parse_base_db(&base.plain)?;
    let mut curinfo = CurInfoDb::parse(&curinfo_file.plain)?;
    ensure!(
        curinfo_file.plain.len() == CURINFO_HEADER + 4 * CURINFO_SLOTS,
        "unexpected curinfo.db size"
    );
    let mut info = parse_info_db(&info_file.plain)?;
    let mut dev_v1: DevV1Db = parse_dev_v1_db(&dev_v1_file.plain)?;
    let mut dev: DevDb = parse_dev_db(&dev_file.plain)?;
    let mut alarm = AlarmFile::parse(&alarm_file.plain)?;
    ensure!(
        u32_at(&dev_v1_file.plain, 20) == 2,
        "unsupported dev_v1.db version"
    );
    require_unique(info.records.iter().map(|r| r.index), "info.db")?;
    require_unique(
        dev_v1.records.iter().map(|r| u32::from(r.index())),
        "dev_v1.db",
    )?;
    require_unique(dev.records.iter().map(|r| u32::from(r.index())), "dev.db")?;
    require_unique(
        alarm.point_records().map(|r| u32::from(r.index)),
        "alarm.db",
    )?;
    let mut groups = parse_groups(&dgrp_file.plain)?;
    let mut dgrp_version = DgrpDb::parse(&dgrp_file.plain)?.version();

    // Existing points: tag -> index.
    let mut records: BTreeMap<u16, BaseRecord> = BTreeMap::new();
    let mut by_tag: HashMap<String, u16> = HashMap::new();
    for rec in base_db.records.drain(..) {
        let index = rec.index;
        let tag = rec.tag_text();
        ensure!(
            records.insert(index, rec).is_none(),
            "duplicate packed index {index}"
        );
        ensure!(
            by_tag.insert(tag.to_ascii_uppercase(), index).is_none(),
            "duplicate tag {tag}"
        );
    }
    let group_pos = |groups: &[Group], name: &str| -> Option<usize> {
        groups
            .iter()
            .position(|g| c_text(&g.name).eq_ignore_ascii_case(name))
    };

    let mut warnings = Vec::new();
    let mut unverified: BTreeSet<&'static str> = BTreeSet::new();
    let mut added_groups = Vec::new();
    let mut renamed_groups = Vec::new();
    let mut deleted_points: Vec<(String, u16)> = Vec::new();
    let mut deleted_groups: Vec<(String, u32)> = Vec::new();
    let mut groups_changed = false;

    // ---- delete points (first: the freed indices can be reused below) -------------------
    {
        let mut seen = BTreeSet::new();
        for tag in &spec.delete_points {
            ensure!(
                seen.insert(tag.to_ascii_uppercase()),
                "point {tag} is listed twice in delete_points"
            );
            let index = index_of(&by_tag, tag)?;
            let record = records.get(&index).expect("indexed");
            ensure!(
                record.value_type() != BaseValueType::String,
                "{tag}: deleting string points is not supported (they also live in string.db)"
            );
            let name = record.tag_text();
            records.remove(&index);
            by_tag.remove(&tag.to_ascii_uppercase());
            // What the tool's item clear does: the value, quality and
            // alarm-state slots go back to 0, the description, link block and alarm are cleared
            // (their files lose the record), and the point leaves every group.
            if let Some(slot) = curinfo.slots.get_mut(index as usize) {
                *slot = [0; 4];
            }
            info.records.retain(|r| r.index != u32::from(index));
            dev_v1.records.retain(|r| r.index() != index);
            dev.records.retain(|r| r.index() != index);
            remove_alarm(&mut alarm, index);
            for g in groups.iter_mut() {
                g.members.retain(|&m| m != u32::from(index));
            }
            deleted_points.push((name, index));
            groups_changed = true;
        }
        if !deleted_points.is_empty() {
            unverified.insert("delete_points");
            warnings.push(
                "delete_points: algorithms (CtrlPrjSrc.iec), pictures, scripts, history and report \
                 configuration are NOT searched for references to the deleted points; check them in \
                 the vendor tools, then compile the algorithm and download database + algorithm"
                    .into(),
            );
        }
    }

    // ---- groups ---------------------------------------------------------------------------
    for rename in &spec.rename_groups {
        check_group_name(&rename.to)?;
        let at = group_pos(&groups, &rename.from)
            .with_context(|| format!("unknown group {}", rename.from))?;
        ensure!(
            group_pos(&groups, &rename.to).is_none_or(|other| other == at),
            "group {} already exists",
            rename.to
        );
        groups[at].name = gbk_field(&rename.to, 16, "group name")?
            .try_into()
            .expect("16 bytes");
        renamed_groups.push((rename.from.clone(), rename.to.clone()));
        groups_changed = true;
    }
    for name in &spec.add_groups {
        check_group_name(name)?;
        ensure!(
            group_pos(&groups, name).is_none(),
            "group {name} already exists"
        );
        let used: BTreeSet<u32> = groups.iter().map(|g| g.id).collect();
        let id = (FIRST_GROUP_ID..)
            .find(|id| !used.contains(id))
            .expect("free id");
        ensure!(
            id < FIRST_GROUP_ID + MAX_GROUPS,
            "the database tool allows at most {MAX_GROUPS} record groups"
        );
        let reserved = groups
            .first()
            .map(|g| g.reserved.clone())
            .unwrap_or_else(|| vec![0; GROUP_FIXED - 24]);
        ensure!(
            reserved.iter().all(|&b| b == 0),
            "existing groups carry unknown reserved bytes; refusing to guess"
        );
        groups.push(Group {
            id,
            name: gbk_field(name, 16, "group name")?
                .try_into()
                .expect("16 bytes"),
            reserved,
            members: Vec::new(),
        });
        groups.sort_by_key(|g| g.id);
        added_groups.push((name.clone(), id));
        groups_changed = true;
    }
    let move_to_group = |groups: &mut Vec<Group>, index: u16, name: &str| -> Result<()> {
        let at = group_pos(groups, name).with_context(|| format!("unknown group {name}"))?;
        for g in groups.iter_mut() {
            g.members.retain(|&m| m != u32::from(index));
        }
        groups[at].members.push(u32::from(index));
        Ok(())
    };

    // ---- new points -----------------------------------------------------------------------
    let mut added_points = Vec::new();
    for point in &spec.add_points {
        check_tag(&point.tag)?;
        ensure!(
            !by_tag.contains_key(&point.tag.to_ascii_uppercase()),
            "point {} already exists",
            point.tag
        );
        let index = (0..CURINFO_SLOTS as u16)
            .find(|i| !records.contains_key(i))
            .context("no free packed index")?;
        let flags = match point.value_type {
            PointType::Float => FLAGS_FLOAT,
            PointType::Int => FLAGS_INT,
        };
        let init = initial_bytes(point.value_type, point.initial.unwrap_or(0.0), &point.tag)?;
        let rec = BaseRecord {
            index,
            flags,
            value: init,
            tag: gbk_field(&point.tag, 32, "tag")?
                .try_into()
                .expect("32 bytes"),
            unit: u32::MAX,
            feature: [0; 8],
        };
        records.insert(index, rec);
        by_tag.insert(point.tag.to_ascii_uppercase(), index);
        curinfo.slots[index as usize] = init;
        if let Some(comment) = point.comment.as_deref().filter(|c| !c.is_empty()) {
            info.insert_by_key(
                InfoRecord {
                    index: u32::from(index),
                    text: gbk_field(comment, 64, "description")?
                        .try_into()
                        .expect("64 bytes"),
                },
                |r| r.index,
            );
        }
        if let Some([low, high]) = point.range {
            ensure!(
                point.value_type == PointType::Float,
                "{}: only float points take a range",
                point.tag
            );
            ensure!(
                low.is_finite() && high.is_finite() && low < high,
                "{}: range needs low < high",
                point.tag
            );
            let conversion = Conversion::new(low, high);
            dev_v1.insert_by_key(DevV1Record::virtual_conversion(index, conversion), |r| {
                r.index()
            });
            dev.insert_by_key(
                DevLegacyRecord::virtual_conversion(index, conversion),
                |r| r.index(),
            );
        }
        ensure!(
            !(point.alarm && point.alarm_like.is_some()),
            "{}: use alarm or alarm_like, not both",
            point.tag
        );
        if point.alarm {
            ensure!(
                point.value_type == PointType::Int,
                "{}: the default alarm record is the switch alarm; for float points copy one with alarm_like",
                point.tag
            );
            upsert_alarm(
                &mut alarm,
                super::alarm_config::default_alarm_record(index, ProjectValueType::Int32),
            );
        }
        if let Some(like) = &point.alarm_like {
            let src = index_of(&by_tag, like)?;
            let mut row = *alarm_of(&alarm, src)
                .with_context(|| format!("{like} has no alarm record to copy"))?;
            let src_flags = records[&src].flags;
            ensure!(
                src_flags == flags,
                "{}: alarm_like {like} is a different point type",
                point.tag
            );
            row.index = index;
            upsert_alarm(&mut alarm, row);
        }
        if let Some(group) = &point.group {
            move_to_group(&mut groups, index, group)?;
            groups_changed = true;
        }
        added_points.push((point.tag.clone(), index));
    }

    // ---- changes to existing points ---------------------------------------------------------
    let mut changed_points = Vec::new();
    for change in &spec.set_points {
        let index = index_of(&by_tag, &change.tag)?;
        ensure!(
            !added_points.iter().any(|(_, i)| *i == index),
            "{}: set and add in one spec; put the values in add_points",
            change.tag
        );
        let rec = records.get_mut(&index).expect("indexed");
        let flags = rec.flags;
        if let Some(name) = &change.rename {
            check_tag(name)?;
            ensure!(
                index_of(&by_tag, name).is_err() || name.eq_ignore_ascii_case(&change.tag),
                "point {name} already exists"
            );
            rec.tag = gbk_field(name, 32, "tag")?.try_into().expect("32 bytes");
            by_tag.remove(&change.tag.to_ascii_uppercase());
            by_tag.insert(name.to_ascii_uppercase(), index);
            warnings.push(format!(
                "{} renamed to {name}: the algorithm follows the packed index, but pictures and scripts that name \"{}.AV\" must be updated by hand",
                change.tag, change.tag
            ));
        }
        if let Some(value) = change.initial {
            let value_type = match flags {
                FLAGS_FLOAT => PointType::Float,
                FLAGS_INT => PointType::Int,
                other => bail!("{}: unsupported point flags 0x{other:04X}", change.tag),
            };
            let init = initial_bytes(value_type, value, &change.tag)?;
            rec.value = init;
            ensure!(
                (index as usize) < curinfo.slots.len(),
                "{}: packed index {index} is outside curinfo.db",
                change.tag
            );
            curinfo.slots[index as usize] = init;
        }
        if let Some(comment) = &change.comment {
            ensure!(
                !comment.is_empty(),
                "{}: removing a description is not supported",
                change.tag
            );
            let field: [u8; 64] = gbk_field(comment, 64, "description")?
                .try_into()
                .expect("64 bytes");
            match info
                .records
                .iter_mut()
                .find(|r| r.index == u32::from(index))
            {
                Some(row) => row.text = field,
                None => info.insert_by_key(
                    InfoRecord {
                        index: u32::from(index),
                        text: field,
                    },
                    |r| r.index,
                ),
            }
        }
        if let Some(group) = &change.group {
            move_to_group(&mut groups, index, group)?;
            groups_changed = true;
        }
        changed_points.push(change.tag.clone());
    }

    // ---- attributes (unit, retain, feature id, alarm, conversion) -------------------------
    let mut attribute_points: BTreeSet<u16> = BTreeSet::new();
    let mut attribute_changes = Vec::new();
    for attr in &spec.point_attributes {
        let index = index_of(&by_tag, &attr.tag)?;
        let value_type = value_type_of(&records[&index]);
        let is_string = records[&index].value_type() == BaseValueType::String;
        let mut notes: Vec<String> = Vec::new();
        ensure!(
            attr.unit.is_none() || !attr.clear_unit,
            "{}: unit and clear_unit contradict each other",
            attr.tag
        );
        if attr.unit.is_some() || attr.clear_unit {
            ensure!(!is_string, "{}: string points carry no unit", attr.tag);
            let unit = match &attr.unit {
                Some(spec) => resolve_unit(spec, units, &attr.tag)?,
                None => u32::MAX,
            };
            let rec = records.get_mut(&index).expect("indexed");
            if rec.unit != unit {
                rec.unit = unit;
                notes.push(if unit == u32::MAX {
                    "unit cleared".into()
                } else {
                    format!("unit 0x{unit:X}")
                });
            }
            if attr.unit.is_some() && units.is_none() {
                warnings.push(format!(
                    "{}: unit id {unit} was not checked against the unit table (System/unit_0.ut)",
                    attr.tag
                ));
            }
            unverified.insert("point_attributes.unit");
        }
        if let Some(retain) = attr.retain {
            let rec = records.get_mut(&index).expect("indexed");
            let before = rec.flags;
            if retain {
                rec.flags |= FLAG_RETAIN;
            } else {
                rec.flags &= !FLAG_RETAIN;
            }
            if rec.flags != before {
                notes.push(format!("retain {retain}"));
            }
            unverified.insert("point_attributes.retain");
        }
        if let Some(text) = &attr.feature {
            let feature = parse_feature_text(text).with_context(|| attr.tag.clone())?;
            let rec = records.get_mut(&index).expect("indexed");
            if rec.feature != feature {
                rec.feature = feature;
                notes.push(format!("feature {}", rec.feature_text()));
            }
            warnings.push(format!(
                "{}: feature id {}: each type must be enabled in Cfg/Ft.cfg (not checked here)",
                attr.tag,
                records[&index].feature_text()
            ));
            unverified.insert("point_attributes.feature");
        }
        if let Some(edit) = &attr.alarm {
            let old = alarm_of(&alarm, index).copied();
            let new = apply_alarm_edit(index, value_type, old.as_ref(), edit)
                .with_context(|| format!("{}: alarm", attr.tag))?;
            if new != old {
                match new {
                    Some(record) => upsert_alarm(&mut alarm, record),
                    None => {
                        remove_alarm(&mut alarm, index);
                    }
                }
                notes.push(match new {
                    Some(r) => format!("alarm mask 0x{:02X} level {}", r.mask, r.level_word & 3),
                    None => "alarm off".into(),
                });
            }
            unverified.insert("point_attributes.alarm");
        }
        if let Some(edit) = &attr.conversion {
            ensure!(
                value_type == ProjectValueType::Float32,
                "{}: only float points take a conversion",
                attr.tag
            );
            let old = dev_v1
                .records
                .iter()
                .find(|r| r.index() == index)
                .map(|r| r.conversion())
                .or_else(|| {
                    dev.records
                        .iter()
                        .find(|r| r.index() == index)
                        .map(|r| r.conversion())
                })
                .flatten();
            let new = apply_conversion_edit(old, edit)
                .with_context(|| format!("{}: conversion", attr.tag))?;
            if new != old {
                match new {
                    Some(c) => {
                        match dev_v1.records.iter_mut().find(|r| r.index() == index) {
                            Some(row) => row.set_conversion(Some(c)),
                            None => dev_v1
                                .insert_by_key(DevV1Record::virtual_conversion(index, c), |r| {
                                    r.index()
                                }),
                        }
                        match dev.records.iter_mut().find(|r| r.index() == index) {
                            Some(row) => row.set_conversion(Some(c)),
                            None => dev.insert_by_key(
                                DevLegacyRecord::virtual_conversion(index, c),
                                |r| r.index(),
                            ),
                        }
                        notes.push(format!(
                            "conversion {}..{} K1 {} K2 {}",
                            c.low, c.high, c.k1, c.k2
                        ));
                    }
                    None => {
                        for row in dev_v1.records.iter_mut().filter(|r| r.index() == index) {
                            row.set_conversion(None);
                        }
                        for row in dev.records.iter_mut().filter(|r| r.index() == index) {
                            row.set_conversion(None);
                        }
                        // A record with no link and no conversion is not written by the tool.
                        dev_v1
                            .records
                            .retain(|r| r.index() != index || !r.is_empty());
                        dev.records.retain(|r| r.index() != index || !r.is_empty());
                        notes.push("conversion off".into());
                    }
                }
            }
            if new.is_some_and(|c| c.is_reverse()) {
                warnings.push(format!(
                    "{}: reverse action uses K1 = -1 and K2 = high + low; the K2 rule for low != 0 is inferred from a 0..100 sample",
                    attr.tag
                ));
            }
            unverified.insert("point_attributes.conversion");
        }
        if !notes.is_empty() {
            attribute_points.insert(index);
            attribute_changes.push(format!("{}: {}", attr.tag, notes.join(", ")));
        }
    }

    // ---- delete groups (last: the group has to be empty by now) ---------------------------
    for name in &spec.delete_groups {
        let at = group_pos(&groups, name).with_context(|| format!("unknown group {name}"))?;
        ensure!(
            groups[at].members.is_empty(),
            "group {name} still holds {} points; move or delete them first (the database tool refuses too)",
            groups[at].members.len()
        );
        let group = groups.remove(at);
        deleted_groups.push((c_text(&group.name), group.id));
        groups_changed = true;
    }
    if !deleted_groups.is_empty() {
        unverified.insert("delete_groups");
        warnings.push(
            "delete_groups: pictures / reports that name a deleted group are not checked; its id \
             becomes free and the next added group takes the lowest free id"
                .into(),
        );
    }

    // ---- render ---------------------------------------------------------------------------
    let points_changed = !added_points.is_empty() || !changed_points.is_empty();
    let extra = deleted_points.len() + deleted_groups.len() + attribute_points.len();
    let bump: u32 = if groups_changed || points_changed || extra > 0 {
        (extra as u32).max(1)
    } else {
        0
    };
    let mut new_base_db = BaseDb {
        header: base_db.header.clone(),
        count_offset: 8,
        records: records.values().cloned().collect(),
    };
    let mut new_curinfo = curinfo.clone();
    let mut new_dgrp = DgrpDb {
        header: DgrpDb::parse(&dgrp_file.plain)?.header,
        groups: groups.clone(),
    };
    // Save counters (see module docs).
    if bump > 0 {
        let bumped = |header: &mut Vec<u8>, at: usize| {
            let v = u32_at(header, at).wrapping_add(bump);
            header[at..at + 4].copy_from_slice(&v.to_le_bytes());
        };
        bumped(&mut new_base_db.header, 4);
        bumped(&mut new_base_db.header, 20);
        bumped(&mut new_curinfo.header, 4);
        dgrp_version = dgrp_version.wrapping_add(bump as u16);
        new_dgrp.set_version(dgrp_version);
    }
    // Every point sits in at most one group; members must exist.
    let mut seen = BTreeSet::new();
    for g in &groups {
        for &m in &g.members {
            ensure!(seen.insert(m), "point index {m} is in two groups");
            ensure!(
                m < 0x10000 && records.contains_key(&(m as u16)),
                "group {} lists unknown point {m}",
                c_text(&g.name)
            );
        }
    }

    // ---- files ----------------------------------------------------------------------------
    let rel = PathBuf::from(data_directory).join("rdb");
    let mut edits: Vec<ProjectEdit> = Vec::new();
    let outputs: [(&mut RdbFile, Vec<u8>, bool); 7] = [
        (&mut base, new_base_db.to_bytes(), true),
        (&mut curinfo_file, new_curinfo.to_bytes(), false),
        (&mut info_file, info.to_bytes(), false),
        (&mut dev_v1_file, dev_v1.to_bytes(), true),
        (&mut dev_file, dev.to_bytes(), true),
        (&mut alarm_file, alarm.to_bytes(), true),
        (&mut dgrp_file, new_dgrp.to_bytes(), false),
    ];
    for (file, plain, has_crc) in outputs {
        if plain == file.plain {
            continue;
        }
        let updated = if encrypted(&file.original) {
            reencode_project_file_resized(&file.original, &plain)?
        } else {
            plain.clone()
        };
        edits.push((rel.join(file.name), file.original.clone(), updated.clone()));
        if has_crc {
            let crc_name = file.name.replace(".db", "_c.db");
            let old =
                fs::read(rdb.join(&crc_name)).with_context(|| format!("missing {crc_name}"))?;
            ensure!(old.len() == 4, "unexpected {crc_name} size");
            let crc = u32::from_le_bytes(old.as_slice().try_into()?);
            let next = if crc == crc32::ieee(&file.plain) {
                crc32::ieee(&plain)
            } else if crc == crc32::ieee(&file.original) {
                crc32::ieee(&updated)
            } else {
                bail!(
                    "{}: existing checksum does not match; refusing to write",
                    file.name
                );
            };
            edits.push((rel.join(crc_name), old, next.to_le_bytes().to_vec()));
        }
    }

    for op in &unverified {
        warnings.push(format!(
            "NOT YET VERIFIED against a vendor save: {op} (the reference save to make is listed in local notes)"
        ));
    }
    let mut report = PointsReport {
        source: source.clone(),
        data_directory: data_directory.into(),
        output: None,
        added_groups,
        renamed_groups,
        added_points,
        changed_points,
        deleted_points,
        deleted_groups,
        attribute_changes,
        unverified_operations: unverified.into_iter().collect(),
        written_files: edits.iter().map(|e| e.0.to_string_lossy().into_owned()).collect(),
        warnings,
        validation: "reopen the copy in the UWin database tool and check the points; then compile the algorithm (new points get new packed indices) and download database + algorithm; operator stations need the updated project",
    };
    if let Some(output) = output {
        report.output = Some(publish_copy(&source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(id: u32, name: &str, members: &[u32]) -> Group {
        Group {
            id,
            name: gbk_field(name, 16, "group").unwrap().try_into().unwrap(),
            reserved: vec![0; GROUP_FIXED - 24],
            members: members.to_vec(),
        }
    }

    #[test]
    fn groups_round_trip() {
        let header = vec![0u8; HEADER];
        let groups = vec![group(0x100, "A", &[1, 2]), group(0x102, "B", &[])];
        let bytes = render_groups(&header, &groups);
        assert_eq!(bytes.len(), HEADER + 2 * GROUP_FIXED + 8);
        let back = parse_groups(&bytes).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].members, vec![1, 2]);
        assert_eq!(c_text(&back[1].name), "B");
        assert!(parse_groups(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn point_groups_are_read_from_dgrp_db() {
        let header = vec![0u8; HEADER];
        let groups = vec![group(0x100, "A", &[1, 2]), group(0x102, "B", &[70000, 5])];
        let bytes = render_groups(&header, &groups);
        let parsed = parse_point_groups(&bytes).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "A");
        assert_eq!(parsed[0].members, vec![1, 2]);
        assert_eq!(parsed[1].members, vec![5]);

        let dir = std::env::temp_dir().join(format!("snet-dgrp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(read_point_groups(&dir).unwrap().is_empty());
        fs::write(dir.join("dgrp.db"), &bytes).unwrap();
        assert_eq!(read_point_groups(&dir).unwrap(), parsed);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_and_values_are_validated() {
        assert!(check_tag("TAG1001_K").is_ok());
        assert!(check_tag("1ABC").is_err());
        assert!(check_tag("A-B").is_err());
        assert!(check_group_name("PRG_CALC_2_6").is_ok());
        assert!(check_group_name("PRG_CALC_2_6_INVALID").is_err());
        assert_eq!(
            initial_bytes(PointType::Float, 2.6, "K").unwrap(),
            2.6f32.to_le_bytes()
        );
        assert_eq!(
            initial_bytes(PointType::Int, 1.0, "EN").unwrap(),
            1i32.to_le_bytes()
        );
        assert!(initial_bytes(PointType::Int, 0.5, "EN").is_err());
        assert!(gbk_field("示例配比K", 64, "d").is_ok());
        assert!(gbk_field(&"长".repeat(40), 64, "d").is_err());
    }

    #[test]
    fn unit_specs_resolve_by_id_and_symbol() {
        let units = UnitCatalog::parse_ini(b"2049=degC\n16384=m3/h\n").unwrap();
        assert_eq!(
            resolve_unit(&UnitSpec::Id(2049), Some(&units), "T").unwrap(),
            2049
        );
        assert_eq!(
            resolve_unit(&UnitSpec::Name("m3/h".into()), Some(&units), "T").unwrap(),
            16384
        );
        assert!(resolve_unit(&UnitSpec::Id(5), Some(&units), "T").is_err());
        assert!(resolve_unit(&UnitSpec::Id(0x8001), None, "T").is_err());
        assert!(resolve_unit(&UnitSpec::Name("m3/h".into()), None, "T").is_err());
        assert!(resolve_unit(&UnitSpec::Name("nope".into()), Some(&units), "T").is_err());
        // Without a table an id is accepted as it is.
        assert_eq!(resolve_unit(&UnitSpec::Id(7), None, "T").unwrap(), 7);
    }
}
