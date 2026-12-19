use serde::Deserialize;
use serde_json::{json, Value};
use snet_protocol::history::{load_hdb_series, locate_hdb, query_grid, read_hdb_times};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
type Key = (u8, u16);

fn simultaneous_changes(
    events: BTreeMap<i64, Vec<Key>>,
    channel: impl Fn(Key) -> Option<(u8, u8)>,
) -> (Vec<Value>, Vec<Value>) {
    let mut all = Vec::new();
    let mut by_module = Vec::new();
    for (time, mut keys) in events {
        keys.sort_unstable();
        keys.dedup();
        if keys.len() < 2 {
            continue;
        }
        if all.len() < 100 {
            let points: Vec<_> = keys.iter().take(100).map(|(station,packed_index)|
                json!({"station":station,"packed_index":packed_index})).collect();
            all.push(json!({"time":time,"point_count":keys.len(),"points":points}));
        }
        let mut groups = BTreeMap::<_, BTreeSet<u8>>::new();
        for key in keys {
            if let Some((module, ch)) = channel(key) {
                groups.entry((key.0, module)).or_default().insert(ch);
            }
        }
        for ((station, module), channels) in groups {
            if channels.len() > 1 && by_module.len() < 100 {
                by_module.push(
                    json!({"time":time,"station":station,"module":module,"channels":channels}),
                );
            }
        }
        if all.len() == 100 && by_module.len() == 100 {
            break;
        }
    }
    (all, by_module)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Options {
    pub mode: String,
    pub data: Option<String>,
    pub points: Vec<Point>,
    pub station: Option<u8>,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub days: Option<u32>,
    pub last: Option<String>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Point {
    pub station: u8,
    pub packed_index: u16,
}

pub fn run(project: &Path, options: &Options) -> Result<Value, String> {
    run_with_channels(project, options, |_| None)
}

pub(crate) fn run_with_channels(
    project: &Path,
    options: &Options,
    channel: impl Fn(Key) -> Option<(u8, u8)>,
) -> Result<Value, String> {
    let (location, from, to) = window(project, options)?;
    let mode = if options.mode.is_empty() {
        "analyze"
    } else {
        &options.mode
    };
    if !["analyze", "quality", "compare"].contains(&mode) {
        return Err("unknown analysis mode".into());
    }
    let wanted: Vec<_> = options
        .points
        .iter()
        .map(|p| (p.station, p.packed_index))
        .collect();
    let loaded = load_hdb_series(
        &location.files,
        if wanted.is_empty() {
            None
        } else {
            Some(&wanted)
        },
        Some(from),
        Some(to),
    );
    let mut rows = Vec::new();
    let mut simultaneous = BTreeMap::<i64, Vec<Key>>::new();
    let mut simultaneous_truncated = false;
    let mut points_omitted = 0usize;
    for ((station, packed_index), series) in &loaded.series {
        if options.station.is_some_and(|s| s != *station) {
            continue;
        }
        if rows.len() >= 1000 {
            points_omitted += 1;
            continue;
        }
        let samples: Vec<_> = series
            .samples
            .iter()
            .filter(|s| s.time >= from && s.time <= to)
            .collect();
        let step = ((to - from).saturating_add(9999) / 10000).max(1);
        let grid = query_grid(series, from, to, step, 10001).map_err(|e| e.to_string())?;
        let finite: Vec<_> = grid.iter().filter(|s| s.value.is_finite()).collect();
        // Keep short spikes even when the uniform mean grid is coarse.
        let values = finite
            .iter()
            .chain(samples.iter())
            .map(|s| s.value)
            .filter(|v| v.is_finite());
        let min = values.clone().reduce(f64::min);
        let max = values.reduce(f64::max);
        let mean = if finite.is_empty() {
            None
        } else {
            Some(finite.iter().map(|s| s.value).sum::<f64>() / finite.len() as f64)
        };
        let holes: Vec<_> = series
            .spans
            .windows(2)
            .filter(|w| w[1].start - w[0].end > w[0].dt.max(w[1].dt))
            .map(|w| (w[0].end, w[1].start))
            .collect();
        let has_gap = |a: i64, b: i64| {
            holes
                .get(holes.partition_point(|h| h.0 < a))
                .is_some_and(|h| h.1 <= b)
        };
        // Include the predecessor of the first in-window observation, but
        // never infer a transition across missing data.
        let mut changes = Vec::new();
        let mut change_count = 0;
        let mut last_change = None;
        if mode == "analyze" {
            for w in series.samples.windows(2) {
                let (a, b) = (&w[0], &w[1]);
                if !(from..=to).contains(&b.time)
                    || !a.value.is_finite()
                    || !b.value.is_finite()
                    || a.value == b.value
                    || has_gap(a.time, b.time)
                    || a.time >= b.time
                {
                    continue;
                }
                change_count += 1;
                last_change = Some(b.time);
                if changes.len() < 100 {
                    changes.push(json!({"time":b.time,"from":a.value,"to":b.value,
                        "rate_per_second":(b.value-a.value)/(b.time-a.time) as f64}));
                }
            }
        }
        let mut longest: Option<(i64, i64, f64)> = None;
        let mut current: Option<(i64, i64, f64)> = None;
        for span in &series.spans {
            let stored = &series.samples[span.first..span.first + span.len];
            for (i, sample) in stored.iter().enumerate() {
                let start = sample.time.max(from).max(span.start);
                let end = stored
                    .get(i + 1)
                    .map_or(sample.time, |next| next.time)
                    .min(to)
                    .min(span.end);
                if start > end {
                    continue;
                }
                let changing = !sample.value.is_finite()
                    || span.linear
                        && stored.get(i + 1).is_some_and(|next| {
                            next.value != sample.value && next.time - sample.time >= 2 * span.dt
                        });
                if let Some((a, b, v)) = current {
                    if !changing && v == sample.value && start >= b && !has_gap(b, start) {
                        current = Some((a, end, v));
                        continue;
                    }
                    if longest.is_none_or(|old| b - a > old.1 - old.0) {
                        longest = Some((a, b, v));
                    }
                }
                current = if changing {
                    None
                } else {
                    Some((start, end, sample.value))
                };
            }
        }
        if let Some(c) = current {
            if longest.is_none_or(|old| c.1 - c.0 > old.1 - old.0) {
                longest = Some(c);
            }
        }
        let gaps: Vec<_> = series
            .spans
            .windows(2)
            .filter_map(|w| {
                let start = w[0].end;
                let end = w[1].start;
                (end - start > w[1].dt.max(w[0].dt) && end >= from && start <= to)
                    .then(|| json!({"from":start,"to":end}))
            })
            .take(100)
            .collect();
        let mut quality = Vec::new();
        let mut quality_count = 0;
        for pair in series.quality.windows(2) {
            if pair[1].time < from
                || pair[1].time > to
                || pair[0].qs == pair[1].qs
                || has_gap(pair[0].time, pair[1].time)
            {
                continue;
            }
            quality_count += 1;
            if quality.len() < 100 {
                quality.push(json!({"time":pair[1].time,"from":pair[0].qs,"to":pair[1].qs}));
            }
            if simultaneous.len() < 10000 || simultaneous.contains_key(&pair[1].time) {
                simultaneous
                    .entry(pair[1].time)
                    .or_default()
                    .push((*station, *packed_index));
            } else {
                simultaneous_truncated = true;
            }
        }
        // Use adjacent 24-hour windows aligned to the requested start. A two-day
        // comparison ending at noon should not produce three partial calendar days.
        let mut daily = std::collections::BTreeMap::<i64, Vec<f64>>::new();
        for sample in &finite {
            daily
                .entry((sample.time.min(to.saturating_sub(1)).max(from) - from) / 86400)
                .or_default()
                .push(sample.value);
        }
        let daily: Vec<_> = daily.into_iter().map(|(day, values)| json!({"from":from+day*86400,"to":(from+(day+1)*86400).min(to),"sample_count":values.len(),"min":values.iter().copied().reduce(f64::min),"max":values.iter().copied().reduce(f64::max),"mean":values.iter().sum::<f64>() / values.len() as f64})).collect();
        let comparisons: Vec<_> = daily.windows(2).filter(|w| w[1]["from"].as_i64().unwrap()-w[0]["from"].as_i64().unwrap()==86400).map(|w| json!({"from_day":w[0]["from"],"to_day":w[1]["from"],"mean_difference":w[1]["mean"].as_f64().unwrap()-w[0]["mean"].as_f64().unwrap()})).collect();
        let mut row = json!({"station":station,"packed_index":packed_index,"grid_count":finite.len(),"grid_step_seconds":step,"mean_basis":"uniform time grid, excluding missing intervals","min":min,"max":max,"mean":mean,"gaps":gaps,"truncated":series.truncated});
        if mode == "analyze" {
            row["change_count"] = json!(change_count);
            row["last_change_time"] = json!(last_change);
            row["unchanged_at_end_seconds"] = json!(current
                .filter(|(_, end, _)| *end == to)
                .map(|(start, end, _)| end - start));
            row["changes"] = json!(changes);
            row["longest_unchanged"] =
                json!(longest.map(|(a, b, v)| json!({"from":a,"to":b,"seconds":b-a,"value":v})));
        }
        if mode == "quality" {
            row["quality_change_count"] = json!(quality_count);
            row["quality_changes"] = json!(quality);
            let mut runs: Vec<(i64, i64, u16)> = Vec::new();
            for (i, q) in series.quality.iter().enumerate() {
                let Some(span) = series
                    .spans
                    .get(series.spans.partition_point(|s| s.end < q.time))
                else {
                    continue;
                };
                let start = q.time.max(from);
                let end = series
                    .quality
                    .get(i + 1)
                    .map_or(to, |n| n.time)
                    .min(to)
                    .min(span.end.saturating_add(span.dt));
                if start > end || (start == end && start != to) {
                    continue;
                }
                if let Some(last) = runs.last_mut().filter(|r| r.1 == start && r.2 == q.qs) {
                    last.1 = end;
                } else {
                    runs.push((start, end, q.qs))
                }
            }
            row["quality_run_count"] = json!(runs.len());
            row["quality_runs"] = json!(runs
                .into_iter()
                .take(100)
                .map(
                    |(start, end, qs)| json!({"from":start,"until":end,"qs":qs,"seconds":end-start})
                )
                .collect::<Vec<_>>());
        }
        if mode == "compare" {
            row["daily"] = json!(daily);
            row["comparisons"] = json!(comparisons);
        }
        rows.push(row);
    }
    let (simultaneous, modules) = simultaneous_changes(simultaneous, channel);
    Ok(
        json!({"simultaneous_module_changes":modules,"simultaneous_scan_truncated":simultaneous_truncated,"mode":mode,"from":from,"to":to,"points":rows,"points_omitted":points_omitted,"simultaneous_quality_changes":simultaneous,"skipped":loaded.skipped.iter().map(|(p,e)| json!({"file":p.file_name(),"error":e.replace(&*project.to_string_lossy(),"<project>")})).collect::<Vec<_>>() }),
    )
}

pub(crate) fn validate_selection(options: &Options) -> Result<(), String> {
    if options.data.as_ref().is_some_and(|s| {
        s.len() != 6 || !s.starts_with("Data") || !s[4..].bytes().all(|b| b.is_ascii_digit())
    }) {
        return Err("data must be a DataNN folder name".into());
    }
    if options.days.is_some_and(|d| d == 0 || d > 366) || options.points.len() > 4096 {
        return Err("days must be 1..=366 and at most 4096 points may be selected".into());
    }
    Ok(())
}

pub(crate) fn latest(location: &snet_protocol::history::HdbLocation) -> Option<i64> {
    location
        .files
        .iter()
        .filter_map(|p| read_hdb_times(p).ok().map(|t| t.1))
        .max()
}

pub(crate) fn window(
    project: &Path,
    options: &Options,
) -> Result<(snet_protocol::history::HdbLocation, i64, i64), String> {
    validate_selection(options)?;
    let location = locate_hdb(project, options.data.as_deref()).map_err(|e| {
        e.to_string()
            .replace(&*project.to_string_lossy(), "<project>")
    })?;
    let to = options
        .to
        .or_else(|| latest(&location))
        .ok_or("no history times")?;
    let from = window_start(options, to)?;
    Ok((location, from, to))
}

pub(crate) fn window_start(options: &Options, to: i64) -> Result<i64, String> {
    if [
        options.from.is_some(),
        options.days.is_some(),
        options.last.is_some(),
    ]
    .into_iter()
    .filter(|v| *v)
    .count()
        > 1
    {
        return Err("choose from, days or last".into());
    }
    let window = if let Some(last) = &options.last {
        let (num, scale) = ["s", "m", "h", "d"]
            .into_iter()
            .zip([1, 60, 3600, 86400])
            .find_map(|(suffix, scale)| last.strip_suffix(suffix).map(|n| (n, scale)))
            .ok_or("last requires s, m, h or d")?;
        num.parse::<i64>()
            .ok()
            .and_then(|n| n.checked_mul(scale))
            .filter(|n| *n > 0)
            .ok_or("invalid duration")?
    } else {
        i64::from(
            options
                .days
                .unwrap_or(if options.mode == "compare" { 2 } else { 1 }),
        ) * 86400
    };
    let from = options.from.unwrap_or_else(|| to.saturating_sub(window));
    if chrono::DateTime::from_timestamp(from, 0).is_none()
        || chrono::DateTime::from_timestamp(to, 0).is_none()
    {
        return Err("invalid history timestamp".into());
    }
    if from > to {
        return Err("from is later than to".into());
    }
    if to.saturating_sub(from) > 366 * 86400 {
        return Err("window exceeds 366 days".into());
    }
    Ok(from)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn simultaneous_requires_distinct_channels_on_the_same_station_and_module() {
        let events = BTreeMap::from([(1, vec![(0, 1), (1, 2), (0, 3)]), (2, vec![(0, 1), (0, 2)])]);
        let (all, by_module) =
            simultaneous_changes(events, |(_, i)| Some((6, if i == 2 { 2 } else { 1 })));
        assert_eq!(all.len(), 2);
        assert_eq!(
            by_module,
            vec![json!({"time":2,"station":0,"module":6,"channels":[1,2]})]
        );
    }
    #[test]
    fn synthetic_constant_value_and_quality_change() {
        let root = std::env::temp_dir().join(format!(
            "snet-analysis-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = root.join("Data63/hdata/0");
        std::fs::create_dir_all(&folder).unwrap();
        let data_at = 0x1f80014usize;
        let mut bytes = vec![0xff; data_at];
        bytes[0..4].copy_from_slice(b"UW00");
        for (at, value) in [(4, 1000u32), (8, 1000), (12, 1010)] {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[0xfc0014..0xfc0018].copy_from_slice(&0u32.to_le_bytes());
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&0i32.to_le_bytes());
        chunk.extend_from_slice(&1i32.to_le_bytes());
        chunk.extend_from_slice(&[11, 2, 0x40, 2]);
        chunk.extend_from_slice(&3f32.to_le_bytes());
        chunk.extend_from_slice(&3f32.to_le_bytes());
        chunk.extend_from_slice(&[0, 10]);
        chunk.extend_from_slice(&4u16.to_le_bytes());
        chunk.extend_from_slice(&8u16.to_le_bytes());
        chunk.extend_from_slice(&[0, 5]);
        chunk.extend_from_slice(&(-1i32).to_le_bytes());
        bytes[0xfc0010..0xfc0014].copy_from_slice(&(chunk.len() as u32).to_le_bytes());
        bytes.extend(chunk);
        std::fs::write(folder.join("0.hdb"), &bytes).unwrap();
        let options = Options {
            mode: "quality".into(),
            from: Some(1002),
            to: Some(1008),
            points: vec![Point {
                station: 0,
                packed_index: 0,
            }],
            ..Options::default()
        };
        let quality = run(&root, &options).unwrap();
        assert_eq!(quality["points"][0]["quality_change_count"], 1);
        assert_eq!(quality["points"][0]["mean"], 3.0);
        assert_eq!(quality["points"][0]["quality_runs"][0]["qs"], 4);
        assert_eq!(quality["points"][0]["quality_runs"][1]["seconds"], 3);
        let recent = run(
            &root,
            &Options {
                mode: "compare".into(),
                from: None,
                last: Some("5s".into()),
                ..options.clone()
            },
        )
        .unwrap();
        assert_eq!(recent["from"], 1003);
        assert_eq!(recent["points"][0]["daily"][0]["mean"], 3.0);
        let analysis = run(
            &root,
            &Options {
                mode: "analyze".into(),
                ..options
            },
        )
        .unwrap();
        assert_eq!(analysis["points"][0]["longest_unchanged"]["seconds"], 6);
        assert_eq!(analysis["points"][0]["unchanged_at_end_seconds"], 6);
        assert!(analysis["points"][0]["last_change_time"].is_null());
        bytes[data_at + 16..data_at + 20].copy_from_slice(&4f32.to_le_bytes());
        std::fs::write(folder.join("0.hdb"), &bytes).unwrap();
        let report = run(
            &root,
            &Options {
                from: Some(1008),
                to: Some(1010),
                points: vec![Point {
                    station: 0,
                    packed_index: 0,
                }],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report["points"][0]["last_change_time"], 1010);
        assert_eq!(report["points"][0]["unchanged_at_end_seconds"], 0);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn rejects_unsafe_data_and_unbounded_request() {
        let path = Path::new(".");
        let mut o = Options {
            data: Some("../bad".into()),
            ..Options::default()
        };
        assert!(run(path, &o).unwrap_err().contains("DataNN"));
        o.data = None;
        o.days = Some(367);
        assert!(run(path, &o).unwrap_err().contains("366"));
    }
}
