//! The offline evaluation panel (离线求值): parse the form, run `snet_apu::sim::simulate` and shape
//! the result for the table and the chart.
//!
//! Results are **offline evaluations** of the parsed program logic. They are not controller
//! measurements, and the page labels them that way. The run reads files and computes for a while,
//! so the page calls [`run`] from a background task.

use super::model::Loaded;
use snet_apu::analysis::TagMap;
use snet_apu::sim::{
    simulate, tag_index, written_points, DelayMode, DotUnit, Event, FbOrder, OrderMode, SimRequest,
    SimResult, Watch,
};
use snet_apu::ApuPouKind;

/// The panel's fields, as typed.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields, default)]
pub struct SimForm {
    /// Values set before the first cycle: `TAG=值, TAG=值`.
    pub sets: String,
    /// Values set at a time: `30s:TAG=20, 1m:TAG=5`.
    pub ats: String,
    /// What to record: `TAG`, or `POU:#N.out1` / `POU:#N.in2` / `POU:#N.变量`. Empty records the
    /// record points the programs write.
    pub watches: String,
    /// Run length in seconds.
    pub seconds: String,
    /// Sampling interval: `1s`, `500ms`, `40t` (base cycles).
    pub every: String,
}

impl Default for SimForm {
    fn default() -> Self {
        Self {
            sets: String::new(),
            ats: String::new(),
            watches: String::new(),
            seconds: "60".to_owned(),
            every: "1s".to_owned(),
        }
    }
}

/// Split a comma, semicolon or line separated list, dropping empty items. Both the ASCII and the
/// full-width separators are accepted, since the form is typed in Chinese input.
pub fn split_items(text: &str) -> Vec<&str> {
    text.split([',', ';', '\n', '，', '；'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect()
}

/// `30s`, `500ms`, `2m`, or `40t` (base cycles) as a number of base cycles.
pub fn parse_time(text: &str, base_cycle_ms: u32) -> Result<u64, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let value: f64 = number
        .parse()
        .map_err(|_| format!("时间 {text:?} 不认识；写 30s、500ms、2m 或 40t（基本周期数）"))?;
    if value < 0.0 {
        return Err(format!("时间不能为负：{text:?}"));
    }
    let ms = match unit.trim() {
        "t" | "tick" | "ticks" => return Ok(value.round() as u64),
        "ms" => value,
        "" | "s" => value * 1000.0,
        "m" | "min" => value * 60_000.0,
        other => return Err(format!("时间单位 {other:?} 不认识；用 ms、s、m 或 t")),
    };
    Ok((ms / f64::from(base_cycle_ms.max(1))).round() as u64)
}

/// `TAG=VALUE`.
fn parse_assignment(text: &str) -> Result<(String, f64), String> {
    let (tag, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{text:?} 应写成 TAG=数值"))?;
    let value: f64 = value
        .trim()
        .parse()
        .map_err(|_| format!("{text:?} 的值不是数字"))?;
    if !value.is_finite() {
        return Err("expected a finite value".into());
    }
    Ok((tag.trim().to_owned(), value))
}

/// Resolve the record point a name stands for (case-insensitive).
fn point(index: &std::collections::HashMap<String, u32>, name: &str) -> Result<u32, String> {
    index
        .get(&name.to_lowercase())
        .copied()
        .ok_or_else(|| format!("没有位号 {name:?}"))
}

/// Run the form on dataset `dataset` of a loaded project. Blocking: call it off the UI thread.
pub fn run(loaded: &Loaded, dataset: usize, form: &SimForm) -> Result<SimResult, String> {
    let dataset = loaded
        .datasets
        .get(dataset)
        .ok_or_else(|| "没有这个数据集".to_owned())?;
    let document = &dataset.document;
    let base_cycle_ms = document
        .configuration
        .as_ref()
        .map(|configuration| configuration.base_cycle_ms)
        .filter(|ms| *ms > 0)
        .ok_or_else(|| "工程没有基本周期，无法仿真".to_owned())?;
    let tags: &TagMap = &loaded.tags;
    let names = tag_index(tags);

    let seconds: f64 = form
        .seconds
        .trim()
        .parse()
        .map_err(|_| "时长要写秒数，例如 60".to_owned())?;
    if !(seconds > 0.0 && seconds.is_finite()) {
        return Err("时长必须大于 0".to_owned());
    }
    let ticks = ((seconds * 1000.0) / f64::from(base_cycle_ms)).ceil() as u64;
    let every = parse_time(&form.every, base_cycle_ms)?.clamp(1, ticks.max(1));

    let mut initial = Vec::new();
    for item in split_items(&form.sets) {
        let (name, value) = parse_assignment(item)?;
        initial.push((point(&names, &name)?, value));
    }
    let mut events = Vec::new();
    for item in split_items(&form.ats) {
        let (time, assignment) = item
            .split_once(':')
            .ok_or_else(|| format!("{item:?} 应写成 时间:TAG=数值，例如 30s:TAG=20"))?;
        let (name, value) = parse_assignment(assignment)?;
        events.push(Event {
            tick: parse_time(time, base_cycle_ms)?,
            point: point(&names, &name)?,
            value,
        });
    }

    let mut watches: Vec<(String, Watch)> = Vec::new();
    for item in split_items(&form.watches) {
        if let Some((pou, rest)) = item.split_once(":#") {
            let (block, pin) = rest
                .split_once('.')
                .ok_or_else(|| format!("{item:?} 应写成 POU:#N.out1 或 POU:#N.in1"))?;
            let block: u32 = block
                .parse()
                .map_err(|_| format!("{item:?} 的块号不是数字"))?;
            let pou_name = resolve_pou(document, pou)?;
            let lower = pin.to_lowercase();
            let numbered =
                |prefix: &str| -> Option<u32> { lower.strip_prefix(prefix)?.parse().ok() };
            let watch = if let Some(out) = numbered("out") {
                Watch::BlockOut {
                    pou: pou_name,
                    block,
                    out,
                }
            } else if let Some(pin) = numbered("in") {
                Watch::BlockIn {
                    pou: pou_name,
                    block,
                    pin,
                }
            } else {
                Watch::Variable {
                    pou: pou_name,
                    block,
                    name: pin.to_owned(),
                }
            };
            watches.push((item.to_owned(), watch));
        } else {
            let reference = point(&names, item)?;
            let name = tags
                .get(&reference)
                .map(|info| info.tag.clone())
                .unwrap_or_else(|| item.to_owned());
            watches.push((name, Watch::Point(reference)));
        }
    }
    if watches.is_empty() {
        for reference in written_points(document, &[]) {
            let name = tags
                .get(&reference)
                .map(|info| info.tag.clone())
                .unwrap_or_else(|| format!("点#{reference}"));
            watches.push((name, Watch::Point(reference)));
        }
        if watches.is_empty() {
            return Err("程序没有写任何记录点，请在“观察”里填要看的位号".to_owned());
        }
    }

    if ticks > 100_000
        || watches.len() > 512
        || (ticks / every + 1) * watches.len() as u64 > 1_000_000
    {
        return Err("simulation exceeds tick, watch or sample limit".into());
    }
    let request = SimRequest {
        document,
        pous: Vec::new(),
        tags: Some(tags),
        units: dataset.units.as_ref(),
        order: OrderMode::Unit,
        fb_order: FbOrder::File,
        delay: DelayMode::Current,
        dot: DotUnit::Seconds,
        initial,
        events,
        plants: Vec::new(),
        watches,
        ticks,
        every,
    };
    simulate(&request).map_err(|error| error.to_string())
}

/// The POU a watch refers to: an exact name, else the one name that contains the text.
fn resolve_pou(document: &snet_apu::ApuDocument, text: &str) -> Result<String, String> {
    if let Some(exact) = document
        .pous
        .iter()
        .find(|pou| pou.name.eq_ignore_ascii_case(text))
    {
        return Ok(exact.name.clone());
    }
    let needle = text.to_lowercase();
    let hits: Vec<&str> = document
        .pous
        .iter()
        .filter(|pou| pou.kind == ApuPouKind::Program || pou.kind == ApuPouKind::FunctionBlock)
        .filter(|pou| pou.name.to_lowercase().contains(&needle))
        .map(|pou| pou.name.as_str())
        .collect();
    match hits.as_slice() {
        [one] => Ok((*one).to_owned()),
        [] => Err(format!("没有程序 {text:?}")),
        _ => Err(format!("{text:?} 对应好几个程序，写完整名字")),
    }
}

/// One plotted column: time in seconds against the value (gaps are left out).
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub name: String,
    pub points: Vec<(f64, f64)>,
}

/// The columns of a result as chart series, in column order.
pub fn series(result: &SimResult) -> Vec<Series> {
    result
        .columns
        .iter()
        .enumerate()
        .map(|(column, name)| Series {
            name: name.clone(),
            points: result
                .rows
                .iter()
                .filter_map(|row| {
                    let value = (*row.values.get(column)?)?;
                    value
                        .is_finite()
                        .then_some((row.time_ms as f64 / 1000.0, value))
                })
                .collect(),
        })
        .collect()
}

/// Cell text for the table: whole numbers without decimals, `?` for unknown.
pub fn cell_text(value: Option<f64>) -> String {
    match value {
        Some(v) if v.is_finite() && (v - v.round()).abs() < 1e-9 && v.abs() < 1e9 => {
            format!("{}", v.round() as i64)
        }
        Some(v) if v.is_finite() => format!("{v:.4}"),
        _ => "?".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::fixture;
    use super::*;

    #[test]
    fn lists_accept_both_separators_and_drop_blanks() {
        assert_eq!(split_items("a=1, b=2；c=3\n\n"), vec!["a=1", "b=2", "c=3"]);
        assert!(split_items("  ").is_empty());
    }

    #[test]
    fn times_are_seconds_by_default_and_base_cycles_with_t() {
        // 50 ms base cycle: 30 s is 600 cycles, 500 ms is 10, 40 t is 40 as written.
        assert_eq!(parse_time("30s", 50).unwrap(), 600);
        assert_eq!(parse_time("30", 50).unwrap(), 600);
        assert_eq!(parse_time("500ms", 50).unwrap(), 10);
        assert_eq!(parse_time("2m", 50).unwrap(), 2400);
        assert_eq!(parse_time("40t", 50).unwrap(), 40);
        assert!(parse_time("3 h", 50).is_err());
        assert!(parse_time("-1s", 50).is_err());
    }

    #[test]
    fn assignments_need_an_equals_and_a_number() {
        assert_eq!(
            parse_assignment("A_B = 2.5").unwrap(),
            ("A_B".to_owned(), 2.5)
        );
        assert!(parse_assignment("A_B").is_err());
        assert!(parse_assignment("A_B=x").is_err());
    }

    #[test]
    fn limits_offline_work() {
        let loaded = fixture::loaded();
        let form = SimForm {
            seconds: "1e30".into(),
            ..Default::default()
        };
        assert!(run(&loaded, 0, &form).unwrap_err().contains("limit"));
        assert!(parse_assignment("A=NaN").is_err());
    }

    #[test]
    fn a_run_records_the_points_the_program_writes() {
        let loaded = fixture::loaded();
        let form = SimForm {
            sets: "TAG0101_SV=12".to_owned(),
            seconds: "1".to_owned(),
            every: "10t".to_owned(),
            ..SimForm::default()
        };
        let result = run(&loaded, 0, &form).expect("simulation runs");
        assert_eq!(result.base_cycle_ms, 50);
        // One second at 50 ms is 20 cycles; sampled every 10 cycles.
        assert!(!result.rows.is_empty());
        assert_eq!(result.columns, vec!["TAG0101_OUT".to_owned()]);
        let plotted = series(&result);
        assert_eq!(plotted.len(), 1);
        assert!(!plotted[0].points.is_empty());
    }

    #[test]
    fn unknown_points_and_bad_times_are_reported_in_words() {
        let loaded = fixture::loaded();
        let unknown = SimForm {
            sets: "NO_SUCH_TAG=1".to_owned(),
            ..SimForm::default()
        };
        assert!(run(&loaded, 0, &unknown)
            .unwrap_err()
            .contains("NO_SUCH_TAG"));
        let bad_seconds = SimForm {
            seconds: "0".to_owned(),
            ..SimForm::default()
        };
        assert!(run(&loaded, 0, &bad_seconds).is_err());
        assert!(run(&loaded, 9, &SimForm::default()).is_err());
    }

    #[test]
    fn cells_show_whole_numbers_and_question_marks() {
        assert_eq!(cell_text(Some(3.0)), "3");
        assert_eq!(cell_text(Some(0.5)), "0.5000");
        assert_eq!(cell_text(None), "?");
    }
}
