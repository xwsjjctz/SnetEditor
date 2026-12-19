//! `GET /history`: change points, grids and interval statistics of one or more points, from
//! the vendor `.hdb` files or from our own SQLite history.

use super::{
    params::{parse_time, rfc3339, Params},
    vendor::VendorState,
    HistoryService,
};
use crate::core::{ApiError, Capability, Principal, Tag, ValueKind};
use crate::HmiState;
use axum::{
    extract::{Query, State},
    Json,
};
use serde_json::{json, Value};
use snet_protocol::history::{grid_rows, load_hdb_series, HdbAggregate, HdbSample};
use std::sync::Arc;

/// Rows per point when the request gives no `limit` (the vendor trend asks for at most this).
pub const DEFAULT_ROW_LIMIT: usize = 50_000;
const MAX_ROW_LIMIT: usize = 1_000_000;
const MAX_TAGS: usize = 64;
/// Window when the request leaves `from` out: the last hour.
const DEFAULT_SPAN_SECONDS: i64 = 3600;
/// Most own-history rows read per point for a grid query.
const SNET_SOURCE_ROWS: u32 = 2_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Data,
    Avg,
    Max,
    Min,
    PreSpan,
    NextSpan,
}

impl Mode {
    fn parse(text: &str) -> Result<Self, ApiError> {
        Ok(match text.to_ascii_lowercase().as_str() {
            "data" => Self::Data,
            "avg" => Self::Avg,
            "max" => Self::Max,
            "min" => Self::Min,
            "prespan" => Self::PreSpan,
            "nextspan" => Self::NextSpan,
            other => {
                return Err(ApiError::bad_request(format!(
                    "mode {other:?}: expected data, avg, max, min, prespan or nextspan"
                )))
            }
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Avg => "avg",
            Self::Max => "max",
            Self::Min => "min",
            Self::PreSpan => "prespan",
            Self::NextSpan => "nextspan",
        }
    }

    fn aggregate(self) -> Option<HdbAggregate> {
        match self {
            Self::Data => None,
            Self::Avg => Some(HdbAggregate::Average),
            Self::Max => Some(HdbAggregate::Max),
            Self::Min => Some(HdbAggregate::Min),
            Self::PreSpan => Some(HdbAggregate::PreSpan),
            Self::NextSpan => Some(HdbAggregate::NextSpan),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Vendor,
    Snet,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Vendor => "vendor",
            Self::Snet => "snet",
        }
    }
}

/// A validated `/history` request.
struct Plan {
    tags: Vec<Tag>,
    from: i64,
    to: i64,
    step: Option<i64>,
    mode: Mode,
    hold: bool,
    limit: usize,
    source: Option<Source>,
    data: Option<String>,
}

impl Plan {
    fn parse(params: &Params, svc: &HistoryService, now: i64) -> Result<Self, ApiError> {
        let names = params.list("tags");
        if names.is_empty() {
            return Err(ApiError::bad_request("tags is required (comma-separated)"));
        }
        if names.len() > MAX_TAGS {
            return Err(ApiError::bad_request(format!(
                "at most {MAX_TAGS} tags per request"
            )));
        }
        let mut tags = Vec::new();
        let mut unknown = Vec::new();
        for name in &names {
            match svc.registry.by_name(name) {
                Some(tag) if tags.iter().any(|t: &Tag| t.id == tag.id) => {}
                Some(tag) => tags.push(tag.clone()),
                None => unknown.push(name.as_str()),
            }
        }
        if !unknown.is_empty() {
            return Err(ApiError::bad_request(format!(
                "unknown tag(s): {}",
                unknown.join(", ")
            )));
        }
        let from = params
            .get("from")
            .map(|v| parse_time("from", v))
            .transpose()?;
        let to = params.get("to").map(|v| parse_time("to", v)).transpose()?;
        let to = to.unwrap_or_else(|| from.map_or(now, |from| from.max(now)));
        let from = from.unwrap_or(to - DEFAULT_SPAN_SECONDS);
        if from > to {
            return Err(ApiError::bad_request("from is after to"));
        }
        let step = params
            .get("step")
            .map(|text| {
                text.parse::<i64>()
                    .ok()
                    .filter(|step| (1..=366 * 86_400).contains(step))
                    .ok_or_else(|| {
                        ApiError::bad_request("step must be a whole number of seconds (>= 1)")
                    })
            })
            .transpose()?;
        let mode = params
            .get("mode")
            .map(Mode::parse)
            .transpose()?
            .unwrap_or(Mode::Data);
        if step.is_none() && mode != Mode::Data {
            return Err(ApiError::bad_request(format!(
                "mode {} needs step (the statistic is taken per step interval)",
                mode.name()
            )));
        }
        let hold = match params.get("fill").map(str::to_ascii_lowercase).as_deref() {
            None | Some("gap") => false,
            Some("hold") => true,
            Some(other) => {
                return Err(ApiError::bad_request(format!(
                    "fill {other:?}: expected gap or hold"
                )))
            }
        };
        if hold && mode != Mode::Data && step.is_some() {
            return Err(ApiError::bad_request("fill=hold only applies to mode=data"));
        }
        let limit = match params.get("limit") {
            None => DEFAULT_ROW_LIMIT,
            Some(text) => text
                .parse::<usize>()
                .ok()
                .filter(|limit| *limit >= 1)
                .ok_or_else(|| ApiError::bad_request("limit must be a positive number"))?
                .min(MAX_ROW_LIMIT),
        };
        let source = match params.get("source").map(str::to_ascii_lowercase).as_deref() {
            None => None,
            Some("vendor") => Some(Source::Vendor),
            Some("snet") => Some(Source::Snet),
            Some(other) => {
                return Err(ApiError::bad_request(format!(
                    "source {other:?}: expected vendor or snet"
                )))
            }
        };
        Ok(Self {
            tags,
            from,
            to,
            step,
            mode,
            hold,
            limit,
            source,
            data: params.get("data").map(str::to_owned),
        })
    }
}

/// One point's rows.
struct SeriesOut {
    tag: Tag,
    points: Vec<HdbSample>,
    truncated: bool,
    /// Vendor: seconds per recorded slot of the point (from `hdb.cfg`).
    period_seconds: Option<u32>,
}

pub(super) async fn history(
    State(state): State<HmiState>,
    principal: Principal,
    Query(raw): Query<Vec<(String, String)>>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let svc = state.history().clone();
    let now = chrono::Utc::now().timestamp();
    let plan = Arc::new(Plan::parse(&Params(raw), &svc, now)?);
    let mut warnings = Vec::new();

    let vendor_state = {
        let svc = svc.clone();
        let data = plan.data.clone();
        blocking(move || svc.vendor.state(data.as_deref())).await?
    };
    let source = match (plan.source, &vendor_state) {
        (Some(source), _) => source,
        (None, VendorState::Ready(_)) => Source::Vendor,
        (None, VendorState::Ambiguous(message)) => {
            warnings.push(format!("{message}; using the snet source"));
            Source::Snet
        }
        (None, _) => Source::Snet,
    };

    let series = match source {
        Source::Vendor => {
            let location = match vendor_state {
                VendorState::Ready(location) => location,
                VendorState::Ambiguous(message) => {
                    return Err(ApiError::bad_request(format!(
                        "{message} (pass data=<DataNN>)"
                    )))
                }
                VendorState::NoProject => {
                    return Err(ApiError::not_found("no engineering project configured"))
                }
                VendorState::NoHistory => {
                    return Err(ApiError::not_found(
                        "the project has no vendor history (DataNN/hdata)",
                    ))
                }
            };
            let (svc, plan) = (svc.clone(), plan.clone());
            let (series, extra) = blocking(move || vendor_series(&svc, &location, &plan)).await?;
            warnings.extend(extra);
            series
        }
        Source::Snet => snet_series(&svc, &plan, &mut warnings).await?,
    };

    let truncated = series.iter().any(|s| s.truncated);
    let series: Vec<Value> = series
        .into_iter()
        .map(|s| {
            let mut out = json!({
                "tag": s.tag.name,
                "comment": s.tag.comment,
                "unit": s.tag.unit,
                "range": s.tag.range.map(|(low, high)| json!([low, high])),
                "count": s.points.len(),
                "truncated": s.truncated,
                "points": s.points.iter()
                    .map(|p| json!([p.time, clean(p.value), p.qs]))
                    .collect::<Vec<_>>(),
            });
            if let Some(period) = s.period_seconds {
                out["period_seconds"] = json!(period);
            }
            out
        })
        .collect();
    Ok(Json(json!({
        "source": source.name(),
        "step": plan.step,
        "mode": plan.mode.name(),
        "fill": if plan.hold { "hold" } else { "gap" },
        "from": plan.from,
        "to": plan.to,
        "from_time": rfc3339(plan.from),
        "to_time": rfc3339(plan.to),
        "limit": plan.limit,
        "truncated": truncated,
        "series": series,
        "warnings": warnings,
    })))
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ApiError::internal(format!("history worker failed: {error}")))
}

/// Stored values are `f32`; print them the way the vendor does (`0.1`, not `0.10000000149`).
fn clean(value: f64) -> f64 {
    let single = value as f32;
    if f64::from(single) == value {
        single.to_string().parse().unwrap_or(value)
    } else {
        value
    }
}

/// Keep at most `limit` rows; one extra row means the request was capped.
fn cap(mut rows: Vec<HdbSample>, limit: usize) -> (Vec<HdbSample>, bool) {
    let truncated = rows.len() > limit;
    rows.truncate(limit);
    (rows, truncated)
}

// ---------------------------------------------------------------------------------------
// Vendor `.hdb`
// ---------------------------------------------------------------------------------------

fn vendor_series(
    svc: &HistoryService,
    location: &snet_protocol::history::HdbLocation,
    plan: &Plan,
) -> (Vec<SeriesOut>, Vec<String>) {
    let mut warnings = Vec::new();
    let keys: Vec<(u8, u16)> = plan
        .tags
        .iter()
        .map(|tag| (tag.id.station, tag.id.index))
        .collect();
    let config = svc.vendor.config(location);
    let mut load = load_hdb_series(&location.files, Some(&keys), Some(plan.from), Some(plan.to));
    for (path, reason) in &load.skipped {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        warnings.push(format!("history file {name} skipped: {reason}"));
    }
    for (key, _) in &load.truncated {
        if let Some(tag) = plan
            .tags
            .iter()
            .find(|t| (t.id.station, t.id.index) == *key)
        {
            warnings.push(format!(
                "{}: the last chunk of a day file is incomplete (still being written)",
                tag.name
            ));
        }
    }
    let mut out = Vec::new();
    for tag in &plan.tags {
        let key = (tag.id.station, tag.id.index);
        let point = config.as_ref().and_then(|c| {
            c.points
                .iter()
                .find(|p| (p.station, p.packed_index) == key)
                .map(|p| c.slot_seconds(p))
        });
        let Some(series) = load.series.remove(&key) else {
            warnings.push(if config.is_some() && point.is_none() {
                format!("{}: not recorded in the vendor history (hdb.cfg)", tag.name)
            } else {
                format!("{}: no vendor history in the selected range", tag.name)
            });
            out.push(SeriesOut {
                tag: tag.clone(),
                points: Vec::new(),
                truncated: false,
                period_seconds: point,
            });
            continue;
        };
        let want = plan.limit + 1;
        let rows = match plan.step {
            None => series
                .samples
                .iter()
                .filter(|s| s.time >= plan.from && s.time <= plan.to)
                .take(want)
                .copied()
                .collect(),
            Some(step) => {
                // `resample` has no row cap of its own; keep the grid inside `want` rows.
                let first = series.samples.first().map_or(plan.from, |s| s.time);
                let start = plan.from.max(first);
                let to = plan
                    .to
                    .min(start.saturating_add(step.saturating_mul(want as i64)));
                match grid_rows(
                    &series,
                    Some(plan.from),
                    Some(to),
                    step,
                    plan.mode.aggregate(),
                    plan.hold,
                    want,
                ) {
                    Ok(rows) => rows,
                    Err(error) => {
                        warnings.push(format!("{}: {error:#}", tag.name));
                        Vec::new()
                    }
                }
            }
        };
        let (points, truncated) = cap(rows, plan.limit);
        if points.is_empty() {
            warnings.push(format!(
                "{}: no vendor history in the selected range",
                tag.name
            ));
        }
        out.push(SeriesOut {
            tag: tag.clone(),
            points,
            truncated,
            period_seconds: point,
        });
    }
    (out, warnings)
}

// ---------------------------------------------------------------------------------------
// Own SQLite history
// ---------------------------------------------------------------------------------------

async fn snet_series(
    svc: &HistoryService,
    plan: &Plan,
    warnings: &mut Vec<String>,
) -> Result<Vec<SeriesOut>, ApiError> {
    let mut out = Vec::new();
    let want = plan.limit + 1;
    for tag in &plan.tags {
        let fetch = match plan.step {
            None => u32::try_from(want).unwrap_or(SNET_SOURCE_ROWS),
            Some(_) => SNET_SOURCE_ROWS,
        };
        let rows = snet_store::list_snet_point_history(
            &svc.pool,
            &snet_store::SnetPointHistoryQuery {
                station: tag.id.station,
                packed_index: tag.id.index,
                from_epoch: Some(plan.from),
                to_epoch: Some(plan.to),
                limit: fetch,
            },
        )
        .await;
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) if format!("{error:#}").contains("no such table") => {
                warnings.push("the snet history tables do not exist in this database".into());
                Vec::new()
            }
            Err(error) => return Err(ApiError::internal(format!("{error:#}"))),
        };
        if plan.step.is_some() && rows.len() as u32 >= SNET_SOURCE_ROWS {
            warnings.push(format!(
                "{}: more than {SNET_SOURCE_ROWS} stored rows in the range; the statistic only covers the first part",
                tag.name
            ));
        }
        let samples: Vec<HdbSample> = rows
            .iter()
            .map(|row| HdbSample {
                time: row.observed_epoch,
                value: match tag.kind {
                    ValueKind::Float => f64::from(f32::from_bits(row.raw_value)),
                    _ => f64::from(row.raw_value as i32),
                },
                qs: row.quality_raw,
            })
            .collect();
        let rows = match plan.step {
            None => samples,
            Some(step) => snet_grid(
                &samples, plan.from, plan.to, step, plan.mode, plan.hold, want,
            ),
        };
        if rows.is_empty() {
            warnings.push(format!(
                "{}: no snet history in the selected range",
                tag.name
            ));
        }
        let (points, truncated) = cap(rows, plan.limit);
        out.push(SeriesOut {
            tag: tag.clone(),
            points,
            truncated,
            period_seconds: None,
        });
    }
    Ok(out)
}

/// The vendor grid semantics over our sampled rows (sorted by time): the plain grid holds the
/// last sample but leaves a hole where it is older than both `step` and twice the sampling
/// period; `hold` fills everything after the first sample; the statistics cover the
/// intervals `[t, t + step)` and skip empty ones. The grid starts at `from` (or the first
/// sample) and ends at `to` (or the last sample).
fn snet_grid(
    samples: &[HdbSample],
    from: i64,
    to: i64,
    step: i64,
    mode: Mode,
    hold: bool,
    max_rows: usize,
) -> Vec<HdbSample> {
    let (Some(first), Some(last)) = (samples.first(), samples.last()) else {
        return Vec::new();
    };
    let start = from.max(first.time);
    let end = to.min(last.time);
    // Smallest spacing between neighbours = the sampling period.
    let period = samples
        .windows(2)
        .map(|pair| pair[1].time - pair[0].time)
        .filter(|gap| *gap > 0)
        .min()
        .unwrap_or(0);
    let gap_limit = step.max(period.saturating_mul(2));
    let mut out = Vec::new();
    let mut t = start;
    while t <= end && out.len() < max_rows {
        // Samples at or before t / before t + step.
        let upto = samples.partition_point(|s| s.time <= t);
        match mode {
            Mode::Data => {
                if let Some(held) = upto.checked_sub(1).map(|i| samples[i]) {
                    if hold || t - held.time <= gap_limit {
                        out.push(HdbSample { time: t, ..held });
                    }
                }
            }
            _ => {
                let begin = samples.partition_point(|s| s.time < t);
                let stop = samples.partition_point(|s| s.time < t.saturating_add(step));
                let window = &samples[begin..stop];
                if let (Some(head), Some(tail)) = (window.first(), window.last()) {
                    let pick = |better: fn(f64, f64) -> bool| {
                        window.iter().skip(1).fold(*head, |best, s| {
                            if better(s.value, best.value) {
                                *s
                            } else {
                                best
                            }
                        })
                    };
                    out.push(match mode {
                        Mode::Avg => HdbSample {
                            time: t,
                            value: window.iter().map(|s| s.value).sum::<f64>()
                                / window.len() as f64,
                            qs: tail.qs,
                        },
                        Mode::Max => pick(|a, b| a > b),
                        Mode::Min => pick(|a, b| a < b),
                        Mode::PreSpan => HdbSample {
                            time: t,
                            value: head.value - tail.value,
                            qs: tail.qs,
                        },
                        _ => HdbSample {
                            time: t,
                            value: tail.value - head.value,
                            qs: tail.qs,
                        },
                    });
                }
            }
        }
        t = match t.checked_add(step) {
            Some(next) => next,
            None => break,
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(time: i64, value: f64) -> HdbSample {
        HdbSample {
            time,
            value,
            qs: None,
        }
    }

    fn rows(rows: &[HdbSample]) -> Vec<(i64, f64)> {
        rows.iter().map(|r| (r.time, r.value)).collect()
    }

    #[test]
    fn snet_grid_holds_and_leaves_holes() {
        // 10 s sampling with a 60 s outage after t=30.
        let data = [s(0, 1.0), s(10, 2.0), s(20, 3.0), s(30, 4.0), s(90, 5.0)];
        let gap = snet_grid(&data, 0, 90, 10, Mode::Data, false, 100);
        assert_eq!(
            rows(&gap),
            vec![
                (0, 1.0),
                (10, 2.0),
                (20, 3.0),
                (30, 4.0),
                (40, 4.0),
                (50, 4.0),
                (90, 5.0)
            ]
        );
        let held = snet_grid(&data, 0, 90, 30, Mode::Data, true, 100);
        assert_eq!(rows(&held), vec![(0, 1.0), (30, 4.0), (60, 4.0), (90, 5.0)]);
        // A request starting before the first sample starts at the first sample.
        let early = snet_grid(&data, -100, 20, 10, Mode::Data, false, 100);
        assert_eq!(early.first().map(|r| r.time), Some(0));
        // Row cap.
        assert_eq!(snet_grid(&data, 0, 90, 10, Mode::Data, true, 3).len(), 3);
    }

    #[test]
    fn snet_grid_statistics() {
        let data = [s(0, 1.0), s(10, 5.0), s(20, 3.0), s(40, 7.0)];
        let step = |mode| snet_grid(&data, 0, 40, 20, mode, false, 100);
        assert_eq!(rows(&step(Mode::Avg)), vec![(0, 3.0), (20, 3.0), (40, 7.0)]);
        // Max / min report the time of the sample.
        assert_eq!(
            rows(&step(Mode::Max)),
            vec![(10, 5.0), (20, 3.0), (40, 7.0)]
        );
        assert_eq!(rows(&step(Mode::Min)), vec![(0, 1.0), (20, 3.0), (40, 7.0)]);
        assert_eq!(
            rows(&step(Mode::NextSpan)),
            vec![(0, 4.0), (20, 0.0), (40, 0.0)]
        );
        assert_eq!(
            rows(&step(Mode::PreSpan)),
            vec![(0, -4.0), (20, 0.0), (40, 0.0)]
        );
        // Empty intervals give no rows.
        let sparse = [s(0, 1.0), s(100, 2.0)];
        assert_eq!(
            rows(&snet_grid(&sparse, 0, 100, 10, Mode::Avg, false, 100)),
            vec![(0, 1.0), (100, 2.0)]
        );
    }

    #[test]
    fn values_print_like_the_stored_f32() {
        assert_eq!(clean(f64::from(0.1_f32)), 0.1);
        assert_eq!(clean(2.5), 2.5);
        // Not an f32: left alone.
        assert_eq!(clean(0.1), 0.1);
        assert!(clean(f64::NAN).is_nan());
    }

    #[test]
    fn mode_names_round_trip() {
        for name in ["data", "avg", "max", "min", "prespan", "nextspan"] {
            assert_eq!(Mode::parse(name).unwrap().name(), name);
        }
        assert!(Mode::parse("median").is_err());
    }
}
