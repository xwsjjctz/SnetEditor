//! Offline engineering-range edits for record points. Never overwrites the source project.
//!
//! The range lives in the device-link conversion block, not in `base.db`:
//!
//! | file | record | enable flag | high | low |
//! |---|---:|---|---|---|
//! | `dev_v1.db` (authoritative in 1.07a) | 68 B | u32 `+0x2C` | f32 `+0x34` | f32 `+0x38` |
//! | `dev.db` (legacy, may be stale) | 64 B | u32 `+0x2C` | f32 `+0x30` | f32 `+0x34` |
//!
//! Only points whose conversion is already enabled are edited: turning conversion on or
//! off changes how the controller scales the channel and stays a vendor-tool decision.
//! The other conversion words (`+0x3C`/`+0x40` in `dev_v1.db`) are left untouched.
use super::project_mapping::{
    check_records, encrypted, manifest, publish_copy, read_plain, ProjectEdit,
};
use super::{blackbox::reencode_project_file, crc32};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

const HEADER: usize = 72;
const FLAG: usize = 0x2C;

/// One requested range: `tag` gets `low..high` (engineering units).
#[derive(Clone, Debug, PartialEq)]
pub struct RangeEdit {
    pub tag: String,
    pub low: f32,
    pub high: f32,
}

impl std::str::FromStr for RangeEdit {
    type Err = String;

    /// `TAG:LOW:HIGH`, e.g. `TAG0201:0:15`.
    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        let mut parts = text.rsplitn(3, ':');
        let (high, low, tag) = (parts.next(), parts.next(), parts.next());
        let (Some(high), Some(low), Some(tag)) = (high, low, tag) else {
            return Err(format!("expected TAG:LOW:HIGH, got {text:?}"));
        };
        let number = |value: &str| {
            value
                .trim()
                .parse::<f32>()
                .map_err(|_| format!("{value:?} is not a number in {text:?}"))
        };
        Ok(Self {
            tag: tag.trim().to_owned(),
            low: number(low)?,
            high: number(high)?,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct RangeChange {
    pub tag: String,
    pub packed_index: u16,
    pub before_low: f32,
    pub before_high: f32,
    pub after_low: f32,
    pub after_high: f32,
    pub changed: bool,
    /// Legacy `dev.db` held a different range before the edit (it is often stale).
    pub legacy_differed: bool,
}

#[derive(Debug, Serialize)]
pub struct RangeReport {
    pub source: PathBuf,
    pub data_directory: String,
    pub output: Option<PathBuf>,
    pub changes: Vec<RangeChange>,
    pub changed_points: usize,
    pub written_files: Vec<String>,
    pub validation: &'static str,
}

struct Layout {
    name: &'static str,
    size: usize,
    high: usize,
    low: usize,
    version: u32,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        name: "dev_v1.db",
        size: 68,
        high: 0x34,
        low: 0x38,
        version: 2,
    },
    Layout {
        name: "dev.db",
        size: 64,
        high: 0x30,
        low: 0x34,
        version: 1,
    },
];

fn f32_at(record: &[u8], offset: usize) -> Result<f32> {
    Ok(f32::from_le_bytes(record[offset..offset + 4].try_into()?))
}

/// Validate every edit in memory and optionally publish a verified new copy.
pub fn set_point_ranges(
    source: &Path,
    data_directory: &str,
    edits: &[RangeEdit],
    output: Option<&Path>,
) -> Result<RangeReport> {
    ensure!(!edits.is_empty(), "no range edits requested");
    let digits = data_directory
        .strip_prefix("Data")
        .context("expected DataNN directory")?;
    ensure!(
        !digits.is_empty() && digits.bytes().all(|v| v.is_ascii_digit()),
        "expected DataNN directory"
    );
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    let source_manifest = manifest(&source)?;
    let rdb = source.join(data_directory).join("rdb");

    // Tag -> packed index from base.db.
    let base = read_plain(&rdb.join("base.db"))?;
    check_records(&base, 76, 52, 8)?;
    let mut tags = HashMap::new();
    for rec in base[76..].as_chunks::<52>().0 {
        let index = u16::from_le_bytes(rec[..2].try_into()?);
        let end = rec[8..40].iter().position(|&b| b == 0).unwrap_or(32);
        let (tag, _, errors) = encoding_rs::GBK.decode(&rec[8..8 + end]);
        ensure!(!errors && !tag.is_empty(), "invalid point tag");
        ensure!(
            tags.insert(tag.into_owned(), index).is_none(),
            "duplicate point tag"
        );
    }
    let mut seen = HashSet::new();
    let mut wanted = HashMap::new();
    for edit in edits {
        ensure!(
            !edit.tag.is_empty() && edit.tag == edit.tag.trim(),
            "blank/untrimmed tag"
        );
        ensure!(seen.insert(edit.tag.clone()), "duplicate tag {}", edit.tag);
        ensure!(
            edit.low.is_finite() && edit.high.is_finite() && edit.low < edit.high,
            "{}: range must be finite with LOW < HIGH",
            edit.tag
        );
        let index = *tags
            .get(&edit.tag)
            .with_context(|| format!("unknown tag {}", edit.tag))?;
        wanted.insert(index, edit);
    }

    // Load the device-link files that exist, authoritative one first.
    let mut files = Vec::new();
    for layout in &LAYOUTS {
        let path = rdb.join(layout.name);
        if !path.is_file() {
            continue;
        }
        let original = fs::read(&path)?;
        let plain = read_plain(&path)?;
        check_records(&plain, HEADER, layout.size, 4)?;
        let version = u32::from_le_bytes(plain[20..24].try_into()?);
        ensure!(
            version == layout.version,
            "unsupported {} schema version {version}",
            layout.name
        );
        files.push((layout, original, plain));
    }
    ensure!(!files.is_empty(), "no supported device-link database");

    let mut changes: HashMap<u16, RangeChange> = HashMap::new();
    let mut project_edits: Vec<ProjectEdit> = Vec::new();
    for (position, (layout, original, mut plain)) in files.into_iter().enumerate() {
        let authoritative = position == 0;
        let before = plain.clone();
        let mut found = HashSet::new();
        for rec in plain[HEADER..].chunks_exact_mut(layout.size) {
            let index = u16::from_le_bytes(rec[..2].try_into()?);
            let Some(edit) = wanted.get(&index) else {
                continue;
            };
            ensure!(
                found.insert(index),
                "duplicate {} record for {}",
                layout.name,
                edit.tag
            );
            let enabled = u32::from_le_bytes(rec[FLAG..FLAG + 4].try_into()?) != 0;
            let (old_low, old_high) = (f32_at(rec, layout.low)?, f32_at(rec, layout.high)?);
            if authoritative {
                ensure!(
                    enabled,
                    "{}: conversion is not enabled in {}; enable it in the UWin database tool first",
                    edit.tag,
                    layout.name
                );
                changes.insert(
                    index,
                    RangeChange {
                        tag: edit.tag.clone(),
                        packed_index: index,
                        before_low: old_low,
                        before_high: old_high,
                        after_low: edit.low,
                        after_high: edit.high,
                        changed: old_low != edit.low || old_high != edit.high,
                        legacy_differed: false,
                    },
                );
            } else {
                // Legacy file: keep it in step only where it already carries a conversion.
                if !enabled {
                    continue;
                }
                if let Some(change) = changes.get_mut(&index) {
                    change.legacy_differed =
                        old_low != change.before_low || old_high != change.before_high;
                }
            }
            rec[layout.high..layout.high + 4].copy_from_slice(&edit.high.to_le_bytes());
            rec[layout.low..layout.low + 4].copy_from_slice(&edit.low.to_le_bytes());
        }
        if authoritative {
            for (index, edit) in &wanted {
                ensure!(
                    found.contains(index),
                    "{}: no device-link record in {}",
                    edit.tag,
                    layout.name
                );
            }
        }
        if plain == before {
            continue;
        }
        let updated = if encrypted(&original) {
            reencode_project_file(&original, &plain)?
        } else {
            plain.clone()
        };
        let crc_name = layout.name.replace(".db", "_c.db");
        let crc_path = rdb.join(&crc_name);
        let old_crc = fs::read(&crc_path)
            .with_context(|| format!("missing checksum {}", crc_path.display()))?;
        ensure!(old_crc.len() == 4, "unexpected checksum format");
        let crc = u32::from_le_bytes(old_crc.as_slice().try_into()?);
        let next_crc = if crc == crc32::ieee(&before) {
            crc32::ieee(&plain)
        } else if crc == crc32::ieee(&original) {
            crc32::ieee(&updated)
        } else {
            bail!(
                "{}: existing checksum does not match; refusing to write",
                layout.name
            );
        };
        let rel = PathBuf::from(data_directory).join("rdb");
        project_edits.push((rel.join(layout.name), original, updated));
        project_edits.push((rel.join(crc_name), old_crc, next_crc.to_le_bytes().to_vec()));
    }

    let mut changes: Vec<RangeChange> = changes.into_values().collect();
    changes.sort_by(|a, b| a.tag.cmp(&b.tag));
    let mut report = RangeReport {
        source: source.clone(),
        data_directory: data_directory.into(),
        output: None,
        changed_points: changes.iter().filter(|c| c.changed).count(),
        changes,
        written_files: project_edits
            .iter()
            .map(|e| e.0.to_string_lossy().into_owned())
            .collect(),
        validation: "offline engineering range only (dev_v1.db/dev.db conversion high/low); reopen the copy in the UWin database tool, then compile and download before it takes effect",
    };
    if let Some(output) = output {
        report.output = Some(publish_copy(
            &source,
            &source_manifest,
            &project_edits,
            output,
        )?);
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------
// Conversion edits (enable / range / K1 / K2 / reverse action)
// ---------------------------------------------------------------------------------------

/// A request to change a float point's engineering conversion (the "转化" block of the point
/// dialog's link page, as observed in saved projects):
/// `value = K1 * x + K2` with the engineering range `low..high`.
///
/// * `enabled: false` switches the conversion off (the whole block is zeroed, as the tool does).
/// * `low` / `high` / `k1` / `k2` set the numbers; with the conversion off before, `low` and
///   `high` are required and K1 / K2 default to 1.0 / 0.0.
/// * `reverse: true` is the usual 反作用: K1 = -1, K2 = high + low; `reverse: false` restores
///   K1 = 1, K2 = 0. It cannot be combined with `k1` / `k2`.
///
/// The tool refuses `high <= low` and `K1 == 0`; so does this.
#[derive(Clone, Debug, Default, serde::Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConversionEdit {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub low: Option<f32>,
    #[serde(default)]
    pub high: Option<f32>,
    #[serde(default)]
    pub k1: Option<f32>,
    #[serde(default)]
    pub k2: Option<f32>,
    #[serde(default)]
    pub reverse: Option<bool>,
}

/// Apply `edit` to a conversion (`old` = what the point has now). `None` = the conversion is off.
pub fn apply_conversion_edit(
    old: Option<crate::rdb_files::Conversion>,
    edit: &ConversionEdit,
) -> Result<Option<crate::rdb_files::Conversion>> {
    use crate::rdb_files::Conversion;
    if edit.enabled == Some(false) {
        ensure!(
            edit.low.is_none()
                && edit.high.is_none()
                && edit.k1.is_none()
                && edit.k2.is_none()
                && edit.reverse.is_none(),
            "enabled: false switches the conversion off; do not combine it with other settings"
        );
        return Ok(None);
    }
    ensure!(
        edit.reverse.is_none() || (edit.k1.is_none() && edit.k2.is_none()),
        "reverse sets K1 and K2 itself; do not combine it with k1 / k2"
    );
    let base = match old {
        Some(old) => old,
        None => {
            ensure!(
                edit.low.is_some() && edit.high.is_some(),
                "switching the conversion on needs low and high"
            );
            Conversion::new(edit.low.unwrap(), edit.high.unwrap())
        }
    };
    let mut next = Conversion {
        low: edit.low.unwrap_or(base.low),
        high: edit.high.unwrap_or(base.high),
        ..base
    };
    match edit.reverse {
        Some(true) => {
            next = Conversion::reverse(next.low, next.high);
        }
        Some(false) => {
            next.k1 = 1.0;
            next.k2 = 0.0;
        }
        None => {
            next.k1 = edit.k1.unwrap_or(base.k1);
            next.k2 = edit.k2.unwrap_or(base.k2);
        }
    }
    ensure!(
        [next.low, next.high, next.k1, next.k2]
            .iter()
            .all(|v| v.is_finite()),
        "conversion numbers must be finite"
    );
    ensure!(next.low < next.high, "conversion needs low < high");
    ensure!(next.k1 != 0.0, "conversion K1 must not be 0");
    Ok(Some(next))
}

#[cfg(test)]
mod tests {
    use super::{apply_conversion_edit, ConversionEdit, RangeEdit};
    use crate::rdb_files::Conversion;

    #[test]
    fn conversion_edits_follow_the_dialog_rules() {
        let edit = |text: &str| serde_json::from_str::<ConversionEdit>(text).unwrap();
        // Switching on needs a range; K1/K2 default to 1.0/0.0.
        assert!(apply_conversion_edit(None, &edit(r#"{"low":0}"#)).is_err());
        assert_eq!(
            apply_conversion_edit(None, &edit(r#"{"low":0,"high":15}"#)).unwrap(),
            Some(Conversion::new(0.0, 15.0))
        );
        // Changing numbers keeps the rest.
        let old = Conversion::new(0.0, 100.0);
        let got = apply_conversion_edit(Some(old), &edit(r#"{"high":50,"k2":2}"#))
            .unwrap()
            .unwrap();
        assert_eq!((got.low, got.high, got.k1, got.k2), (0.0, 50.0, 1.0, 2.0));
        // Reverse action and back.
        let rev = apply_conversion_edit(Some(old), &edit(r#"{"reverse":true}"#))
            .unwrap()
            .unwrap();
        assert_eq!((rev.k1, rev.k2), (-1.0, 100.0));
        let fwd = apply_conversion_edit(Some(rev), &edit(r#"{"reverse":false}"#))
            .unwrap()
            .unwrap();
        assert_eq!((fwd.k1, fwd.k2), (1.0, 0.0));
        // Off.
        assert_eq!(
            apply_conversion_edit(Some(old), &edit(r#"{"enabled":false}"#)).unwrap(),
            None
        );
        // Refusals.
        for bad in [
            r#"{"enabled":false,"high":1}"#,
            r#"{"reverse":true,"k1":-1}"#,
            r#"{"high":0}"#,
            r#"{"k1":0}"#,
            r#"{"low":200}"#,
        ] {
            assert!(
                apply_conversion_edit(Some(old), &edit(bad)).is_err(),
                "{bad} should be refused"
            );
        }
    }

    #[test]
    fn parses_tag_low_high() {
        let edit: RangeEdit = "TAG0201:0:15".parse().unwrap();
        assert_eq!(
            edit,
            RangeEdit {
                tag: "TAG0201".into(),
                low: 0.0,
                high: 15.0
            }
        );
        let negative: RangeEdit = "AO0001:-100:100".parse().unwrap();
        assert_eq!((negative.low, negative.high), (-100.0, 100.0));
        assert!("TAG0201:15".parse::<RangeEdit>().is_err());
        assert!("TAG0201:a:15".parse::<RangeEdit>().is_err());
    }
}
