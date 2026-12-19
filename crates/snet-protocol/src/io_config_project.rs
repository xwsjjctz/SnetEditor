//! Project-level hardware edits: apply a [`HardwareOp`] to a station's `DesignIO.cfg`
//! (+ `.hash`) and `CfgPos.cfg`, writing a **new project directory only**, and report the
//! point links the change touches.
//!
//! **Status: not yet verified against a vendor save.** Every report says so. The point
//! database (`rdb/*.db`) is *not* written here; [`RdbRequirement`] and [`AffectedLink`] are
//! the data the rdb writer needs. Also exposes an in-memory round-trip check of the three
//! container files (`DesignIO.cfg`, `CfgPos.cfg`, `Cfg/struct.tmp`) for real projects.

use crate::{
    blackbox::{
        decode_project_file, inspect_project_file, reencode_project_file,
        reencode_project_file_resized,
    },
    cfg_pos::CfgPos,
    crc32,
    io_config::{
        field, vendor_board_kind, CabinetEffect, DesignIoImage, HardwareOp, VendorBoardKind,
        ANALOG_CHANNELS,
    },
    io_design::design_files,
    project::{parse_project_directory, ProjectPoint, ProjectValueType},
    project_mapping::{encrypted, manifest, publish_copy, read_plain, ProjectEdit},
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const VALIDATION: &str = "NOT verified against a vendor save: layouts and semantics are from file-format analysis of UWin 1.07a samples; open the copy in the vendor hardware tool and compare before any field use";

/// What an edit does to the point links of the station.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkImpact {
    /// The linked module is deleted.
    ModuleRemoved,
    /// The linked channel no longer exists on the new board.
    ChannelGone,
    /// Analog / digital class of the board no longer matches the point.
    KindMismatch,
    /// The channel direction (AI/AO) changes or the channel is cleared.
    DirectionChanged,
    /// The channel's range type changes (engineering scale may no longer fit).
    SignalChanged,
    /// The module is replaced / re-created with default channel records.
    ModuleRebuilt,
    /// The point already pointed at a slot that had no module; it is backed again.
    DanglingNowBacked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RdbLinkAction {
    /// The link must be cleared (or the point deleted) by the rdb writer.
    Unlink,
    /// Keep the link, a human must check scale / type.
    Review,
}

#[derive(Clone, Debug, Serialize)]
pub struct AffectedLink {
    pub tag: String,
    pub packed_index: u16,
    pub slot: u8,
    pub channel: u8,
    pub impact: LinkImpact,
    pub action: RdbLinkAction,
    pub detail: String,
}

/// What the rdb side must do for an operation, as data for the rdb writer.
#[derive(Clone, Debug, Serialize)]
pub struct RdbRequirement {
    pub operation: &'static str,
    pub files: Vec<&'static str>,
    pub requirement: String,
}

/// Points of one station that link to the slots / channels `op` touches.
/// `points` must already be filtered to the edited station.
pub fn affected_links(
    before: &DesignIoImage,
    op: &HardwareOp,
    points: &[ProjectPoint],
) -> Vec<AffectedLink> {
    let linked = |slots: &[u8]| {
        points
            .iter()
            .filter_map(move |p| {
                let (m, c) = (p.module_address?, p.channel?);
                slots.contains(&m).then_some((p, m, c))
            })
            .collect::<Vec<_>>()
    };
    let group_slots = |slot: u8| -> Vec<u8> {
        before
            .group_of(slot)
            .map(|g| g.slots().collect())
            .unwrap_or_default()
    };
    let make = |p: &ProjectPoint, m: u8, c: u8, impact, action, detail: String| AffectedLink {
        tag: p.tag.clone(),
        packed_index: p.packed_index,
        slot: m,
        channel: c,
        impact,
        action,
        detail,
    };
    let mut out = Vec::new();
    match op {
        HardwareOp::AddModule {
            slot, redundancy, ..
        } => {
            let slots: Vec<u8> = (*slot..*slot + redundancy.copies() as u8).collect();
            for (p, m, c) in linked(&slots) {
                out.push(make(
                    p,
                    m,
                    c,
                    LinkImpact::DanglingNowBacked,
                    RdbLinkAction::Review,
                    "the point already linked this empty slot; the new module backs it".into(),
                ));
            }
        }
        HardwareOp::DeleteModule { slot } => {
            for (p, m, c) in linked(&group_slots(*slot)) {
                out.push(make(
                    p,
                    m,
                    c,
                    LinkImpact::ModuleRemoved,
                    RdbLinkAction::Unlink,
                    "the vendor leaves the link in place; it dangles after the delete".into(),
                ));
            }
        }
        HardwareOp::ChangeBoard {
            slot, board_type, ..
        } => {
            let new_channels = channel_count(*board_type);
            let new_kind = vendor_board_kind(*board_type);
            for (p, m, c) in linked(&group_slots(*slot)) {
                let (impact, action, detail) = if new_channels.is_some_and(|n| c >= n) {
                    (
                        LinkImpact::ChannelGone,
                        RdbLinkAction::Unlink,
                        format!("channel {c} does not exist on board {board_type:#04x}"),
                    )
                } else if kind_mismatch(new_kind, p.value_type) {
                    (
                        LinkImpact::KindMismatch,
                        RdbLinkAction::Unlink,
                        format!("{:?} point on a {new_kind:?} board", p.value_type),
                    )
                } else {
                    (
                        LinkImpact::ModuleRebuilt,
                        RdbLinkAction::Review,
                        "channel records reset to the new board's defaults".into(),
                    )
                };
                out.push(make(p, m, c, impact, action, detail));
            }
        }
        HardwareOp::SetRedundancy { slot, .. } => {
            for (p, m, c) in linked(&group_slots(*slot)) {
                out.push(make(
                    p,
                    m,
                    c,
                    LinkImpact::ModuleRebuilt,
                    RdbLinkAction::Review,
                    "channel records reset to defaults; links keep the group's base slot".into(),
                ));
            }
        }
        HardwareOp::SetChannelSignal {
            slot,
            channel,
            signal_type,
        } => {
            let old = before.channel(
                before.group_of(*slot).map_or(*slot, |g| g.base_slot),
                *channel,
            );
            for (p, m, c) in linked(&group_slots(*slot)) {
                if c == *channel {
                    out.push(make(
                        p,
                        m,
                        c,
                        LinkImpact::SignalChanged,
                        RdbLinkAction::Review,
                        format!(
                            "range type {:#04x} -> {:#04x}; check the engineering scale",
                            old.map_or(0, |v| v.signal_type),
                            old.map_or(*signal_type & 0x1F, |v| (v.signal_type & 0xE0)
                                | (*signal_type & 0x1F))
                        ),
                    ));
                }
            }
        }
        HardwareOp::SetChannelBlk {
            slot,
            channel,
            signal_type,
            ..
        } => {
            let base = before.group_of(*slot).map_or(*slot, |g| g.base_slot);
            let old = before.channel(base, *channel).map_or(0, |v| v.signal_type);
            let direction_changes = *signal_type == 0 || (old & 0xE0) != (*signal_type & 0xE0);
            for (p, m, c) in linked(&group_slots(*slot)) {
                if c == *channel {
                    let (impact, action, detail) = if direction_changes && old != 0 {
                        (
                            LinkImpact::DirectionChanged,
                            RdbLinkAction::Unlink,
                            format!("signal byte {old:#04x} -> {signal_type:#04x}"),
                        )
                    } else {
                        (
                            LinkImpact::SignalChanged,
                            RdbLinkAction::Review,
                            format!("signal byte {old:#04x} -> {signal_type:#04x}"),
                        )
                    };
                    out.push(make(p, m, c, impact, action, detail));
                }
            }
        }
        HardwareOp::SetTerminal { .. } | HardwareOp::SetPollTime { .. } => {}
    }
    out
}

fn channel_count(board_type: u8) -> Option<u8> {
    match board_type {
        1..=6 => Some(ANALOG_CHANNELS as u8),
        0x41..=0x45 => Some(32),
        0x46 => Some(16),
        _ => None,
    }
}

fn kind_mismatch(kind: Option<VendorBoardKind>, value: ProjectValueType) -> bool {
    matches!(
        (kind, value),
        (Some(VendorBoardKind::Digital), ProjectValueType::Float32)
            | (Some(VendorBoardKind::Analog), ProjectValueType::Int32)
    )
}

/// The rdb-side consequences of `op`, from the behaviour observed in the vendor tool.
pub fn rdb_requirements(op: &HardwareOp) -> Vec<RdbRequirement> {
    let links = vec![
        "rdb/dev.db",
        "rdb/dev_v1.db",
        "rdb/dev_c.db",
        "rdb/dev_v1_c.db",
    ];
    let vendor_noop = "the vendor tool does not write the point database for this operation";
    match op {
        HardwareOp::AddModule { .. } => vec![RdbRequirement {
            operation: "add_module",
            files: vec![],
            requirement: format!(
                "{vendor_noop}. New points can be linked to the new channels afterwards (dev.db +2 flag, +14 channel, +15 slot; dev_v1.db the same link, see project_mapping)."
            ),
        }],
        HardwareOp::DeleteModule { .. } => vec![RdbRequirement {
            operation: "delete_module",
            files: links,
            requirement: format!(
                "{vendor_noop}; points linked to the removed slot(s) keep their link and dangle. The rdb writer should unlink them (clear the I/O flag at dev.db +2 / dev_v1.db +2 and the module/channel bytes) or delete the points, then recompute the *_c.db CRC32. What the vendor point editor writes for an unlinked point is not yet captured."
            ),
        }],
        HardwareOp::ChangeBoard { .. } | HardwareOp::SetRedundancy { .. } => vec![RdbRequirement {
            operation: "change_board / set_redundancy",
            files: links,
            requirement: format!(
                "{vendor_noop}; implemented as delete + add of the module. Links to channels that no longer exist or whose board class changed must be unlinked; the rest keep their slot/channel and need a scale review."
            ),
        }],
        HardwareOp::SetChannelSignal { .. } | HardwareOp::SetChannelBlk { .. } => {
            vec![RdbRequirement {
                operation: "set_channel_signal / set_channel_blk",
                files: vec!["rdb/dev.db", "rdb/dev_v1.db"],
                requirement: format!(
                    "{vendor_noop}; the link stays valid but the point's engineering range (dev.db +44 flag, +48 high, +52 low) was set for the old range type and should be reviewed. A direction change (AI <-> AO) must unlink."
                ),
            }]
        }
        HardwareOp::SetTerminal { .. } | HardwareOp::SetPollTime { .. } => vec![RdbRequirement {
            operation: "set_terminal / set_poll_time",
            files: vec![],
            requirement: "no rdb change".into(),
        }],
    }
}

#[derive(Debug, Serialize)]
pub struct HardwareEditReport {
    pub source: PathBuf,
    pub data_directory: String,
    pub operation: HardwareOp,
    pub slots_written: Vec<u8>,
    pub slots_cleared: Vec<u8>,
    /// Cabinet position used / removed in `CfgPos.cfg`, when the file exists.
    pub cabinet_position: Option<u16>,
    pub warnings: Vec<String>,
    pub affected_links: Vec<AffectedLink>,
    pub rdb_requirements: Vec<RdbRequirement>,
    pub written_files: Vec<String>,
    pub output: Option<PathBuf>,
    pub validation: &'static str,
}

fn station_number(data_directory: &str) -> Result<u8> {
    let digits = data_directory
        .strip_prefix("Data")
        .context("expected DataNN directory")?;
    ensure!(
        digits.len() == 2 && digits.bytes().all(|b| b.is_ascii_digit()),
        "expected DataNN directory"
    );
    let n: u8 = digits.parse()?;
    ensure!((1..=62).contains(&n), "invalid station directory");
    Ok(n)
}

fn repack_resized(original: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    if encrypted(original) {
        Ok(reencode_project_file_resized(original, plain)?)
    } else {
        Ok(plain.to_vec())
    }
}

/// Apply `op` to `data_directory` of the project at `source`. Without `output` this is a
/// dry run (nothing is written); with it a complete verified copy is published and the
/// source is never touched.
pub fn edit_station_hardware(
    source: &Path,
    data_directory: &str,
    op: &HardwareOp,
    output: Option<&Path>,
) -> Result<HardwareEditReport> {
    let number = station_number(data_directory)?;
    let source = source.canonicalize()?;
    let source_manifest = manifest(&source)?;

    let design_rel = PathBuf::from(data_directory)
        .join("cfg")
        .join("DesignIO.cfg");
    let design_original = fs::read(source.join(&design_rel))
        .with_context(|| format!("missing {}", design_rel.display()))?;
    let mut image = DesignIoImage::parse(&design_original)?;
    let hash_rel = PathBuf::from(data_directory)
        .join("cfg")
        .join("DesignIO.cfg.hash");
    let old_hash = fs::read(source.join(&hash_rel)).ok();
    if let Some(h) = &old_hash {
        ensure!(
            *h == crc32::ieee(&design_original).to_le_bytes(),
            "DesignIO.cfg.hash does not match; refusing to write"
        );
    }

    let before = image.clone();
    let outcome = image.apply(op)?;
    let mut warnings = outcome.warnings.clone();
    let design_updated = image.to_bytes();

    let mut edits: Vec<ProjectEdit> = Vec::new();

    // Cabinet positions.
    let pos_rel = PathBuf::from(data_directory).join("cfg").join("CfgPos.cfg");
    let mut cabinet_position = None;
    if outcome.cabinet != CabinetEffect::Keep {
        match fs::read(source.join(&pos_rel)) {
            Ok(original) => {
                let plain = read_plain(&source.join(&pos_rel))?;
                let mut pos = CfgPos::parse(&plain)?;
                match outcome.cabinet {
                    CabinetEffect::Add { slot, position } => {
                        cabinet_position = Some(pos.add_module(slot, position)?);
                        if position.is_none() {
                            warnings.push(format!(
                                "cabinet position {} chosen as the lowest free one (the vendor dialog default); pass cabinet_position to match the physical layout",
                                cabinet_position.unwrap_or_default()
                            ));
                        }
                    }
                    CabinetEffect::Remove { slot } => {
                        cabinet_position = pos.position_of(slot);
                        if !pos.remove_slot(slot) {
                            warnings.push(format!("CfgPos.cfg had no entry for slot {slot}"));
                        }
                    }
                    CabinetEffect::Keep => {}
                }
                let updated = repack_resized(&original, &pos.to_bytes())?;
                edits.push((pos_rel, original, updated));
            }
            Err(_) => warnings.push(
                "CfgPos.cfg is missing: the vendor rebuilds the cabinet layout from the design on next open; nothing written for it"
                    .into(),
            ),
        }
    }

    // Point links touched by the change.
    let links = match parse_project_directory(&source, None) {
        Ok(catalog) if catalog.data_directory.eq_ignore_ascii_case(data_directory) => {
            let points: Vec<ProjectPoint> = catalog
                .points
                .into_iter()
                .filter(|p| p.station == number - 1 && p.module_address.is_some())
                .collect();
            affected_links(&before, op, &points)
        }
        Ok(catalog) => {
            warnings.push(format!(
                "point catalogue is for {} not {data_directory}; affected links not computed",
                catalog.data_directory
            ));
            Vec::new()
        }
        Err(e) => {
            warnings.push(format!(
                "point catalogue unavailable ({e}); affected links not computed"
            ));
            Vec::new()
        }
    };

    match &old_hash {
        Some(h) => edits.push((
            hash_rel,
            h.clone(),
            crc32::ieee(&design_updated).to_le_bytes().to_vec(),
        )),
        None => warnings.push("DesignIO.cfg.hash is missing; none written".into()),
    }
    edits.push((design_rel, design_original, design_updated));

    let mut report = HardwareEditReport {
        source: source.clone(),
        data_directory: data_directory.into(),
        operation: op.clone(),
        slots_written: outcome.slots_written,
        slots_cleared: outcome.slots_cleared,
        cabinet_position,
        warnings,
        affected_links: links,
        rdb_requirements: rdb_requirements(op),
        written_files: edits
            .iter()
            .map(|e| e.0.to_string_lossy().into_owned())
            .collect(),
        output: None,
        validation: VALIDATION,
    };
    if let Some(output) = output {
        report.output = Some(publish_copy(&source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

/// `Cfg/struct.tmp`: the structure-template cache (opaque here). Not hardware data;
/// carried as an opaque payload so the container can be repacked unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructTmp {
    plain: Vec<u8>,
}

impl StructTmp {
    pub fn parse(plain: &[u8]) -> Result<Self> {
        ensure!(!plain.is_empty(), "struct.tmp payload is empty");
        Ok(Self {
            plain: plain.to_vec(),
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.plain.clone()
    }

    pub fn len(&self) -> usize {
        self.plain.len()
    }

    pub fn is_empty(&self) -> bool {
        self.plain.is_empty()
    }
}

#[derive(Debug, Serialize)]
pub struct RoundTripEntry {
    pub file: String,
    pub kind: &'static str,
    pub plain_bytes: usize,
    /// parse -> serialize reproduces the payload.
    pub payload_identical: bool,
    /// encrypted files: decode -> re-encode reproduces the file byte for byte.
    pub container_identical: Option<bool>,
    /// `.hash` companion equals CRC32(LE) of the file.
    pub hash_ok: Option<bool>,
    pub error: Option<String>,
}

/// In-memory check that parse -> serialize is the identity for every `DesignIO.cfg`,
/// `CfgPos.cfg` and `Cfg/struct.tmp` of a project. Reads only; writes nothing.
pub fn round_trip_project(project: &Path) -> Result<Vec<RoundTripEntry>> {
    let mut out = Vec::new();
    let mut entry =
        |file: String, kind: &'static str, check: &dyn Fn() -> Result<RoundTripEntry>| {
            out.push(check().unwrap_or_else(|e| RoundTripEntry {
                file,
                kind,
                plain_bytes: 0,
                payload_identical: false,
                container_identical: None,
                hash_ok: None,
                error: Some(format!("{e:#}")),
            }));
        };
    for (name, _, path) in design_files(project, None)? {
        let rel = format!("{name}/cfg/DesignIO.cfg");
        entry(rel.clone(), "design_io", &|| {
            let bytes = fs::read(&path)?;
            let image = DesignIoImage::parse(&bytes)?;
            let hash = fs::read(path.with_extension("cfg.hash")).ok();
            Ok(RoundTripEntry {
                file: rel.clone(),
                kind: "design_io",
                plain_bytes: bytes.len(),
                payload_identical: image.to_bytes() == bytes,
                container_identical: None,
                hash_ok: hash
                    .map(|h| h == image.hash_bytes() && h == crc32::ieee(&bytes).to_le_bytes()),
                error: None,
            })
        });
        let pos_path = path.with_file_name("CfgPos.cfg");
        if pos_path.is_file() {
            let rel = format!("{name}/cfg/CfgPos.cfg");
            entry(rel.clone(), "cfg_pos", &|| {
                container_round_trip(&pos_path, &rel, "cfg_pos", |p| {
                    Ok(CfgPos::parse(p)?.to_bytes())
                })
            });
        }
    }
    let tmp = project.join("Cfg").join("struct.tmp");
    if tmp.is_file() {
        entry("Cfg/struct.tmp".into(), "struct_tmp", &|| {
            container_round_trip(&tmp, "Cfg/struct.tmp", "struct_tmp", |p| {
                Ok(StructTmp::parse(p)?.to_bytes())
            })
        });
    }
    Ok(out)
}

fn container_round_trip(
    path: &Path,
    rel: &str,
    kind: &'static str,
    serialize: impl Fn(&[u8]) -> Result<Vec<u8>>,
) -> Result<RoundTripEntry> {
    let original = fs::read(path)?;
    if !encrypted(&original) {
        let again = serialize(&original)?;
        return Ok(RoundTripEntry {
            file: rel.into(),
            kind,
            plain_bytes: original.len(),
            payload_identical: again == original,
            container_identical: None,
            hash_ok: None,
            error: None,
        });
    }
    let info = inspect_project_file(&original)?;
    let plain = decode_project_file(&original)?;
    ensure!(
        plain.len() == info.plaintext_bytes,
        "decoded length differs from the header"
    );
    let again = serialize(&plain)?;
    let repacked = reencode_project_file(&original, &again);
    Ok(RoundTripEntry {
        file: rel.into(),
        kind,
        plain_bytes: plain.len(),
        payload_identical: again == plain,
        container_identical: Some(matches!(&repacked, Ok(r) if *r == original)),
        hash_ok: None,
        error: repacked.err().map(|e| e.to_string()),
    })
}

/// Convenience: channel counts of a design's modules keyed by slot, for callers building a
/// link report themselves.
pub fn module_channel_counts(image: &DesignIoImage) -> Vec<(u8, Option<u8>)> {
    (0..crate::io_config::SLOT_COUNT as u8)
        .filter(|&s| image.is_configured(s))
        .map(|s| (s, channel_count(image.block(s)[field::BOARD_TYPE])))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blackbox::{encode_large_with_metadata, WireAlgorithm};
    use crate::io_config::{rec, Redundancy};
    use crate::io_design::DESIGN_IO_LEN;

    fn encrypt_v2(plain: &[u8]) -> Vec<u8> {
        assert!(plain.len() < 4096);
        let mut metadata = [0u8; 20];
        metadata[..16].copy_from_slice(b"project-test-key");
        let wrapped =
            encode_large_with_metadata(plain, WireAlgorithm::Camellia128, metadata).unwrap();
        let mut file = vec![0u8; 26];
        file[0] = 0x43;
        file[1] = 0x02;
        file[6..10].copy_from_slice(&(wrapped.len() as u32).to_le_bytes());
        file[10..26].copy_from_slice(&[0xA5; 16]);
        file.extend_from_slice(&wrapped);
        file
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("snet-io-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn synthetic_project(root: &Path) {
        fs::create_dir_all(root.join("Data01/cfg")).unwrap();
        fs::create_dir_all(root.join("Cfg")).unwrap();
        fs::write(root.join("ProjectCfg.cfg"), b"synthetic").unwrap();
        let mut design = vec![0u8; DESIGN_IO_LEN];
        design[0x08..0x0B].copy_from_slice(b"CS1");
        design[0x70] = 5;
        let mut image = DesignIoImage::parse(&design).unwrap();
        for (slot, board, terminal) in [(0u8, 6u8, 0x11u8), (1, 0x41, 0x31)] {
            image
                .apply(&HardwareOp::AddModule {
                    slot,
                    board_type: board,
                    terminal,
                    redundancy: Redundancy::Single,
                    cabinet_position: Some(slot + 1),
                    poll_time: None,
                })
                .unwrap();
        }
        let bytes = image.to_bytes();
        fs::write(root.join("Data01/cfg/DesignIO.cfg"), &bytes).unwrap();
        fs::write(
            root.join("Data01/cfg/DesignIO.cfg.hash"),
            crc32::ieee(&bytes).to_le_bytes(),
        )
        .unwrap();
        let mut pos = vec![0u8; 0x40];
        pos[..4].copy_from_slice(b"CAB4");
        pos[0x10] = 3;
        pos[0x12] = 1;
        for (p, s, f) in [(0u16, 0xFFu8, 1u8), (1, 0, 0), (2, 1, 0)] {
            pos.extend_from_slice(&p.to_le_bytes());
            pos.extend_from_slice(&[0, 0, s, 0, f, 0]);
        }
        let mut cab = [0u8; 0x50];
        cab[0] = 1;
        pos.extend_from_slice(&cab);
        fs::write(root.join("Data01/cfg/CfgPos.cfg"), encrypt_v2(&pos)).unwrap();
        fs::write(root.join("Cfg/struct.tmp"), encrypt_v2(&vec![0u8; 3000])).unwrap();
    }

    #[test]
    fn round_trip_covers_the_three_files() {
        let root = tmp_dir("rt");
        synthetic_project(&root);
        let report = round_trip_project(&root).unwrap();
        assert_eq!(report.len(), 3);
        for e in &report {
            assert!(e.payload_identical, "{e:?}");
            assert!(e.error.is_none(), "{e:?}");
        }
        assert_eq!(report[0].hash_ok, Some(true));
        assert_eq!(report[1].container_identical, Some(true));
        assert_eq!(report[2].container_identical, Some(true));
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn edits_publish_a_new_directory_and_leave_the_source_alone() {
        let root = tmp_dir("edit");
        let source = root.join("src");
        synthetic_project(&source);
        let before = manifest(&source).unwrap();
        let out = root.join("out");
        let report = edit_station_hardware(
            &source,
            "Data01",
            &HardwareOp::AddModule {
                slot: 2,
                board_type: 5,
                terminal: 0x11,
                redundancy: Redundancy::Single,
                cabinet_position: Some(7),
                poll_time: None,
            },
            Some(&out),
        )
        .unwrap();
        assert_eq!(
            manifest(&source).unwrap(),
            before,
            "source must stay untouched"
        );
        assert_eq!(report.cabinet_position, Some(7));
        assert!(report.validation.starts_with("NOT verified"));
        assert!(report
            .written_files
            .iter()
            .any(|f| f.ends_with("CfgPos.cfg")));

        let design = fs::read(out.join("Data01/cfg/DesignIO.cfg")).unwrap();
        let image = DesignIoImage::parse(&design).unwrap();
        assert!(image.is_configured(2));
        assert_eq!(
            fs::read(out.join("Data01/cfg/DesignIO.cfg.hash")).unwrap(),
            crc32::ieee(&design).to_le_bytes()
        );
        let pos = CfgPos::parse(&read_plain(&out.join("Data01/cfg/CfgPos.cfg")).unwrap()).unwrap();
        assert_eq!(pos.position_of(2), Some(7));
        assert_eq!(pos.positions.len(), 4);

        // deleting it again restores the original design and cabinet layout bytes
        let out2 = root.join("out2");
        edit_station_hardware(
            &out,
            "Data01",
            &HardwareOp::DeleteModule { slot: 2 },
            Some(&out2),
        )
        .unwrap();
        assert_eq!(
            fs::read(out2.join("Data01/cfg/DesignIO.cfg")).unwrap(),
            fs::read(source.join("Data01/cfg/DesignIO.cfg")).unwrap()
        );
        assert_eq!(
            read_plain(&out2.join("Data01/cfg/CfgPos.cfg")).unwrap(),
            read_plain(&source.join("Data01/cfg/CfgPos.cfg")).unwrap()
        );
        // an existing output directory is never overwritten
        assert!(edit_station_hardware(
            &source,
            "Data01",
            &HardwareOp::SetPollTime {
                slot: 0,
                poll_time: 100
            },
            Some(&out2)
        )
        .is_err());
        fs::remove_dir_all(root).ok();
    }

    /// Real projects: `SNET_IO_ROUNDTRIP_PROJECTS` = project directories separated by `;`.
    /// Reads only; compares in memory.
    #[test]
    #[ignore = "needs SNET_IO_ROUNDTRIP_PROJECTS=<project>;<project>"]
    fn real_projects_round_trip_byte_for_byte() {
        let Ok(list) = std::env::var("SNET_IO_ROUNDTRIP_PROJECTS") else {
            panic!("set SNET_IO_ROUNDTRIP_PROJECTS");
        };
        for dir in list.split(';').filter(|s| !s.is_empty()) {
            let report = round_trip_project(Path::new(dir)).unwrap();
            assert!(!report.is_empty(), "no hardware files under {dir}");
            for e in &report {
                eprintln!(
                    "{} {} plain={} payload={} container={:?} hash={:?}",
                    dir,
                    e.file,
                    e.plain_bytes,
                    e.payload_identical,
                    e.container_identical,
                    e.hash_ok
                );
                assert!(e.error.is_none(), "{e:?}");
                assert!(e.payload_identical, "{e:?}");
                assert_ne!(e.container_identical, Some(false), "{e:?}");
                assert_ne!(e.hash_ok, Some(false), "{e:?}");
            }
        }
    }

    /// Rebuilds every supported module of a real design from a blank one with the offline
    /// operations and compares the blocks byte for byte. This is the strongest check short of
    /// a vendor save: the vendor wrote those blocks through the same code paths.
    #[test]
    #[ignore = "needs SNET_IO_ROUNDTRIP_PROJECTS=<project>;<project>"]
    fn real_designs_are_reproduced_by_the_offline_operations() {
        use crate::io_config::{CHANNEL_LEN, CHANNEL_OFFSET};
        let Ok(list) = std::env::var("SNET_IO_ROUNDTRIP_PROJECTS") else {
            panic!("set SNET_IO_ROUNDTRIP_PROJECTS");
        };
        let mut compared = 0;
        for dir in list.split(';').filter(|s| !s.is_empty()) {
            for (name, _, path) in design_files(Path::new(dir), None).unwrap() {
                let real = DesignIoImage::parse(&fs::read(path).unwrap()).unwrap();
                let mut blank_bytes = vec![0u8; DESIGN_IO_LEN];
                blank_bytes[0x70] = real.station_type();
                let mut built = DesignIoImage::parse(&blank_bytes).unwrap();
                for group in real.groups() {
                    let base = real.block(group.base_slot);
                    let board = base[field::BOARD_TYPE];
                    if !crate::io_config::supported_board(board) {
                        continue;
                    }
                    built
                        .apply(&HardwareOp::AddModule {
                            slot: group.base_slot,
                            board_type: board,
                            terminal: base[field::TERMINAL],
                            redundancy: group.redundancy,
                            cabinet_position: None,
                            poll_time: Some(base[field::POLL_TIME]),
                        })
                        .unwrap();
                    if (1..=6).contains(&board) {
                        for c in 0..ANALOG_CHANNELS as u8 {
                            let at = CHANNEL_OFFSET + usize::from(c) * CHANNEL_LEN;
                            let sig = base[at + 1];
                            let now = built.block(group.base_slot)[at + 1];
                            if board == 4 {
                                if sig != 0 {
                                    built
                                        .apply(&HardwareOp::SetChannelBlk {
                                            slot: group.base_slot,
                                            channel: c,
                                            signal_type: sig,
                                            channel_module: base[at + 6],
                                        })
                                        .unwrap();
                                }
                            } else if sig != now {
                                built
                                    .apply(&HardwareOp::SetChannelSignal {
                                        slot: group.base_slot,
                                        channel: c,
                                        signal_type: sig,
                                    })
                                    .unwrap();
                            }
                        }
                    }
                    for s in group.slots() {
                        let (a, b) = (real.block(s), built.block(s));
                        let diffs: Vec<String> = (0..a.len())
                            .filter(|&i| a[i] != b[i])
                            .map(|i| format!("+{i:#x}: real {:#04x} built {:#04x}", a[i], b[i]))
                            .collect();
                        assert!(
                            diffs.is_empty(),
                            "{dir} {name} slot {s} (board {board:#04x}) differs: {diffs:?}"
                        );
                        compared += 1;
                    }
                }
            }
        }
        eprintln!("{compared} module blocks reproduced byte for byte");
        assert!(compared > 0);

        // Cabinet layout: remove every module placement and put them back.
        for dir in list.split(';').filter(|s| !s.is_empty()) {
            for (_, _, path) in design_files(Path::new(dir), None).unwrap() {
                let pos_path = path.with_file_name("CfgPos.cfg");
                let Ok(plain) = read_plain(&pos_path) else {
                    continue;
                };
                let real = CfgPos::parse(&plain).unwrap();
                let mut rebuilt = real.clone();
                let placed: Vec<_> = real
                    .positions
                    .iter()
                    .filter(|p| p.slot != 0xFF)
                    .map(|p| (p.slot, p.position))
                    .collect();
                for (slot, _) in &placed {
                    assert!(rebuilt.remove_slot(*slot));
                }
                for (slot, position) in placed.iter().rev() {
                    rebuilt.add_module(*slot, Some(*position as u8)).unwrap();
                }
                assert_eq!(rebuilt.to_bytes(), plain, "{dir}: cabinet rebuild differs");
            }
        }
    }

    /// Real project, edit smoke test: `SNET_IO_EDIT_SOURCE` project, `SNET_IO_EDIT_OUT` an
    /// existing empty parent directory for the published copies.
    #[test]
    #[ignore = "needs SNET_IO_EDIT_SOURCE and SNET_IO_EDIT_OUT"]
    fn real_project_edit_smoke() {
        let source = std::env::var("SNET_IO_EDIT_SOURCE").expect("SNET_IO_EDIT_SOURCE");
        let out = PathBuf::from(std::env::var("SNET_IO_EDIT_OUT").expect("SNET_IO_EDIT_OUT"));
        let design = DesignIoImage::parse(
            &fs::read(Path::new(&source).join("Data01/cfg/DesignIO.cfg")).unwrap(),
        )
        .unwrap();
        let free = (0..64u8).find(|&s| !design.is_configured(s)).unwrap();
        let report = edit_station_hardware(
            Path::new(&source),
            "Data01",
            &HardwareOp::AddModule {
                slot: free,
                board_type: 2,
                terminal: 0x14,
                redundancy: Redundancy::Single,
                cabinet_position: None,
                poll_time: None,
            },
            Some(&out.join("add")),
        )
        .unwrap();
        eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
        let back = edit_station_hardware(
            &out.join("add"),
            "Data01",
            &HardwareOp::DeleteModule { slot: free },
            Some(&out.join("add_then_delete")),
        )
        .unwrap();
        eprintln!("{}", serde_json::to_string_pretty(&back).unwrap());
        for rel in ["Data01/cfg/DesignIO.cfg", "Data01/cfg/DesignIO.cfg.hash"] {
            assert_eq!(
                fs::read(Path::new(&source).join(rel)).unwrap(),
                fs::read(out.join("add_then_delete").join(rel)).unwrap(),
                "{rel}: add then delete must restore the file"
            );
        }
        assert_eq!(
            read_plain(&Path::new(&source).join("Data01/cfg/CfgPos.cfg")).unwrap(),
            read_plain(&out.join("add_then_delete/Data01/cfg/CfgPos.cfg")).unwrap()
        );
    }

    #[test]
    fn dry_run_writes_nothing_and_a_bad_hash_refuses() {
        let root = tmp_dir("dry");
        synthetic_project(&root);
        let report = edit_station_hardware(
            &root,
            "Data01",
            &HardwareOp::SetChannelSignal {
                slot: 0,
                channel: 1,
                signal_type: 0x2E,
            },
            None,
        )
        .unwrap();
        assert!(report.output.is_none());
        assert_eq!(report.slots_written, vec![0]);
        fs::write(root.join("Data01/cfg/DesignIO.cfg.hash"), [0, 0, 0, 0]).unwrap();
        assert!(edit_station_hardware(
            &root,
            "Data01",
            &HardwareOp::SetPollTime {
                slot: 0,
                poll_time: 100
            },
            None
        )
        .is_err());
        fs::remove_dir_all(root).ok();
    }

    fn point(tag: &str, slot: u8, channel: u8, value_type: ProjectValueType) -> ProjectPoint {
        ProjectPoint {
            station: 0,
            packed_index: u16::from(slot) * 100 + u16::from(channel),
            info_id: 0,
            tag: tag.into(),
            comment: None,
            unit_id: None,
            unit: None,
            engineering_low: None,
            engineering_high: None,
            value_type,
            value_type_code: 0,
            module_address: Some(slot),
            channel: Some(channel),
            base_flags: 0,
            mapping_confidence: "test",
            raw_base: vec![],
            raw_info: None,
            raw_dev: None,
        }
    }

    #[test]
    fn affected_links_follow_the_edit_kind() {
        let mut image = DesignIoImage::parse(&vec![0u8; DESIGN_IO_LEN]).unwrap();
        let mut raw = image.to_bytes();
        raw[0x70] = 5;
        image = DesignIoImage::parse(&raw).unwrap();
        for (slot, board, term) in [(0u8, 6u8, 0x11u8), (1, 0x41, 0x31)] {
            image
                .apply(&HardwareOp::AddModule {
                    slot,
                    board_type: board,
                    terminal: term,
                    redundancy: Redundancy::Single,
                    cabinet_position: None,
                    poll_time: None,
                })
                .unwrap();
        }
        let points = vec![
            point("A", 0, 3, ProjectValueType::Float32),
            point("B", 0, 12, ProjectValueType::Float32),
            point("D", 1, 5, ProjectValueType::Int32),
        ];
        let del = affected_links(&image, &HardwareOp::DeleteModule { slot: 0 }, &points);
        assert_eq!(del.len(), 2);
        assert!(del.iter().all(|l| l.action == RdbLinkAction::Unlink));

        let sig = affected_links(
            &image,
            &HardwareOp::SetChannelSignal {
                slot: 0,
                channel: 3,
                signal_type: 0x2E,
            },
            &points,
        );
        assert_eq!(sig.len(), 1);
        assert_eq!(sig[0].tag, "A");
        assert_eq!(sig[0].impact, LinkImpact::SignalChanged);

        // 5214 -> 5311 (digital): float points mismatch
        let change = affected_links(
            &image,
            &HardwareOp::ChangeBoard {
                slot: 0,
                board_type: 0x41,
                terminal: None,
            },
            &points,
        );
        assert!(change.iter().all(|l| l.impact == LinkImpact::KindMismatch));
        // 5311 -> 5322 (16 channels): channel 5 stays, kind stays digital
        let change = affected_links(
            &image,
            &HardwareOp::ChangeBoard {
                slot: 1,
                board_type: 0x46,
                terminal: None,
            },
            &points,
        );
        assert_eq!(change[0].impact, LinkImpact::ModuleRebuilt);
        assert!(affected_links(
            &image,
            &HardwareOp::SetPollTime {
                slot: 0,
                poll_time: 40
            },
            &points
        )
        .is_empty());
        assert!(!rdb_requirements(&HardwareOp::DeleteModule { slot: 0 }).is_empty());
        let _ = rec::SIGNAL;
    }
}
