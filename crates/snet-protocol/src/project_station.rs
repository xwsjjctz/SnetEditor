//! Offline change of a control station's SNet base address. Never overwrites
//! the source engineering project; `--to` writes a verified new copy.
//!
//! The base address lives at station-record +0x28 and the address count at
//! +0x2C. Receivers map a sender's SNet address to a station with them, so the
//! project and the controllers must agree. The same pair is stored in three
//! files; details in docs/ (local notes).
use super::{
    blackbox::reencode_project_file,
    crc32,
    project_mapping::{encrypted, manifest, publish_copy, read_plain, ProjectEdit},
};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

/// `Data/cfg/DesignIO.cfg` has the size of the vendor's per-station I/O runtime record
/// and starts with a copy of the station record.
const DESIGN_IO_LEN: usize = 0x8CA4;
const NAME: std::ops::Range<usize> = 0x08..0x28;
const ADDRESS: usize = 0x28;
const COUNT: usize = 0x2C;
const STATION_RECORD_LEN: usize = 0x94;
/// `Cfg/PrjStnLinkSfAuth.cfg`: 4-byte entries per station index from 0x40,
/// `[station, base address, address count, 0]`, 0xFF for unused stations.
const LINK_TABLE: usize = 0x40;
const LINK_STATIONS: usize = 63;

#[derive(Debug, Serialize)]
pub struct SnetAddressChange {
    pub file: String,
    pub offset: usize,
    pub before: u8,
    pub after: u8,
}

#[derive(Debug, Serialize)]
pub struct SnetAddressReport {
    pub source: PathBuf,
    pub data_directory: String,
    /// Zero-based station index, as carried in the SNet frame header.
    pub station_index: u8,
    pub station_name: String,
    pub controllers: u8,
    pub before: u8,
    pub after: u8,
    pub output: Option<PathBuf>,
    pub changes: Vec<SnetAddressChange>,
    pub written_files: Vec<String>,
    pub validation: &'static str,
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        bytes
            .get(at..at + 4)
            .context("truncated station record")?
            .try_into()?,
    ))
}

/// Re-encrypts when the original was an encrypted container.
fn repack(original: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    if encrypted(original) {
        Ok(reencode_project_file(original, plain)?)
    } else {
        Ok(plain.to_vec())
    }
}

pub fn set_station_snet_address(
    source: &Path,
    data_directory: &str,
    address: u8,
    output: Option<&Path>,
) -> Result<SnetAddressReport> {
    let digits = data_directory
        .strip_prefix("Data")
        .context("expected DataNN directory")?;
    ensure!(
        digits.len() == 2 && digits.bytes().all(|v| v.is_ascii_digit()),
        "expected DataNN directory"
    );
    let number: u8 = digits.parse()?;
    ensure!(
        (1..=LINK_STATIONS as u8).contains(&number),
        "invalid station directory"
    );
    let station = number - 1;
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    let source_manifest = manifest(&source)?;

    let design_rel = PathBuf::from(data_directory)
        .join("cfg")
        .join("DesignIO.cfg");
    let design_original = fs::read(source.join(&design_rel))
        .with_context(|| format!("missing {}", design_rel.display()))?;
    let mut design = read_plain(&source.join(&design_rel))?;
    ensure!(
        design.len() == DESIGN_IO_LEN,
        "unsupported DesignIO.cfg size {}",
        design.len()
    );
    let name_end = design[NAME]
        .iter()
        .position(|&b| b == 0)
        .context("unterminated station name")?;
    let (name, _, errors) = encoding_rs::GBK.decode(&design[NAME][..name_end]);
    ensure!(!errors && !name.is_empty(), "invalid station name");
    let station_name = name.into_owned();
    let before = design[ADDRESS];
    let count = u32_at(&design, COUNT)?;
    ensure!(
        (1..=4).contains(&count),
        "unexpected controller count {count}"
    );
    let count = count as u8;
    ensure!(
        address != before,
        "station already uses SNet base address {address}"
    );
    let last = u16::from(address) + u16::from(count) - 1;
    ensure!(last <= 254, "SNet addresses {address}..{last} exceed 254");

    let link_rel = PathBuf::from("Cfg").join("PrjStnLinkSfAuth.cfg");
    let link_original = fs::read(source.join(&link_rel))
        .with_context(|| format!("missing {}", link_rel.display()))?;
    let mut link = read_plain(&source.join(&link_rel))?;
    ensure!(
        link.len() >= LINK_TABLE + 4 * LINK_STATIONS,
        "truncated station link table"
    );
    let entry = LINK_TABLE + 4 * usize::from(station);
    ensure!(
        link[entry..entry + 4] == [station, before, count, 0],
        "station link entry does not match DesignIO.cfg"
    );
    // Another configured station must not already own the new addresses.
    for other in 0..LINK_STATIONS {
        let at = LINK_TABLE + 4 * other;
        let (id, base, n) = (link[at], link[at + 1], link[at + 2]);
        if other == usize::from(station) || id == 0xFF {
            continue;
        }
        let (start, end) = (u16::from(base), u16::from(base) + u16::from(n));
        let (new_start, new_end) = (u16::from(address), u16::from(address) + u16::from(count));
        ensure!(
            new_end <= start || end <= new_start,
            "SNet addresses overlap station index {id} ({start}..{})",
            end - 1
        );
    }

    let cfg_rel = PathBuf::from("ProjectCfg.cfg");
    let cfg_original = fs::read(source.join(&cfg_rel))?;
    let mut cfg = read_plain(&source.join(&cfg_rel))?;
    let mut records = Vec::new();
    for at in 0..cfg.len().saturating_sub(STATION_RECORD_LEN - 1) {
        let record = &cfg[at..at + STATION_RECORD_LEN];
        if u32_at(record, 0)? == u32::from(station)
            && record[NAME] == design[NAME]
            && record[ADDRESS] == before
            && u32_at(record, COUNT)? == u32::from(count)
        {
            records.push(at);
        }
    }
    let record = match records.as_slice() {
        [one] => *one,
        [] => bail!("station record for {station_name} not found in ProjectCfg.cfg"),
        _ => bail!("ambiguous station records in ProjectCfg.cfg"),
    };

    let mut changes = Vec::new();
    let mut edits: Vec<ProjectEdit> = Vec::new();
    let mut change = |file: &Path, bytes: &mut Vec<u8>, at: usize| {
        bytes[at] = address;
        changes.push(SnetAddressChange {
            file: file.to_string_lossy().into_owned(),
            offset: at,
            before,
            after: address,
        });
    };
    change(&cfg_rel, &mut cfg, record + ADDRESS);
    change(&link_rel, &mut link, entry + 1);
    change(&design_rel, &mut design, ADDRESS);

    edits.push((cfg_rel, cfg_original.clone(), repack(&cfg_original, &cfg)?));
    edits.push((
        link_rel,
        link_original.clone(),
        repack(&link_original, &link)?,
    ));
    let design_updated = repack(&design_original, &design)?;
    let hash_rel = design_rel.with_extension("cfg.hash");
    if let Ok(old_hash) = fs::read(source.join(&hash_rel)) {
        // UWin keeps CRC32 of the on-disk file next to it.
        ensure!(
            old_hash == crc32::ieee(&design_original).to_le_bytes(),
            "DesignIO.cfg.hash does not match; refusing to write"
        );
        edits.push((
            hash_rel,
            old_hash,
            crc32::ieee(&design_updated).to_le_bytes().to_vec(),
        ));
    }
    edits.push((design_rel, design_original, design_updated));

    let mut report = SnetAddressReport {
        source: source.clone(),
        data_directory: data_directory.into(),
        station_index: station,
        station_name,
        controllers: count,
        before,
        after: address,
        output: None,
        changes,
        written_files: edits
            .iter()
            .map(|e| e.0.to_string_lossy().into_owned())
            .collect(),
        validation: "offline SNet base address only; project ID, versions and controller settings unchanged; reopen, save and compile in UWin before use",
    };
    if let Some(output) = output {
        report.output = Some(publish_copy(&source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

/// The 64-bit wire project ID, stored little-endian in `ProjectCfg.cfg` at
/// plaintext offset 20..28 (the same field `project.rs` reports as
/// `wire_project_id`). The SNet header carries it as low 32 bits at 0x00 and
/// high 32 bits in the trailer; the controller rejects frames that do not match.
pub const PROJECT_ID: std::ops::Range<usize> = 20..28;

#[derive(Debug, Serialize)]
pub struct ProjectIdChange {
    pub file: String,
    pub offset: usize,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Serialize)]
pub struct ProjectIdOccurrence {
    pub file: String,
    pub offset: usize,
    pub id: String,
    pub encrypted: bool,
    pub kind: &'static str,
    pub matches_project: bool,
}

#[derive(Debug, Serialize)]
pub struct ProjectIdScanReport {
    pub source: PathBuf,
    pub project_name: String,
    pub project_id: String,
    pub files_scanned: usize,
    pub occurrences: Vec<ProjectIdOccurrence>,
    pub mismatches: usize,
    pub unclassified: usize,
    pub unreadable: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ProjectIdReport {
    pub source: PathBuf,
    pub project_name: String,
    pub before: String,
    pub after: String,
    pub offset: usize,
    pub scope: &'static str,
    pub changes: Vec<ProjectIdChange>,
    pub checksum_updates: usize,
    pub output: Option<PathBuf>,
    pub written_files: Vec<String>,
    pub validation: &'static str,
}

/// Recognized on-disk copies of the wire project ID. The list is deliberately
/// closed: a byte string that happens to look like the ID elsewhere is reported
/// as unclassified and blocks `set-project-id` rather than being overwritten.
fn recognized_fields(rel: &Path) -> Option<(&'static str, Vec<usize>)> {
    let path = rel.to_string_lossy().replace('\\', "/");
    let name = rel.file_name()?.to_str()?;
    if path == "ProjectCfg.cfg" {
        return Some(("project-cfg", vec![PROJECT_ID.start]));
    }
    if path == "Cfg/Odb/General.cfg" {
        return Some(("odb-general", vec![0x00]));
    }
    if path == "Cfg/Ft.cfg" {
        return Some(("ft", vec![0x08]));
    }
    if path == "Cfg/InterStnSync.cfg" {
        return Some(("inter-stn-sync", vec![0x06]));
    }
    if path == "Cfg/PrjStnLinkSfAuth.cfg" {
        return Some(("prj-stn-link-auth", vec![0x04]));
    }
    if path == "Event/CtlSys.st" {
        return Some(("event-ctl-sys", vec![0x04]));
    }
    if path.starts_with("Cfg/apu/") || (path.starts_with("Data") && path.contains("/apu/")) {
        return match name {
            "ArithID.def" => Some(("apu-arithid", vec![0x10])),
            "eng00001.prj" => Some(("apu-eng1", vec![0x04])),
            "eng00002.prj" => Some(("apu-eng2", vec![0x20])),
            "eng00002.prj.ext" => Some(("apu-eng2-ext", vec![0x20])),
            _ => None,
        };
    }
    if path.starts_with("Data") && path.ends_with("/cfg/DesignIO.cfg") {
        return Some(("design-io", vec![0x8C, 0xA0, 0x160]));
    }
    if path.starts_with("Data") && path.ends_with("/cfg/StnLinkSf.cfg") {
        return Some(("stn-link-sf", vec![0x04]));
    }
    if path.starts_with("Data") && path.ends_with("/cfg/CfgPos.cfg") {
        return Some(("cfg-pos", vec![0x07]));
    }
    if path.starts_with("Data") && path.ends_with("/his/hdb.cfg") {
        return Some(("his-hdb", vec![0x11C]));
    }
    if path.starts_with("Data") && path.ends_with("/web/WebSvrCfg.dat") {
        return Some(("web-svr-cfg", vec![0x2C]));
    }
    if path.starts_with("Data") && path.contains("/rdb/") {
        return match name {
            "alarm.db" => Some(("rdb-alarm", vec![0x0C])),
            "base.db" => Some(("rdb-base", vec![0x0C])),
            "dev.db" => Some(("rdb-dev", vec![0x0C])),
            "dev_v1.db" => Some(("rdb-dev-v1", vec![0x0C])),
            "dgrp.db" => Some(("rdb-dgrp", vec![0x0C])),
            "info.db" => Some(("rdb-info", vec![0x0C])),
            _ => None,
        };
    }
    None
}

fn checksum_like(rel: &Path) -> bool {
    rel.file_name()
        .and_then(|v| v.to_str())
        .is_some_and(|name| name.ends_with(".hash") || name.ends_with("_c.db"))
}

/// The 4-byte CRC32 companion used by UWin for the plain project files.
fn checksum_companion(rel: &Path) -> Option<PathBuf> {
    let name = rel.file_name()?.to_str()?;
    if name.ends_with(".hash") || name.ends_with("_c.db") {
        return None;
    }
    if let Some(stem) = name.strip_suffix(".db") {
        return Some(rel.with_file_name(format!("{stem}_c.db")));
    }
    Some(rel.with_file_name(format!("{name}.hash")))
}

fn find_occurrences(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Vec::new();
    }
    haystack
        .windows(needle.len())
        .enumerate()
        .filter_map(|(offset, window)| (window == needle).then_some(offset))
        .collect()
}

fn read_scan_file(root: &Path, rel: &Path) -> Result<(Vec<u8>, Vec<u8>, bool)> {
    let raw = fs::read(root.join(rel))?;
    let is_encrypted = encrypted(&raw);
    let plain = read_plain(&root.join(rel))?;
    Ok((raw, plain, is_encrypted))
}

/// Read-only inventory of every recognized project-ID copy plus any unexplained
/// occurrence of an ID value already found in a recognized field.
pub fn scan_project_id(source: &Path) -> Result<ProjectIdScanReport> {
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    let source_manifest = manifest(&source)?;
    let catalog = super::parse_project_directory(&source, None)?;
    let cfg = read_plain(&source.join("ProjectCfg.cfg"))?;
    ensure!(cfg.len() >= PROJECT_ID.end, "ProjectCfg.cfg is too short");
    let canonical = u64::from_le_bytes(cfg[PROJECT_ID].try_into().expect("ID range"));

    let mut occurrences = Vec::new();
    let mut known_offsets = HashSet::new();
    let mut unreadable = Vec::new();
    for rel in source_manifest.keys() {
        let Some((kind, offsets)) = recognized_fields(rel) else {
            continue;
        };
        let (_, plain, is_encrypted) = match read_scan_file(&source, rel) {
            Ok(value) => value,
            Err(error) => {
                unreadable.push(format!("{}: {error:#}", rel.display()));
                continue;
            }
        };
        for offset in offsets {
            ensure!(
                plain.len() >= offset + 8,
                "{} is too short for ID at 0x{offset:X}",
                rel.display()
            );
            let value = u64::from_le_bytes(plain[offset..offset + 8].try_into().expect("ID range"));
            known_offsets.insert((rel.clone(), offset));
            occurrences.push(ProjectIdOccurrence {
                file: rel.to_string_lossy().into_owned(),
                offset,
                id: format!("0x{value:016X}"),
                encrypted: is_encrypted,
                kind,
                matches_project: value == canonical,
            });
        }
    }

    // Search every file for IDs already found in a recognized field. This
    // catches an old copy in a file/offset we do not know about.
    let mut candidates = vec![canonical];
    for occurrence in &occurrences {
        let value = u64::from_str_radix(occurrence.id.trim_start_matches("0x"), 16)?;
        if value != 0 && !candidates.contains(&value) {
            candidates.push(value);
        }
    }
    let mut unclassified = 0usize;
    for rel in source_manifest.keys() {
        if checksum_like(rel) {
            continue;
        }
        let (_, plain, is_encrypted) = match read_scan_file(&source, rel) {
            Ok(value) => value,
            Err(error) => {
                unreadable.push(format!("{}: {error:#}", rel.display()));
                continue;
            }
        };
        for candidate in &candidates {
            let pattern = candidate.to_le_bytes();
            for offset in find_occurrences(&plain, &pattern) {
                if known_offsets.contains(&(rel.clone(), offset)) {
                    continue;
                }
                unclassified += 1;
                occurrences.push(ProjectIdOccurrence {
                    file: rel.to_string_lossy().into_owned(),
                    offset,
                    id: format!("0x{candidate:016X}"),
                    encrypted: is_encrypted,
                    kind: "unclassified",
                    matches_project: *candidate == canonical,
                });
            }
        }
    }

    occurrences.sort_by(|a, b| a.file.cmp(&b.file).then(a.offset.cmp(&b.offset)));
    let mismatches = occurrences
        .iter()
        .filter(|occurrence| !occurrence.matches_project)
        .count();
    Ok(ProjectIdScanReport {
        source: source.clone(),
        project_name: catalog.project_name,
        project_id: format!("0x{canonical:016X}"),
        files_scanned: source_manifest.len(),
        occurrences,
        mismatches,
        unclassified,
        unreadable,
    })
}

fn add_checksum_edit(
    source: &Path,
    rel: &Path,
    original: &[u8],
    updated: &[u8],
    edits: &mut Vec<ProjectEdit>,
    edited: &mut HashSet<PathBuf>,
) -> Result<usize> {
    let Some(companion) = checksum_companion(rel) else {
        return Ok(0);
    };
    let path = source.join(&companion);
    if !path.is_file() || edited.contains(&companion) {
        return Ok(0);
    }
    let old = fs::read(&path).with_context(|| format!("cannot read {}", companion.display()))?;
    ensure!(
        old.len() == 4,
        "{} is not a 4-byte CRC32 companion",
        companion.display()
    );
    let old_crc = u32::from_le_bytes(old[..].try_into().expect("CRC32"));
    ensure!(
        old_crc == crc32::ieee(original),
        "{} does not match {}",
        companion.display(),
        rel.display()
    );
    let new = crc32::ieee(updated).to_le_bytes().to_vec();
    if new != old {
        edits.push((companion.clone(), old, new));
        edited.insert(companion);
        return Ok(1);
    }
    Ok(0)
}

/// Rewrite the wire project ID, exporting a verified copy when `output` is set.
///
/// `all` rewrites every recognized copy (ProjectCfg, APU artifacts, ODB, hardware
/// configuration, station-link and RDB headers) and their CRC32 companions. It
/// rejects the operation if a recognized field holds a third value or if the old
/// ID appears at an unrecognized offset. With `all = false` only ProjectCfg is
/// changed, preserving the previous minimal behaviour.
pub fn set_project_id(
    source: &Path,
    id: u64,
    output: Option<&Path>,
    all: bool,
) -> Result<ProjectIdReport> {
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    let source_manifest = manifest(&source)?;
    let catalog_before = super::parse_project_directory(&source, None)?;
    let cfg = read_plain(&source.join("ProjectCfg.cfg"))?;
    ensure!(cfg.len() >= PROJECT_ID.end, "ProjectCfg.cfg is too short");
    let before = u64::from_le_bytes(cfg[PROJECT_ID].try_into().expect("ID range"));
    ensure!(
        before != id,
        "project already uses project ID 0x{before:016X}"
    );

    let mut edits: Vec<ProjectEdit> = Vec::new();
    let mut changes: Vec<ProjectIdChange> = Vec::new();
    let mut edited: HashSet<PathBuf> = HashSet::new();
    let mut known_offsets: HashSet<(PathBuf, usize)> = HashSet::new();
    let mut checksum_updates = 0usize;

    if all {
        for rel in source_manifest.keys() {
            let Some((_, offsets)) = recognized_fields(rel) else {
                continue;
            };
            let (original, mut plain, _is_encrypted) = read_scan_file(&source, rel)?;
            let mut changed = false;
            for offset in offsets {
                ensure!(
                    plain.len() >= offset + 8,
                    "{} is too short for ID at 0x{offset:X}",
                    rel.display()
                );
                known_offsets.insert((rel.clone(), offset));
                let current =
                    u64::from_le_bytes(plain[offset..offset + 8].try_into().expect("ID range"));
                if current == before {
                    plain[offset..offset + 8].copy_from_slice(&id.to_le_bytes());
                    changed = true;
                    changes.push(ProjectIdChange {
                        file: rel.to_string_lossy().into_owned(),
                        offset,
                        before: format!("0x{current:016X}"),
                        after: format!("0x{id:016X}"),
                    });
                } else {
                    ensure!(
                        current == id,
                        "{} @0x{offset:X} holds 0x{current:016X}, neither the old nor the new project ID",
                        rel.display()
                    );
                }
            }
            if changed {
                let updated = repack(&original, &plain)?;
                checksum_updates +=
                    add_checksum_edit(&source, rel, &original, &updated, &mut edits, &mut edited)?;
                edits.push((rel.clone(), original, updated));
                edited.insert(rel.clone());
            }
        }
        ensure!(
            edited.contains(Path::new("ProjectCfg.cfg")),
            "ProjectCfg.cfg was not rewritten"
        );

        // Refuse to export a copy that still hides the old ID somewhere. The
        // check is intentionally byte-exact and runs on decrypted content.
        for rel in source_manifest.keys() {
            if checksum_like(rel) {
                continue;
            }
            let (_, plain, _) = read_scan_file(&source, rel)?;
            for offset in find_occurrences(&plain, &before.to_le_bytes()) {
                ensure!(
                    known_offsets.contains(&(rel.clone(), offset)),
                    "project ID 0x{before:016X} also appears at {} @0x{offset:X}; refusing a partial rewrite",
                    rel.display()
                );
            }
        }
    } else {
        let rel = PathBuf::from("ProjectCfg.cfg");
        let original = fs::read(source.join(&rel))?;
        let mut plain = cfg;
        plain[PROJECT_ID].copy_from_slice(&id.to_le_bytes());
        let updated = repack(&original, &plain)?;
        changes.push(ProjectIdChange {
            file: rel.to_string_lossy().into_owned(),
            offset: PROJECT_ID.start,
            before: format!("0x{before:016X}"),
            after: format!("0x{id:016X}"),
        });
        edits.push((rel, original, updated));
    }

    let scope = if all {
        "all recognized ID copies"
    } else {
        "ProjectCfg only"
    };
    let mut report = ProjectIdReport {
        source: source.clone(),
        project_name: catalog_before.project_name.clone(),
        before: format!("0x{before:016X}"),
        after: format!("0x{id:016X}"),
        offset: PROJECT_ID.start,
        scope,
        changes,
        checksum_updates,
        output: None,
        written_files: edits
            .iter()
            .map(|edit| edit.0.to_string_lossy().into_owned())
            .collect(),
        validation: if all {
            "offline project-ID reissue; recognized copies and CRC32 companions updated; reopen and verify in UWin before download"
        } else {
            "offline ProjectCfg.cfg ID only; derived copies and CRC32 companions unchanged; reopen, save and compile in UWin before use"
        },
    };
    if let Some(output) = output {
        let written = publish_copy(&source, &source_manifest, &edits, output)?;
        let catalog_after = super::parse_project_directory(&written, None)?;
        ensure!(
            catalog_after.wire_project_id.as_deref() == Some(report.after.as_str()),
            "rewritten copy reports {} instead of {}",
            catalog_after.wire_project_id.as_deref().unwrap_or("no ID"),
            report.after
        );
        ensure!(
            catalog_after.points.len() == catalog_before.points.len(),
            "point count changed while rewriting the project ID"
        );
        if all {
            let scan = scan_project_id(&written)?;
            ensure!(
                scan.mismatches == 0,
                "rewritten copy still has {} mismatching ID copies",
                scan.mismatches
            );
        }
        report.output = Some(written);
    }
    Ok(report)
}

#[cfg(test)]
mod id_tests {
    use super::*;

    #[test]
    fn recognizes_known_id_fields() {
        assert_eq!(
            recognized_fields(Path::new("ProjectCfg.cfg")),
            Some(("project-cfg", vec![PROJECT_ID.start]))
        );
        assert_eq!(
            recognized_fields(Path::new("Data01/rdb/base.db")),
            Some(("rdb-base", vec![0x0C]))
        );
        assert_eq!(
            recognized_fields(Path::new("Data01/cfg/DesignIO.cfg")),
            Some(("design-io", vec![0x8C, 0xA0, 0x160]))
        );
        assert_eq!(
            recognized_fields(Path::new("Data63/web/WebSvrCfg.dat")),
            Some(("web-svr-cfg", vec![0x2C]))
        );
        assert_eq!(recognized_fields(Path::new("Data01/rdb/curinfo.db")), None);
    }

    #[test]
    fn derives_crc32_companions() {
        assert_eq!(
            checksum_companion(Path::new("Data01/rdb/base.db")),
            Some(PathBuf::from("Data01/rdb/base_c.db"))
        );
        assert_eq!(
            checksum_companion(Path::new("Data01/cfg/DesignIO.cfg")),
            Some(PathBuf::from("Data01/cfg/DesignIO.cfg.hash"))
        );
        assert_eq!(checksum_companion(Path::new("Data01/rdb/base_c.db")), None);
        assert_eq!(checksum_companion(Path::new("Data01/apu/x.prj.hash")), None);
    }

    #[test]
    fn finds_every_unaligned_occurrence() {
        let haystack = b"xxABCDEFGHyyABCDEFGHzz";
        assert_eq!(find_occurrences(haystack, b"ABCDEFGH"), vec![2, 12]);
        assert!(find_occurrences(b"short", b"too-long").is_empty());
    }
}
