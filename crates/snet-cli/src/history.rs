//! `snet history`: offline, read-only access to the operator-station history database.

use crate::args::{HistoryFill, HistoryMode, SnetHistoryArgs, SnetHistoryCommand};
use crate::command::export_serializable;
use crate::output::{print_json, print_text_details, print_text_table, OutputFormat};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
use serde::Serialize;
use serde_json::json;
use snet_protocol::history::{
    aggregate, query_grid, resample, HdbAggregate, HdbConfig, HdbFile, HdbSample, HdbSeries,
};
use snet_protocol::{decode_project_file, parse_project_directory};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub fn manage_history(args: SnetHistoryArgs, output: OutputFormat) -> Result<()> {
    use crate::command::diagnostics::analyze;
    match args.command {
        SnetHistoryCommand::Plot {
            window,
            points,
            out,
        } => crate::command::diagnostics::plot(window, points, out, output),
        SnetHistoryCommand::Analyze(a) => analyze("analyze", a, output),
        SnetHistoryCommand::Quality(a) => analyze("quality", a, output),
        SnetHistoryCommand::Compare(a) => analyze("compare", a, output),
        SnetHistoryCommand::Info { project, data } => info(&project, data.as_deref(), output),
        SnetHistoryCommand::ConfigEdit {
            project,
            data,
            spec,
            to,
        } => crate::lifecycle::history_config_edit(&project, &data, &spec, to.as_deref(), output),
        SnetHistoryCommand::Query {
            project,
            points,
            from,
            to,
            step,
            mode,
            fill,
            export,
            limit,
            data,
        } => {
            if step.is_none() && mode != HistoryMode::Data {
                bail!(
                    "--mode {} needs --step (the statistic is taken per --step interval)",
                    format!("{mode:?}").to_lowercase()
                );
            }
            if mode != HistoryMode::Data && fill == HistoryFill::Hold {
                bail!("--fill hold only applies to --mode data");
            }
            let range = TimeRange {
                from: from.as_deref().map(parse_time).transpose()?,
                to: to.as_deref().map(parse_time).transpose()?,
            };
            query(
                &project,
                data.as_deref(),
                &points,
                range,
                step.map(|step| Grid { step, mode, fill }),
                export.as_deref(),
                limit,
                output,
            )
        }
    }
}

/// `DataNN` folder with `hdata/`, its `.hdb` files in index order and `his/hdb.cfg`.
struct HistoryLocation {
    data_dir: PathBuf,
    files: Vec<PathBuf>,
    config: Option<PathBuf>,
}

fn locate(project: &Path, data: Option<&str>) -> Result<HistoryLocation> {
    let mut candidates = Vec::new();
    for entry in fs::read_dir(project).with_context(|| format!("reading {}", project.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir()
            && name.starts_with("Data")
            && entry.path().join("hdata").is_dir()
            && data.is_none_or(|wanted| wanted.eq_ignore_ascii_case(&name))
        {
            candidates.push(entry.path());
        }
    }
    let data_dir = match candidates.len() {
        1 => candidates.remove(0),
        0 => bail!(
            "no {}/hdata folder under {}",
            data.unwrap_or("DataNN"),
            project.display()
        ),
        _ => bail!(
            "several operator stations keep history ({}); pick one with --data",
            candidates
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    // hdata/<n / 450>/<n>.hdb (observed path pattern "%s\\%d\\%d%s").
    let mut files = Vec::new();
    for folder in fs::read_dir(data_dir.join("hdata"))? {
        let folder = folder?.path();
        if !folder.is_dir() {
            continue;
        }
        for file in fs::read_dir(&folder)? {
            let path = file?.path();
            let index = path
                .extension()
                .filter(|ext| ext.eq_ignore_ascii_case("hdb"))
                .and_then(|_| path.file_stem()?.to_str()?.parse::<u32>().ok());
            if let Some(index) = index {
                files.push((index, path));
            }
        }
    }
    files.sort();
    let config = Some(data_dir.join("his").join("hdb.cfg")).filter(|p| p.is_file());
    Ok(HistoryLocation {
        data_dir,
        files: files.into_iter().map(|(_, path)| path).collect(),
        config,
    })
}

fn read_config(path: &Path) -> Result<HdbConfig> {
    let bytes = fs::read(path)?;
    let plain = if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
        decode_project_file(&bytes)?
    } else {
        bytes
    };
    HdbConfig::parse(&plain).with_context(|| path.display().to_string())
}

/// Header times only, without reading the 30+ MB body.
fn read_header(path: &Path) -> Result<(i64, i64)> {
    let mut header = [0u8; 16];
    fs::File::open(path)?.read_exact(&mut header)?;
    let at = |o: usize| i64::from(u32::from_le_bytes(header[o..o + 4].try_into().unwrap()));
    Ok((at(8), at(12)))
}

#[derive(Clone)]
struct PointName {
    tag: String,
    comment: Option<String>,
}

/// Tags of the control-station points (`DataNN/rdb`), keyed by (station, packed_index).
fn point_names(project: &Path) -> HashMap<(u8, u16), PointName> {
    match parse_project_directory(project, None) {
        Ok(catalog) => catalog
            .points
            .into_iter()
            .map(|p| {
                (
                    (p.station, p.packed_index),
                    PointName {
                        tag: p.tag,
                        comment: p.comment,
                    },
                )
            })
            .collect(),
        Err(error) => {
            eprintln!("warning: point tags unavailable ({error}); showing station:index");
            HashMap::new()
        }
    }
}

fn label(names: &HashMap<(u8, u16), PointName>, key: (u8, u16)) -> String {
    names
        .get(&key)
        .map(|n| n.tag.clone())
        .unwrap_or_else(|| format!("{}:0x{:04X}", key.0, key.1))
}

pub(crate) fn local(time: i64) -> String {
    DateTime::from_timestamp(time, 0)
        .map(|t| {
            t.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| time.to_string())
}

pub(crate) fn parse_time(text: &str) -> Result<i64> {
    let text = text.trim();
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Ok(time.timestamp());
    }
    let naive = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
        .or_else(|| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
        })
        .with_context(|| format!("{text:?} is not a time (use 2026-11-11 08:00:00 or RFC 3339)"))?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|t| t.timestamp())
        .with_context(|| format!("{text:?} does not exist in the local time zone"))
}

#[derive(Serialize)]
struct FileSummary {
    path: PathBuf,
    first: String,
    last: String,
    first_unix: i64,
    last_unix: i64,
    points: usize,
    chunks: usize,
    samples: usize,
    truncated_points: usize,
    bytes: usize,
}

fn info(project: &Path, data: Option<&str>, output: OutputFormat) -> Result<()> {
    let location = locate(project, data)?;
    let config = location.config.as_deref().map(read_config).transpose()?;
    let names = point_names(project);
    let mut files = Vec::new();
    let mut recorded: BTreeMap<(u8, u16), &'static str> = BTreeMap::new();
    for path in &location.files {
        let bytes = fs::read(path)?;
        let size = bytes.len();
        let hdb = HdbFile::parse(bytes).with_context(|| path.display().to_string())?;
        let (mut chunks, mut samples, mut truncated) = (0, 0, 0);
        let keys = hdb.points();
        for &(station, index) in &keys {
            let series = hdb
                .series(station, index)
                .with_context(|| path.display().to_string())?
                .expect("listed point has a chain");
            chunks += series.chunks;
            samples += series.samples.len();
            truncated += usize::from(series.truncated);
            recorded.insert((station, index), encoding_name(&series));
        }
        files.push(FileSummary {
            path: path.clone(),
            first: local(hdb.first),
            last: local(hdb.last),
            first_unix: hdb.first,
            last_unix: hdb.last,
            points: keys.len(),
            chunks,
            samples,
            truncated_points: truncated,
            bytes: size,
        });
    }
    let group_of: HashMap<(u8, u16), u8> = config
        .iter()
        .flat_map(|c| {
            c.points
                .iter()
                .map(|p| ((p.station, p.packed_index), p.group))
        })
        .collect();
    let group_name = |index: u8| {
        config
            .as_ref()
            .and_then(|c| c.groups.iter().find(|g| g.index == index))
            .map(|g| g.name.clone())
            .unwrap_or_else(|| index.to_string())
    };
    match output {
        OutputFormat::Json => print_json(&json!({
            "data_directory": location.data_dir,
            "config": config,
            "files": files,
            "points": recorded.iter().map(|(&key, encoding)| json!({
                "station": key.0,
                "packed_index": key.1,
                "tag": names.get(&key).map(|n| n.tag.clone()),
                "comment": names.get(&key).and_then(|n| n.comment.clone()),
                "group": group_of.get(&key),
                "encoding": encoding,
            })).collect::<Vec<_>>(),
        }))?,
        OutputFormat::Text => {
            let mut details = vec![("data directory", location.data_dir.display().to_string())];
            if let Some(config) = &config {
                details.push(("configured points", config.points.len().to_string()));
                details.push((
                    "save path",
                    if config.save_path.is_empty() {
                        "(default hdata)".into()
                    } else {
                        config.save_path.clone()
                    },
                ));
                details.push((
                    "day files kept",
                    config
                        .file_keep
                        .map_or_else(|| "unlimited".into(), |n| n.to_string()),
                ));
                let qs_follow = config.points.iter().filter(|p| p.qs_follow()).count();
                details.push(("QS-follow points", qs_follow.to_string()));
                let deadband = config.points.iter().filter(|p| p.precision != 0.0).count();
                details.push((
                    "dead-band points",
                    format!(
                        "{deadband} (precision ≠ 0: analog points stored with linear thinning)"
                    ),
                ));
            } else {
                details.push(("hdb.cfg", "not found".into()));
            }
            details.push(("recorded points", recorded.len().to_string()));
            print_text_details(details);
            print_text_table(
                &["file", "from", "to", "points", "chunks", "samples", "MB"],
                files.iter().map(|f| {
                    vec![
                        f.path
                            .strip_prefix(&location.data_dir)
                            .unwrap_or(&f.path)
                            .display()
                            .to_string(),
                        f.first.clone(),
                        f.last.clone(),
                        f.points.to_string(),
                        f.chunks.to_string(),
                        if f.truncated_points > 0 {
                            format!("{} ({} cut off)", f.samples, f.truncated_points)
                        } else {
                            f.samples.to_string()
                        },
                        format!("{:.1}", f.bytes as f64 / 1_048_576.0),
                    ]
                }),
            );
            if let Some(config) = &config {
                let counts = config.group_counts();
                let period = |index: u8| {
                    config
                        .periods
                        .iter()
                        .find(|p| p.index == index)
                        .map(|p| format!("{} s", p.seconds))
                        .unwrap_or_else(|| format!("#{index}"))
                };
                print_text_table(
                    &["group", "name", "period", "points"],
                    config.groups.iter().map(|g| {
                        let counted = counts.get(&g.index).copied().unwrap_or(0);
                        vec![
                            g.index.to_string(),
                            g.name.clone(),
                            period(g.period),
                            if counted == g.points {
                                counted.to_string()
                            } else {
                                format!("{counted} (header says {})", g.points)
                            },
                        ]
                    }),
                );
            }
            print_text_table(
                &["tag", "comment", "station:index", "group", "value"],
                recorded.iter().map(|(&key, encoding)| {
                    vec![
                        label(&names, key),
                        names
                            .get(&key)
                            .and_then(|n| n.comment.clone())
                            .unwrap_or_default(),
                        format!("{}:0x{:04X}", key.0, key.1),
                        group_of
                            .get(&key)
                            .map(|g| group_name(*g))
                            .unwrap_or_default(),
                        encoding.to_string(),
                    ]
                }),
            );
        }
    }
    Ok(())
}

fn encoding_name(series: &HdbSeries) -> &'static str {
    use snet_protocol::history::HdbEncoding::*;
    match (series.encoding, series.interpolate) {
        (Float32, true) => "float32 (linear)",
        (Float32, false) => "float32",
        (Byte, _) => "byte",
        (UInt32, _) => "uint32",
    }
}

#[derive(Clone, Copy)]
struct TimeRange {
    from: Option<i64>,
    to: Option<i64>,
}

impl TimeRange {
    fn contains(&self, time: i64) -> bool {
        self.from.is_none_or(|from| time >= from) && self.to.is_none_or(|to| time <= to)
    }

    fn overlaps(&self, first: i64, last: i64) -> bool {
        self.from.is_none_or(|from| last >= from) && self.to.is_none_or(|to| first <= to)
    }
}

#[derive(Serialize)]
struct HistoryRow {
    time: String,
    unix: i64,
    tag: String,
    station: u8,
    packed_index: u16,
    value: f64,
    qs: Option<u16>,
}

/// `--step` settings of a query.
#[derive(Clone, Copy)]
struct Grid {
    step: u32,
    mode: HistoryMode,
    fill: HistoryFill,
}

/// Generous cap on rows per point; the vendor trend asks for at most 50 000.
const MAX_GRID_ROWS: usize = 10_000_000;

#[allow(clippy::too_many_arguments)]
fn query(
    project: &Path,
    data: Option<&str>,
    tags: &[String],
    range: TimeRange,
    grid: Option<Grid>,
    export: Option<&Path>,
    limit: usize,
    output: OutputFormat,
) -> Result<()> {
    if let (Some(from), Some(to)) = (range.from, range.to) {
        if from > to {
            bail!("--from is after --to");
        }
    }
    let location = locate(project, data)?;
    let names = point_names(project);
    let wanted: Option<Vec<(u8, u16)>> = if tags.is_empty() {
        None
    } else {
        let by_tag: HashMap<String, (u8, u16)> = names
            .iter()
            .map(|(key, name)| (name.tag.to_ascii_uppercase(), *key))
            .collect();
        Some(
            tags.iter()
                .map(|tag| {
                    by_tag
                        .get(&tag.trim().to_ascii_uppercase())
                        .copied()
                        .with_context(|| format!("no point {tag} in the project"))
                })
                .collect::<Result<_>>()?,
        )
    };
    // Each point's chunks across all overlapping day files, in file order (spans included,
    // the grid query needs them).
    let mut series: BTreeMap<(u8, u16), HdbSeries> = BTreeMap::new();
    let mut truncated = Vec::new();
    for path in &location.files {
        let (first, last) = read_header(path)?;
        if !range.overlaps(first, last) {
            continue;
        }
        let hdb = HdbFile::parse(fs::read(path)?).with_context(|| path.display().to_string())?;
        let keys = wanted.clone().unwrap_or_else(|| hdb.points());
        for key in keys {
            let Some(found) = hdb
                .series(key.0, key.1)
                .with_context(|| path.display().to_string())?
            else {
                continue;
            };
            if found.truncated {
                truncated.push(format!("{} in {}", label(&names, key), path.display()));
            }
            match series.entry(key) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(found);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    slot.get_mut().extend(found);
                }
            }
        }
    }
    if let Some(wanted) = &wanted {
        for key in wanted {
            if !series.contains_key(key) {
                eprintln!(
                    "warning: {} has no history in the selected range",
                    label(&names, *key)
                );
            }
        }
    }
    let mut rows = Vec::new();
    for (key, meta) in series {
        let samples = match grid {
            Some(grid) => grid_rows(&meta, range, grid)?,
            None => meta
                .samples
                .into_iter()
                .filter(|s| range.contains(s.time))
                .collect(),
        };
        let tag = label(&names, key);
        rows.extend(samples.into_iter().map(|s| HistoryRow {
            time: local(s.time),
            unix: s.time,
            tag: tag.clone(),
            station: key.0,
            packed_index: key.1,
            value: s.value,
            qs: s.qs,
        }));
    }
    for item in &truncated {
        eprintln!("warning: {item}: last chunk incomplete (file still being written)");
    }
    if let Some(path) = export {
        export_serializable(path, &rows)?;
        match output {
            OutputFormat::Json => print_json(&json!({"exported": rows.len(), "path": path}))?,
            OutputFormat::Text => println!("exported {} rows to {}", rows.len(), path.display()),
        }
        return Ok(());
    }
    match output {
        OutputFormat::Json => print_json(&rows)?,
        OutputFormat::Text => {
            let shown = rows.len().min(limit);
            print_text_table(
                &["time", "tag", "value", "qs"],
                rows.iter().take(shown).map(|r| {
                    vec![
                        r.time.clone(),
                        r.tag.clone(),
                        format!("{}", r.value),
                        r.qs.map(|q| format!("0x{q:04X}")).unwrap_or_default(),
                    ]
                }),
            );
            if shown < rows.len() {
                println!(
                    "showing {shown} of {} rows; raise --limit or use --export",
                    rows.len()
                );
            }
        }
    }
    Ok(())
}

/// Rows of one point on the `--step` grid, clamped to the stored samples.
fn grid_rows(series: &HdbSeries, range: TimeRange, grid: Grid) -> Result<Vec<HdbSample>> {
    let (Some(first), Some(last)) = (series.samples.first(), series.samples.last()) else {
        return Ok(Vec::new());
    };
    let from = range.from.unwrap_or(first.time).max(first.time);
    let to = range.to.unwrap_or(last.time).min(last.time);
    if from > to {
        return Ok(Vec::new());
    }
    let step = i64::from(grid.step);
    let kind = match grid.mode {
        HistoryMode::Data => {
            return match grid.fill {
                HistoryFill::Gap => query_grid(series, from, to, step, MAX_GRID_ROWS),
                HistoryFill::Hold => resample(series, from, to, step),
            };
        }
        HistoryMode::Avg => HdbAggregate::Average,
        HistoryMode::Max => HdbAggregate::Max,
        HistoryMode::Min => HdbAggregate::Min,
        HistoryMode::Prespan => HdbAggregate::PreSpan,
        HistoryMode::Nextspan => HdbAggregate::NextSpan,
    };
    aggregate(series, kind, from, to, step, MAX_GRID_ROWS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_local_and_rfc3339_times() {
        assert_eq!(parse_time("2026-11-11T12:06:43Z").unwrap(), 1_794_398_803);
        let local = parse_time("2026-11-11 14:06:43").unwrap();
        assert_eq!(parse_time("2026-11-11T14:06:43").unwrap(), local);
        assert_eq!(parse_time("2026-11-11 14:06").unwrap(), local - 43);
        assert!(parse_time("yesterday").is_err());
    }

    #[test]
    fn range_filters_inclusively() {
        let range = TimeRange {
            from: Some(10),
            to: Some(20),
        };
        assert!(range.contains(10) && range.contains(20) && !range.contains(21));
        assert!(range.overlaps(0, 10) && !range.overlaps(21, 30));
    }
}
