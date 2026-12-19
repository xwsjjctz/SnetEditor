//! The rules of the trend page: time windows and zoom, the statistics step,
//! where a line must break (gaps), the value under the cursor, the Y range of a pen, time ticks,
//! and the CSV text. The chart only draws what [`build_plot`] returns.
//!
//! Gaps: `/history` returns no rows across a hole in the record. A line is therefore broken
//! wherever two neighbouring samples are further apart than the pen's gap threshold:
//! * statistics (`avg`/`max`/`min` with a step): one step, plus half a step of slack;
//! * raw vendor data: the `.hdb` chunks hold at most 200 slots, so a longer silence than
//!   200 recording periods is a hole, while a shorter one is a held value (change points);
//! * raw own-history data (no recording period known): ten times the median spacing.
//!
//! A `NaN` sample (the server's `null`, or a value we could not read) always breaks the line.

use crate::model::TrendPen;
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};

/// Pens on one chart.
pub const MAX_PENS: usize = 8;
/// Pen colours (`0xRRGGBB`), chosen to read on both the dark and the light background.
pub const PALETTE: [u32; MAX_PENS] = [
    0x1E88E5, 0xE53935, 0x43A047, 0xFB8C00, 0x8E24AA, 0x00ACC1, 0xD81B60, 0x7CB342,
];
/// Rows requested per point for a raw query (the server default, written out).
pub const RAW_LIMIT: usize = 50_000;
/// Narrowest window the zoom allows.
pub const MIN_SPAN: f64 = 10.0;
/// Widest window the zoom allows (one year).
pub const MAX_SPAN: f64 = 366.0 * 86_400.0;
/// Buckets a statistics query should return across the window.
const STAT_BUCKETS: f64 = 1000.0;
/// Columns a drawn run is reduced to before painting (min and max kept per column).
const DRAW_COLUMNS: usize = 1200;
/// Seconds per recorded slot of a vendor point is at most this many slots per chunk.
const CHUNK_SLOTS: f64 = 200.0;

const NICE_STEPS: [i64; 20] = [
    1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10_800, 21_600, 43_200, 86_400,
    172_800, 604_800,
];

/// The time-range presets of the toolbar. Each one ends at "now".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    H1,
    H8,
    H24,
    D7,
}

impl Preset {
    pub const ALL: [Preset; 4] = [Preset::H1, Preset::H8, Preset::H24, Preset::D7];

    pub fn seconds(self) -> f64 {
        match self {
            Self::H1 => 3600.0,
            Self::H8 => 8.0 * 3600.0,
            Self::H24 => 24.0 * 3600.0,
            Self::D7 => 7.0 * 86_400.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::H1 => "1 小时",
            Self::H8 => "8 小时",
            Self::H24 => "24 小时",
            Self::D7 => "7 天",
        }
    }

    /// The preset whose span is `seconds`, if any (used to label a group's saved span).
    pub fn matching(seconds: f64) -> Option<Preset> {
        Self::ALL
            .into_iter()
            .find(|preset| (preset.seconds() - seconds).abs() < 1.0)
    }
}

/// How the points are returned: the raw record, or an interval statistic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlotMode {
    Raw,
    Avg,
    Max,
    Min,
}

impl PlotMode {
    pub const ALL: [PlotMode; 4] = [PlotMode::Raw, PlotMode::Avg, PlotMode::Max, PlotMode::Min];

    pub fn label(self) -> &'static str {
        match self {
            Self::Raw => "原始",
            Self::Avg => "平均",
            Self::Max => "最大",
            Self::Min => "最小",
        }
    }

    /// The `mode` query value; `None` for the raw record (the server default).
    pub fn query_mode(self) -> Option<&'static str> {
        match self {
            Self::Raw => None,
            Self::Avg => Some("avg"),
            Self::Max => Some("max"),
            Self::Min => Some("min"),
        }
    }

    pub fn is_statistic(self) -> bool {
        self != Self::Raw
    }
}

/// A time window in Unix seconds (fractional, so zooming is smooth).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub from: f64,
    pub to: f64,
}

impl Window {
    /// The window of `span` seconds that ends at `now`.
    pub fn ending_at(now: f64, span: f64) -> Self {
        Self {
            from: now - span,
            to: now,
        }
    }

    pub fn span(&self) -> f64 {
        self.to - self.from
    }

    /// Zoom by `factor` (below 1 zooms in) keeping the time under `anchor` (0..1 across the
    /// plot) where it is. The span stays within [`MIN_SPAN`], [`MAX_SPAN`].
    pub fn zoom(self, anchor: f64, factor: f64) -> Self {
        let anchor = anchor.clamp(0.0, 1.0);
        let span = (self.span() * factor).clamp(MIN_SPAN, MAX_SPAN);
        let centre = self.from + anchor * self.span();
        Self {
            from: centre - anchor * span,
            to: centre - anchor * span + span,
        }
    }

    /// Move the window by `seconds` (positive = later).
    pub fn shift(self, seconds: f64) -> Self {
        Self {
            from: self.from + seconds,
            to: self.to + seconds,
        }
    }

    /// Where `t` lies across the window: 0 at `from`, 1 at `to`.
    pub fn frac(&self, t: f64) -> f64 {
        (t - self.from) / self.span()
    }

    /// The time at fraction `frac` across the window.
    pub fn at(&self, frac: f64) -> f64 {
        self.from + frac * self.span()
    }
}

/// One stored value. `t` is Unix seconds; a `NaN` value marks a break in the line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub t: f64,
    pub v: f64,
}

impl Sample {
    pub fn is_break(&self) -> bool {
        self.v.is_nan() || self.t.is_nan()
    }
}

/// The smallest of the usual steps that is at least `seconds`.
pub fn nice_step(seconds: f64) -> i64 {
    NICE_STEPS
        .iter()
        .copied()
        .find(|step| *step as f64 >= seconds)
        .unwrap_or(*NICE_STEPS.last().expect("steps are not empty"))
}

/// The statistics step for a window: about `STAT_BUCKETS` buckets across it.
pub fn stat_step(span: f64) -> i64 {
    nice_step(span / STAT_BUCKETS)
}

/// Median spacing of the non-break samples, in seconds (`None` with fewer than two).
pub fn median_spacing(samples: &[Sample]) -> Option<f64> {
    let mut gaps: Vec<f64> = samples
        .windows(2)
        .filter(|pair| !pair[0].is_break() && !pair[1].is_break())
        .map(|pair| pair[1].t - pair[0].t)
        .filter(|gap| *gap > 0.0)
        .collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_by(|a, b| a.total_cmp(b));
    Some(gaps[gaps.len() / 2])
}

/// Silence (seconds) after which two neighbouring samples are a hole, not a held value.
pub fn gap_threshold(
    mode: PlotMode,
    step: Option<i64>,
    period_seconds: Option<u32>,
    samples: &[Sample],
) -> f64 {
    match (mode, step) {
        (PlotMode::Raw, _) => match period_seconds {
            Some(period) if period > 0 => CHUNK_SLOTS * f64::from(period),
            _ => median_spacing(samples)
                .map(|spacing| (10.0 * spacing).max(1.0))
                .unwrap_or(f64::INFINITY),
        },
        (_, Some(step)) => 1.5 * step as f64,
        (_, None) => f64::INFINITY,
    }
}

/// Index range of the samples that can touch `window`: the samples inside it plus one on each
/// side, so a line entering or leaving the window is drawn to the edge.
pub fn visible(samples: &[Sample], window: Window) -> std::ops::Range<usize> {
    let first = samples.partition_point(|s| s.t < window.from);
    let end = samples.partition_point(|s| s.t <= window.to);
    first.saturating_sub(1)..(end + 1).min(samples.len())
}

/// Split `samples[range]` into runs that can be drawn as one line: a break value, or two
/// neighbours further apart than `threshold`, starts a new run. Break values are not kept.
pub fn runs(samples: &[Sample], range: std::ops::Range<usize>, threshold: f64) -> Vec<Vec<Sample>> {
    let mut out: Vec<Vec<Sample>> = Vec::new();
    let mut current: Vec<Sample> = Vec::new();
    let mut previous: Option<Sample> = None;
    for sample in &samples[range] {
        if sample.is_break() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            previous = None;
            continue;
        }
        if let Some(prev) = previous {
            if sample.t - prev.t > threshold && !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        }
        current.push(*sample);
        previous = Some(*sample);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Reduce a run to at most `2 * columns` points: per time column, the lowest and the highest
/// sample are kept (in time order), so peaks survive the reduction.
pub fn decimate(run: &[Sample], window: Window, columns: usize) -> Vec<Sample> {
    if run.len() <= 2 * columns || window.span() <= 0.0 {
        return run.to_vec();
    }
    let mut extremes: Vec<Option<(usize, usize)>> = vec![None; columns];
    for (index, sample) in run.iter().enumerate() {
        let column = (window.frac(sample.t) * columns as f64)
            .floor()
            .clamp(0.0, (columns - 1) as f64) as usize;
        let slot = &mut extremes[column];
        match slot {
            None => *slot = Some((index, index)),
            Some((low, high)) => {
                if sample.v < run[*low].v {
                    *low = index;
                }
                if sample.v > run[*high].v {
                    *high = index;
                }
            }
        }
    }
    let mut out = Vec::with_capacity(2 * columns);
    for (low, high) in extremes.into_iter().flatten() {
        let (first, second) = if low <= high {
            (low, high)
        } else {
            (high, low)
        };
        out.push(run[first]);
        if second != first {
            out.push(run[second]);
        }
    }
    out
}

/// The value a cursor at `t` reads: the last sample at or before `t`, if it is no more than
/// `threshold` seconds old and is not a break. `None` shows as a dash.
pub fn value_at(samples: &[Sample], t: f64, threshold: f64) -> Option<f64> {
    let index = samples.partition_point(|s| s.t <= t);
    let sample = samples.get(index.checked_sub(1)?)?;
    if sample.is_break() || t - sample.t > threshold {
        return None;
    }
    Some(sample.v)
}

/// Lowest and highest finite value of `samples[range]`.
pub fn value_bounds(samples: &[Sample], range: std::ops::Range<usize>) -> Option<(f64, f64)> {
    samples[range]
        .iter()
        .filter(|s| !s.is_break())
        .fold(None, |acc, s| match acc {
            None => Some((s.v, s.v)),
            Some((lo, hi)) => Some((lo.min(s.v), hi.max(s.v))),
        })
}

/// The Y range a pen is drawn with: its own limits where set, otherwise the data with 5 %
/// padding. Never empty: a flat or missing range is widened to one unit.
pub fn resolve_range(
    pen_min: Option<f64>,
    pen_max: Option<f64>,
    data: Option<(f64, f64)>,
) -> (f64, f64) {
    let (mut lo, mut hi) = match data {
        Some((low, high)) => {
            let pad = ((high - low) * 0.05).max(f64::EPSILON);
            (low - pad, high + pad)
        }
        None => (0.0, 1.0),
    };
    if let Some(min) = pen_min {
        lo = min;
    }
    if let Some(max) = pen_max {
        hi = max;
    }
    if hi <= lo {
        if let Some(min) = pen_min {
            hi = min + 1.0;
            lo = min;
        } else {
            hi = lo + 1.0;
        }
    }
    (lo, hi)
}

/// The tick positions (Unix seconds) across `window`, about `count` of them, on round steps.
pub fn time_ticks(window: Window, count: usize) -> Vec<f64> {
    if count == 0 || window.span() <= 0.0 {
        return Vec::new();
    }
    let wanted = window.span() / count as f64;
    let step = nice_step(wanted) as f64;
    let mut t = (window.from / step).ceil() * step;
    let mut out = Vec::new();
    while t <= window.to && out.len() < 200 {
        out.push(t);
        t += step;
    }
    out
}

/// Local wall-clock text of a time. Shows the date when the window spans more than a day.
pub fn format_time(t: f64, span: f64) -> String {
    let Some(local) = local_time(t) else {
        return "——".to_owned();
    };
    if span > 2.0 * 86_400.0 {
        local.format("%m-%d %H:%M").to_string()
    } else if span > 3600.0 {
        local.format("%H:%M").to_string()
    } else {
        local.format("%H:%M:%S").to_string()
    }
}

/// Local time with seconds, for the CSV and the cursor readout.
pub fn format_full(t: f64) -> String {
    local_time(t)
        .map(|local| local.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "——".to_owned())
}

fn local_time(t: f64) -> Option<DateTime<Local>> {
    if !t.is_finite() {
        return None;
    }
    DateTime::<Utc>::from_timestamp(t.floor() as i64, 0).map(|utc| utc.with_timezone(&Local))
}

/// Text for the value readout: fewer decimals the larger the value.
pub fn format_value(v: f64) -> String {
    if !v.is_finite() {
        return "——".to_owned();
    }
    let magnitude = v.abs();
    if magnitude >= 1000.0 {
        format!("{v:.0}")
    } else if magnitude >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// Parse a local time typed by the operator: `2026-01-15 08:00` or with seconds.
pub fn parse_local(text: &str) -> Result<f64, String> {
    let text = text.trim();
    for format in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|local| local.timestamp() as f64)
                .ok_or_else(|| format!("{text} does not exist in local time"));
        }
    }
    Err("时间格式应为 2026-01-15 08:00（可加 :ss）".to_owned())
}

/// `#RRGGBB` for a pen colour.
pub fn hex_color(color: u32) -> String {
    format!("#{color:06X}")
}

/// Colour of a stored pen: `#RRGGBB` or `#RGB`; anything else takes the palette slot.
pub fn pen_color(text: Option<&str>, slot: usize) -> u32 {
    text.and_then(parse_hex).unwrap_or(PALETTE[slot % MAX_PENS])
}

fn parse_hex(text: &str) -> Option<u32> {
    let digits = text.trim().strip_prefix('#')?;
    match digits.len() {
        6 => u32::from_str_radix(digits, 16).ok(),
        3 => {
            let expanded: String = digits.chars().flat_map(|c| [c, c]).collect();
            u32::from_str_radix(&expanded, 16).ok()
        }
        _ => None,
    }
}

/// A pen as the page holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Pen {
    pub tag: String,
    pub color: u32,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl Pen {
    pub fn new(tag: impl Into<String>, slot: usize) -> Self {
        Self {
            tag: tag.into(),
            color: PALETTE[slot % MAX_PENS],
            min: None,
            max: None,
        }
    }

    pub fn from_group(pen: &TrendPen, slot: usize) -> Self {
        Self {
            tag: pen.tag.clone(),
            color: pen_color(pen.color.as_deref(), slot),
            min: pen.min,
            max: pen.max,
        }
    }

    pub fn to_group(&self) -> TrendPen {
        TrendPen {
            tag: self.tag.clone(),
            color: Some(hex_color(self.color)),
            min: self.min,
            max: self.max,
        }
    }
}

/// What the chart needs for one pen: its samples and the gap rule that applies to them.
pub struct PenInput<'a> {
    pub pen: &'a Pen,
    pub unit: Option<&'a str>,
    pub samples: &'a [Sample],
    pub threshold: f64,
}

/// One pen after the window was applied, ready to paint.
#[derive(Debug, Clone, PartialEq)]
pub struct PlotPen {
    pub tag: String,
    pub color: u32,
    pub unit: Option<String>,
    pub lo: f64,
    pub hi: f64,
    /// Runs of points to draw as one line each. A one-point run is drawn as a dot.
    pub runs: Vec<Vec<Sample>>,
    /// The latest value inside the window, for the legend.
    pub latest: Option<Sample>,
}

impl PlotPen {
    /// Y fraction of `v` across this pen's range (0 at the bottom).
    pub fn frac(&self, v: f64) -> f64 {
        (v - self.lo) / (self.hi - self.lo)
    }
}

/// The chart's data: the window, the pens, and whether lines are steps (raw) or straight
/// segments (statistics).
#[derive(Debug, Clone, PartialEq)]
pub struct Plot {
    pub window: Window,
    pub step: bool,
    pub pens: Vec<PlotPen>,
}

/// Apply the window to every pen. `follow_now` (live mode) holds the newest raw value up to
/// now, so the trace reaches the right edge; statistics never hold.
pub fn build_plot(
    inputs: &[PenInput<'_>],
    window: Window,
    mode: PlotMode,
    follow_now: Option<f64>,
) -> Plot {
    let pens = inputs
        .iter()
        .map(|input| {
            let range = visible(input.samples, window);
            let data = value_bounds(input.samples, range.clone());
            let (lo, hi) = resolve_range(input.pen.min, input.pen.max, data);
            let mut runs = runs(input.samples, range, input.threshold);
            for run in &mut runs {
                *run = decimate(run, window, DRAW_COLUMNS);
            }
            if mode == PlotMode::Raw {
                if let (Some(now), Some(last)) = (follow_now, runs.last_mut()) {
                    if let Some(end) = last.last().copied() {
                        if now > end.t {
                            last.push(Sample { t: now, v: end.v });
                        }
                    }
                }
            }
            let latest = input
                .samples
                .iter()
                .rev()
                .find(|s| !s.is_break() && s.t <= window.to && s.t >= window.from)
                .copied();
            PlotPen {
                tag: input.pen.tag.clone(),
                color: input.pen.color,
                unit: input.unit.map(str::to_owned),
                lo,
                hi,
                runs,
                latest,
            }
        })
        .collect();
    Plot {
        window,
        step: mode == PlotMode::Raw,
        pens,
    }
}

/// One row of the CSV export: one sample of one pen.
pub struct CsvRow<'a> {
    pub t: f64,
    pub tag: &'a str,
    pub unit: &'a str,
    pub value: f64,
}

/// CSV text (UTF-8 with a byte-order mark, so Excel reads the Chinese header). Missing values
/// are empty cells, never zero.
pub fn to_csv(rows: &[CsvRow<'_>]) -> String {
    let mut out = String::from("\u{feff}时间,Unix秒,位号,数值,单位\r\n");
    for row in rows {
        let value = if row.value.is_finite() {
            format!("{}", row.value)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "{},{},{},{},{}\r\n",
            csv_field(&format_full(row.t)),
            row.t.floor() as i64,
            csv_field(row.tag),
            value,
            csv_field(row.unit),
        ));
    }
    out
}

/// Quote a CSV field when it holds a separator, a quote or a line break.
pub fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: f64, v: f64) -> Sample {
        Sample { t, v }
    }

    #[test]
    fn steps_are_round_and_cover_the_window() {
        assert_eq!(nice_step(0.4), 1);
        assert_eq!(nice_step(3.0), 5);
        assert_eq!(nice_step(1e9), 604_800);
        // One hour is about 3.6 s per bucket: the next round step is 5 s.
        assert_eq!(stat_step(3600.0), 5);
        assert_eq!(stat_step(7.0 * 86_400.0), 900);
    }

    #[test]
    fn zoom_keeps_the_anchor_time_in_place() {
        let window = Window {
            from: 1000.0,
            to: 2000.0,
        };
        let anchor = 0.25;
        let before = window.at(anchor);
        let zoomed = window.zoom(anchor, 0.5);
        assert!((zoomed.span() - 500.0).abs() < 1e-9);
        assert!((zoomed.at(anchor) - before).abs() < 1e-9);
        // Zoom out is clamped to the widest span, zoom in to the narrowest.
        assert!((window.zoom(0.5, 1e9).span() - MAX_SPAN).abs() < 1e-3);
        assert!((window.zoom(0.5, 1e-9).span() - MIN_SPAN).abs() < 1e-9);
    }

    #[test]
    fn a_hole_in_raw_history_breaks_the_line() {
        // Samples every 10 s, then nothing for an hour, then more samples.
        let mut samples: Vec<Sample> = (0..10).map(|i| s(i as f64 * 10.0, 1.0)).collect();
        samples.extend((0..10).map(|i| s(3700.0 + i as f64 * 10.0, 2.0)));
        // Own history: no period known, threshold is 10 x median spacing (10 s) = 100 s.
        let threshold = gap_threshold(PlotMode::Raw, None, None, &samples);
        let range = 0..samples.len();
        let drawn = runs(&samples, range, threshold);
        assert_eq!(drawn.len(), 2, "one line per side of the hole");
        assert_eq!(drawn[0].len(), 10);
        assert_eq!(drawn[1].len(), 10);
    }

    #[test]
    fn a_held_value_inside_one_vendor_chunk_is_not_a_gap() {
        // Change points 150 slots apart (period 1 s): still inside one 200-slot chunk.
        let samples = vec![s(0.0, 5.0), s(150.0, 5.0), s(300.0, 6.0)];
        let threshold = gap_threshold(PlotMode::Raw, None, Some(1), &samples);
        assert_eq!(threshold, 200.0);
        assert_eq!(runs(&samples, 0..3, threshold).len(), 1);
        // A silence longer than a chunk is a hole.
        let far = vec![s(0.0, 5.0), s(500.0, 5.0)];
        assert_eq!(runs(&far, 0..2, threshold).len(), 2);
    }

    #[test]
    fn statistic_gaps_break_at_a_missing_bucket() {
        // Buckets of 60 s; bucket 2 has no data, so buckets 1 and 3 are 120 s apart.
        let samples = vec![s(0.0, 1.0), s(60.0, 1.0), s(180.0, 2.0), s(240.0, 2.0)];
        let threshold = gap_threshold(PlotMode::Avg, Some(60), None, &samples);
        assert_eq!(runs(&samples, 0..4, threshold).len(), 2);
    }

    #[test]
    fn nan_values_are_breaks() {
        let samples = vec![s(0.0, 1.0), s(1.0, f64::NAN), s(2.0, 3.0)];
        let drawn = runs(&samples, 0..3, f64::INFINITY);
        assert_eq!(drawn.len(), 2);
    }

    #[test]
    fn cursor_reads_nothing_inside_a_hole() {
        let samples = vec![s(0.0, 1.0), s(10.0, 2.0), s(1000.0, 3.0)];
        assert_eq!(value_at(&samples, 5.0, 100.0), Some(1.0));
        assert_eq!(value_at(&samples, 500.0, 100.0), None);
        assert_eq!(value_at(&samples, -1.0, 100.0), None);
        assert_eq!(value_at(&samples, 1000.0, 100.0), Some(3.0));
    }

    #[test]
    fn visible_takes_one_sample_either_side() {
        let samples: Vec<Sample> = (0..100).map(|i| s(i as f64, i as f64)).collect();
        let range = visible(
            &samples,
            Window {
                from: 40.0,
                to: 50.0,
            },
        );
        assert_eq!(samples[range.start].t, 39.0);
        assert_eq!(samples[range.end - 1].t, 51.0);
    }

    #[test]
    fn decimation_keeps_the_peak_of_each_column() {
        let samples: Vec<Sample> = (0..10_000)
            .map(|i| s(i as f64, if i == 4321 { 99.0 } else { 0.0 }))
            .collect();
        let window = Window {
            from: 0.0,
            to: 10_000.0,
        };
        let reduced = decimate(&samples, window, 100);
        assert!(reduced.len() <= 200);
        assert!(reduced.iter().any(|p| p.v == 99.0));
        // Short runs are not touched.
        assert_eq!(decimate(&samples[..10], window, 100).len(), 10);
    }

    #[test]
    fn range_uses_pen_limits_then_data_then_a_unit_span() {
        assert_eq!(
            resolve_range(Some(0.0), Some(100.0), Some((3.0, 4.0))),
            (0.0, 100.0)
        );
        let (lo, hi) = resolve_range(None, None, Some((10.0, 20.0)));
        assert!(lo < 10.0 && hi > 20.0);
        assert_eq!(resolve_range(None, None, None), (0.0, 1.0));
        // Limits in the wrong order still give a usable range.
        let (lo, hi) = resolve_range(Some(5.0), Some(5.0), None);
        assert!(hi > lo);
    }

    #[test]
    fn ticks_are_round_and_inside_the_window() {
        let window = Window {
            from: 1_000_000.0,
            to: 1_003_600.0,
        };
        let ticks = time_ticks(window, 6);
        assert!(!ticks.is_empty());
        assert!(ticks.iter().all(|t| *t >= window.from && *t <= window.to));
        let spacing = ticks[1] - ticks[0];
        assert!(ticks
            .windows(2)
            .all(|pair| (pair[1] - pair[0] - spacing).abs() < 1e-9));
    }

    #[test]
    fn local_input_round_trips_and_rejects_nonsense() {
        let t = parse_local("2026-01-15 08:30").expect("valid");
        assert_eq!(format_full(t), "2026-01-15 08:30:00");
        assert_eq!(parse_local("2026-01-15 08:30:15").expect("valid") - t, 15.0);
        assert!(parse_local("yesterday").is_err());
        assert!(parse_local("2026-13-40 00:00").is_err());
    }

    #[test]
    fn colours_parse_both_hex_forms_and_fall_back_to_the_palette() {
        assert_eq!(pen_color(Some("#1E88E5"), 3), 0x1E88E5);
        assert_eq!(pen_color(Some("#f00"), 0), 0xFF0000);
        assert_eq!(pen_color(Some("red"), 1), PALETTE[1]);
        assert_eq!(pen_color(None, 9), PALETTE[1]);
        assert_eq!(hex_color(0x0A0B0C), "#0A0B0C");
    }

    #[test]
    fn csv_quotes_and_leaves_missing_values_empty() {
        let text = to_csv(&[
            CsvRow {
                t: 0.0,
                tag: "A,B",
                unit: "℃",
                value: 1.5,
            },
            CsvRow {
                t: 60.0,
                tag: "T\"1",
                unit: "",
                value: f64::NAN,
            },
        ]);
        assert!(text.starts_with('\u{feff}'));
        assert!(text.contains("\"A,B\""));
        assert!(text.contains("\"T\"\"1\""));
        let missing_row = text.lines().nth(2).expect("second row");
        assert!(
            missing_row.ends_with("\"T\"\"1\",,"),
            "missing value is an empty cell: {missing_row}"
        );
    }

    #[test]
    fn plot_holds_the_newest_raw_value_to_now_only_when_following() {
        let pen = Pen::new("TI0001", 0);
        let samples = vec![s(0.0, 1.0), s(10.0, 2.0)];
        let input = PenInput {
            pen: &pen,
            unit: Some("℃"),
            samples: &samples,
            threshold: 100.0,
        };
        let window = Window {
            from: 0.0,
            to: 100.0,
        };
        let live = build_plot(
            std::slice::from_ref(&input),
            window,
            PlotMode::Raw,
            Some(60.0),
        );
        let last = live.pens[0].runs[0].last().copied().expect("run");
        assert_eq!((last.t, last.v), (60.0, 2.0));
        let fixed = build_plot(std::slice::from_ref(&input), window, PlotMode::Raw, None);
        assert_eq!(fixed.pens[0].runs[0].last().map(|p| p.t), Some(10.0));
        // Statistics never hold.
        let stats = build_plot(
            std::slice::from_ref(&input),
            window,
            PlotMode::Avg,
            Some(60.0),
        );
        assert_eq!(stats.pens[0].runs[0].last().map(|p| p.t), Some(10.0));
        assert!(!stats.step);
    }

    #[test]
    fn plot_range_follows_the_visible_data_unless_the_pen_fixes_it() {
        let samples = vec![s(0.0, 10.0), s(10.0, 20.0)];
        let mut pen = Pen::new("TI0001", 0);
        let window = Window {
            from: 0.0,
            to: 10.0,
        };
        let auto = build_plot(
            &[PenInput {
                pen: &pen,
                unit: None,
                samples: &samples,
                threshold: 100.0,
            }],
            window,
            PlotMode::Raw,
            None,
        );
        assert!(auto.pens[0].lo < 10.0 && auto.pens[0].hi > 20.0);
        pen.min = Some(0.0);
        pen.max = Some(100.0);
        let fixed = build_plot(
            &[PenInput {
                pen: &pen,
                unit: None,
                samples: &samples,
                threshold: 100.0,
            }],
            window,
            PlotMode::Raw,
            None,
        );
        assert_eq!((fixed.pens[0].lo, fixed.pens[0].hi), (0.0, 100.0));
        assert!((fixed.pens[0].frac(50.0) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn preset_spans_are_the_toolbar_spans() {
        assert_eq!(Preset::matching(8.0 * 3600.0), Some(Preset::H8));
        assert_eq!(Preset::matching(90.0), None);
        assert_eq!(Preset::D7.seconds(), 604_800.0);
    }
}
