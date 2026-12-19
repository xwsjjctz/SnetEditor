//! Offline register-1/AV remapping. Never overwrites the source engineering project.
use super::{blackbox::reencode_project_file, crc32, decode_project_file};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

const HEADER: usize = 72;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IoMapping {
    pub tag: String,
    /// Numeric hardware address, not the CS name suffix (CS2 can be station 01).
    pub station: u8,
    pub module: u8,
    pub channel: u8,
    /// Optional module capacity verified against the wiring/hardware table.
    /// Needed when disabled links no longer describe all available channels.
    #[serde(default)]
    pub module_channels: Option<u8>,
    /// Optional compare-and-set precondition, e.g. S01M00T05.AV.
    #[serde(default)]
    pub expected_register: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct IoMappingChange {
    pub tag: String,
    pub before: Option<String>,
    pub after: String,
    pub changed: bool,
}

#[derive(Debug, Serialize)]
pub struct IoMappingReport {
    pub source: PathBuf,
    pub data_directory: String,
    pub output: Option<PathBuf>,
    pub changes: Vec<IoMappingChange>,
    pub changed_points: usize,
    pub written_files: Vec<String>,
    pub validation: &'static str,
}

pub fn read_mapping_file(path: &Path) -> Result<Vec<IoMapping>> {
    let bytes = fs::read(path)?;
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let rows = match path.extension().and_then(|v| v.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("json") => serde_json::from_slice(bytes)?,
        Some(ext) if ext.eq_ignore_ascii_case("csv") => csv::ReaderBuilder::new()
            .trim(csv::Trim::All)
            .from_reader(bytes)
            .deserialize()
            .collect::<std::result::Result<Vec<IoMapping>, _>>()?,
        _ => bail!("mapping input must be UTF-8 .csv or .json"),
    };
    ensure!(!rows.is_empty(), "mapping table is empty");
    Ok(rows)
}

pub(super) fn read_plain(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    if encrypted(&bytes) {
        Ok(decode_project_file(&bytes)?)
    } else {
        Ok(bytes)
    }
}

pub(super) fn encrypted(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x43, 2]) || bytes.starts_with(b"CRPTUWN1")
}

pub(super) fn check_records(
    bytes: &[u8],
    header: usize,
    size: usize,
    count_offset: usize,
) -> Result<usize> {
    ensure!(bytes.len() >= header, "truncated record header");
    ensure!(
        (bytes.len() - header).is_multiple_of(size),
        "invalid record size {size}"
    );
    let count = u32::from_le_bytes(bytes[count_offset..count_offset + 4].try_into()?) as usize;
    ensure!(
        count == (bytes.len() - header) / size,
        "record count mismatch"
    );
    Ok(count)
}

fn register(station: u8, module: u8, channel: u8) -> String {
    format!("S{station:02}M{module:02}T{channel:02}.AV")
}

fn current_register(record: &[u8], v1: bool, own_station: u8) -> Result<Option<String>> {
    if u16::from_le_bytes(record[2..4].try_into()?) == 0 {
        return Ok(None);
    }
    if v1 {
        ensure!(
            record[15] == 0xc0,
            "only hardware register-1 AV links are supported"
        );
        ensure!(record[14] < 64, "unsupported register station encoding");
        let station = record[14] + 1;
        Ok(Some(register(station, record[13], record[12])))
    } else {
        Ok(Some(register(own_station, record[15], record[14])))
    }
}

/// Prepare all edits in memory, validate them, and optionally publish a new copy.
/// `data_directory` is explicit to prevent guessing by station name or file size.
pub fn remap_project(
    source: &Path,
    data_directory: &str,
    mappings: &[IoMapping],
    output: Option<&Path>,
) -> Result<IoMappingReport> {
    ensure!(!mappings.is_empty(), "mapping table is empty");
    let digits = data_directory
        .strip_prefix("Data")
        .context("expected DataNN directory")?;
    ensure!(
        !digits.is_empty() && digits.bytes().all(|v| v.is_ascii_digit()),
        "expected DataNN directory"
    );
    let station: u8 = digits.parse()?;
    ensure!(
        station > 0 && station < 64,
        "invalid hardware station number"
    );
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    // Reject links anywhere in the source before touching a destination.
    let source_manifest = manifest(&source)?;
    let rdb = source.join(data_directory).join("rdb");
    let base = read_plain(&rdb.join("base.db"))?;
    check_records(&base, 76, 52, 8)?;
    let mut tags = HashMap::new();
    let mut indices = HashSet::new();
    for rec in base[76..].as_chunks::<52>().0 {
        let index = u16::from_le_bytes(rec[..2].try_into()?);
        let end = rec[8..40].iter().position(|&b| b == 0).unwrap_or(32);
        let (tag, _, errors) = encoding_rs::GBK.decode(&rec[8..8 + end]);
        ensure!(!errors && !tag.is_empty(), "invalid point tag");
        ensure!(
            tags.insert(tag.into_owned(), index).is_none() && indices.insert(index),
            "duplicate point tag/index"
        );
    }
    let mut edits = Vec::<ProjectEdit>::new();
    let mut formats = Vec::new();
    for (name, size, v1) in [("dev_v1.db", 68, true), ("dev.db", 64, false)] {
        let path = rdb.join(name);
        if path.is_file() {
            let original = fs::read(&path)?;
            let plain = read_plain(&path)?;
            check_records(&plain, HEADER, size, 4)?;
            // Require known version of the schema before changing offsets.
            let version = u32::from_le_bytes(plain[20..24].try_into()?);
            ensure!(
                version == if v1 { 2 } else { 1 },
                "unsupported {name} schema version {version}"
            );
            formats.push((name, size, v1, original, plain));
        }
    }
    ensure!(!formats.is_empty(), "no supported device-link database");
    let active = &formats[0];
    let mut by_index = HashMap::new();
    for (i, rec) in active.4[HEADER..].chunks_exact(active.1).enumerate() {
        ensure!(
            by_index
                .insert(u16::from_le_bytes(rec[..2].try_into()?), i)
                .is_none(),
            "duplicate device record"
        );
    }
    // Existing layout supplies known module/channel bounds. Do not invent modules.
    // Legacy rows retain physical channel topology even when v1 links are disabled.
    let topology = formats.iter().find(|f| !f.2).unwrap_or(active);
    let mut bounds = HashMap::<u8, u8>::new();
    for rec in topology.4[HEADER..].chunks_exact(topology.1) {
        let (module, channel) = if topology.2 {
            (rec[13], rec[12])
        } else {
            (rec[15], rec[14])
        };
        if module < 64 && channel < 32 {
            bounds
                .entry(module)
                .and_modify(|m| *m = (*m).max(channel))
                .or_insert(channel);
        }
    }
    let mut requested = HashSet::new();
    let mut declared_capacities = HashMap::new();
    for row in mappings {
        if let Some(capacity) = row.module_channels {
            ensure!(
                (1..=32).contains(&capacity),
                "invalid declared module capacity"
            );
            if let Some(old) = declared_capacities.insert(row.module, capacity) {
                ensure!(old == capacity, "conflicting module capacities");
            }
        }
    }
    let mut targets = HashSet::new();
    let mut changes = Vec::new();
    let mut wanted = HashMap::new();
    for row in mappings {
        ensure!(
            row.tag == row.tag.trim() && !row.tag.is_empty(),
            "blank/untrimmed tag"
        );
        ensure!(
            row.station == station,
            "{}: station must be {station}, not the CS name suffix",
            row.tag
        );
        ensure!(
            requested.insert(row.tag.clone()),
            "duplicate mapping tag {}",
            row.tag
        );
        ensure!(
            targets.insert((row.module, row.channel)),
            "duplicate target channel for {}",
            row.tag
        );
        ensure!(bounds.get(&row.module).is_some_and(|&max| row.channel < declared_capacities.get(&row.module).copied().unwrap_or(max+1)), "{}: unknown module or out-of-range channel (supply module_channels from the hardware table for disabled channels)", row.tag);
        let index = *tags
            .get(&row.tag)
            .with_context(|| format!("unknown tag {}", row.tag))?;
        let ordinal = *by_index
            .get(&index)
            .with_context(|| format!("{} has no device-link record", row.tag))?;
        let rec = &active.4[HEADER + ordinal * active.1..HEADER + (ordinal + 1) * active.1];
        ensure!(
            rec[4..12].iter().all(|&b| b == 0),
            "{}: expression links require manual review",
            row.tag
        );
        let before = current_register(rec, active.2, station)?;
        if let Some(expected) = &row.expected_register {
            ensure!(
                before.as_deref().unwrap_or("") == expected,
                "{}: current register differs from expected_register",
                row.tag
            );
        }
        let after = register(station, row.module, row.channel);
        changes.push(IoMappingChange {
            tag: row.tag.clone(),
            changed: before.as_deref() != Some(&after),
            before,
            after,
        });
        wanted.insert(index, row);
    }
    // Reject newly colliding register-1 links, including occupants outside the batch.
    for rec in active.4[HEADER..].chunks_exact(active.1) {
        let index = u16::from_le_bytes(rec[..2].try_into()?);
        if wanted.contains_key(&index) || u16::from_le_bytes(rec[2..4].try_into()?) == 0 {
            continue;
        }
        if let Ok(Some(address)) = current_register(rec, active.2, station) {
            ensure!(
                !changes.iter().any(|c| c.after == address),
                "target {address} is occupied by unchanged point index {index}"
            );
        }
    }
    for (name, size, v1, original, mut plain) in formats {
        let before = plain.clone();
        let mut found = HashSet::new();
        for rec in plain[HEADER..].chunks_exact_mut(size) {
            let index = u16::from_le_bytes(rec[..2].try_into()?);
            if let Some(row) = wanted.get(&index) {
                ensure!(found.insert(index), "duplicate {name} point record");
                rec[2..4].copy_from_slice(&1u16.to_le_bytes());
                if v1 {
                    // The vendor formats the stored station index plus one.
                    // S01M00T01.AV is 0xC0000001, not 0xC0010001 (S02).
                    rec[12..16].copy_from_slice(&[row.channel, row.module, station - 1, 0xc0]);
                } else {
                    rec[14] = row.channel;
                    rec[15] = row.module;
                }
            }
        }
        ensure!(
            found.len() == wanted.len(),
            "{name} is missing requested records"
        );
        if plain == before {
            continue;
        }
        let updated = if encrypted(&original) {
            reencode_project_file(&original, &plain)?
        } else {
            plain.clone()
        };
        let crc_path = rdb.join(name.replace(".db", "_c.db"));
        let old_crc = fs::read(&crc_path)
            .with_context(|| format!("missing checksum {}", crc_path.display()))?;
        ensure!(old_crc.len() == 4, "unexpected checksum format");
        let crc = u32::from_le_bytes(old_crc.as_slice().try_into()?);
        let next_crc = if crc == crc32::ieee(&before) {
            crc32::ieee(&plain)
        } else if crc == crc32::ieee(&original) {
            crc32::ieee(&updated)
        } else {
            bail!("{name}: existing checksum does not match; refusing to write");
        };
        edits.push((
            PathBuf::from(data_directory).join("rdb").join(name),
            original,
            updated,
        ));
        edits.push((
            PathBuf::from(data_directory)
                .join("rdb")
                .join(name.replace(".db", "_c.db")),
            old_crc,
            next_crc.to_le_bytes().to_vec(),
        ));
    }
    let mut report = IoMappingReport {
        source:source.clone(),data_directory:data_directory.into(),output:None,
        changed_points:changes.iter().filter(|r|r.changed).count(),changes,
        written_files:edits.iter().map(|e|e.0.to_string_lossy().into_owned()).collect(),
        validation:"offline register-1 AV only; channel bounds inferred from existing records; verify signal type and reopen/save/compile in UWin before use",
    };
    if let Some(output) = output {
        report.output = Some(publish_copy(&source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

/// A validated same-file edit: project-relative path, original and new bytes.
///
/// Public so the offline editors in `snet-apu` publish through the same staged copy.
pub type ProjectEdit = (PathBuf, Vec<u8>, Vec<u8>);

/// Copy `source` to the new directory `output`, apply only `edits`, verify
/// every file, and publish by rename. Never touches the source or an
/// existing directory; a failed attempt leaves nothing behind.
pub fn publish_copy(
    source: &Path,
    source_manifest: &BTreeMap<PathBuf, Vec<u8>>,
    edits: &[ProjectEdit],
    output: &Path,
) -> Result<PathBuf> {
    ensure!(
        !output.exists(),
        "output already exists; source and existing directories are never overwritten"
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize()?;
    ensure!(
        !parent.starts_with(source),
        "output must be outside the source project"
    );
    let output = parent.join(
        output
            .file_name()
            .context("output must have a directory name")?,
    );
    let staging = parent.join(format!(".snet-remap-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&staging)?;
    let result = (|| -> Result<()> {
        copy_tree(source, &staging)?;
        ensure!(
            manifest(source)? == *source_manifest && manifest(&staging)? == *source_manifest,
            "source changed during copy; stop UWin editing and retry"
        );
        for (rel, original, updated) in edits {
            ensure!(
                fs::read(staging.join(rel))? == *original,
                "copied file differs from validated source"
            );
            fs::write(staging.join(rel), updated)?;
        }
        // Compare every file, permitting only the exact validated edits.
        let mut expected = source_manifest.clone();
        for (rel, _, updated) in edits {
            expected.insert(rel.clone(), sha256(updated));
        }
        ensure!(manifest(&staging)? == expected, "copy verification failed");
        ensure!(
            manifest(source)? == *source_manifest,
            "source changed during the edit"
        );
        ensure!(!output.exists(), "output appeared during the edit");
        fs::rename(&staging, &output)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result?;
    Ok(output)
}

fn sha256(bytes: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .to_vec()
}

fn file_digest(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok(ctx.finish().as_ref().to_vec());
        }
        ctx.update(&buffer[..n]);
    }
}

/// SHA-256 of every regular file under `root`, keyed by project-relative path.
/// Symlinks are refused. [`publish_copy`] compares these before and after a copy.
pub fn manifest(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, result: &mut BTreeMap<PathBuf, Vec<u8>>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            ensure!(
                !meta.file_type().is_symlink(),
                "project contains a symbolic link"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "project contains a reparse point"
                );
            }
            if meta.is_dir() {
                walk(root, &entry.path(), result)?;
            } else {
                ensure!(meta.is_file(), "unsupported project entry");
                result.insert(
                    entry.path().strip_prefix(root)?.to_owned(),
                    file_digest(&entry.path())?,
                );
            }
        }
        Ok(())
    }
    ensure!(
        !fs::symlink_metadata(root)?.file_type().is_symlink(),
        "project root is a symbolic link"
    );
    let mut result = BTreeMap::new();
    walk(root, root, &mut result)?;
    Ok(result)
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let dest = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir(&dest)?;
            copy_tree(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}
