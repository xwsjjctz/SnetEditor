//! Pure state of the history configuration page: the view rows built from the parsed files, the
//! staged steps, the tag search over the project points. No file access here.

use snet_protocol::history::{info_id_point, DisplayLimit, HdbConfig};
use snet_protocol::history_config::{DlOp, HdbOp};
use std::collections::HashMap;

/// A control-station point from the project's point table.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CatalogPoint {
    /// Station id as the history file counts it (`Data01` = 0).
    pub station: u16,
    pub packed: u16,
    pub tag: String,
    pub comment: String,
}

/// One staged change (applied in order; `Hdb` steps go to `hdb.cfg`, `Dl` steps to `Cfg/dl.db`).
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Hdb(HdbOp),
    Dl(DlOp),
}

/// Kind of a step for the change list (add / edit / remove).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Add,
    Edit,
    Remove,
}

impl Step {
    pub fn kind(&self) -> StepKind {
        match self {
            Step::Hdb(HdbOp::AddPeriod { .. })
            | Step::Hdb(HdbOp::AddGroup { .. })
            | Step::Hdb(HdbOp::AddPoint { .. })
            | Step::Dl(DlOp::Set { .. }) => StepKind::Add,
            Step::Hdb(HdbOp::DeletePeriod { .. })
            | Step::Hdb(HdbOp::DeleteGroup { .. })
            | Step::Hdb(HdbOp::RemovePoint { .. })
            | Step::Dl(DlOp::Remove { .. }) => StepKind::Remove,
            _ => StepKind::Edit,
        }
    }

    /// One line in Chinese for the change list.
    pub fn label(&self, names: &dyn Fn(u16, u16) -> String) -> String {
        match self {
            Step::Hdb(op) => match op {
                HdbOp::AddPeriod { seconds } => format!("新增记录类型 {seconds} 秒"),
                HdbOp::DeletePeriod { index } => format!("删除记录类型 #{index}"),
                HdbOp::AddGroup { name, period } => format!("新增记录组 {name}（类型 #{period}）"),
                HdbOp::RenameGroup { index, name } => format!("记录组 #{index} 改名为 {name}"),
                HdbOp::DeleteGroup { index } => format!("删除记录组 #{index}"),
                HdbOp::AddPoint {
                    station,
                    packed,
                    group,
                    qs_follow,
                    precision,
                } => format!(
                    "加入记录点 {}（组 #{group}，QS 跟随 {}，精度 {precision}）",
                    names(*station, *packed),
                    if *qs_follow { "开" } else { "关" }
                ),
                HdbOp::RemovePoint { station, packed } => {
                    format!("移除记录点 {}", names(*station, *packed))
                }
                HdbOp::SetPointGroup {
                    station,
                    packed,
                    group,
                } => format!("记录点 {} 改到组 #{group}", names(*station, *packed)),
                HdbOp::SetPointQsFollow {
                    station,
                    packed,
                    on,
                } => format!(
                    "记录点 {} QS 跟随{}",
                    names(*station, *packed),
                    if *on { "开" } else { "关" }
                ),
                HdbOp::SetPointPrecision {
                    station,
                    packed,
                    precision,
                } => format!("记录点 {} 精度改为 {precision}", names(*station, *packed)),
                HdbOp::SetFileKeep { keep } => match keep {
                    Some(days) => format!("保留天数改为 {days} 天"),
                    None => "保留天数改为不限".to_owned(),
                },
                HdbOp::SetSavePath { path } => format!("保存路径改为 {path}"),
            },
            Step::Dl(op) => match op {
                DlOp::Set { info_id, max, min } => {
                    let (station, packed) = info_key(*info_id);
                    format!("趋势上下限 {} 设为 {max} ～ {min}", names(station, packed))
                }
                DlOp::Remove { info_id } => {
                    let (station, packed) = info_key(*info_id);
                    format!("删除趋势上下限 {}", names(station, packed))
                }
            },
        }
    }
}

/// Station and packed index of an InfoID (`(info_id >> 16) & 0x3F`, low 16 bits).
pub fn info_key(info_id: u32) -> (u16, u16) {
    match info_id_point(info_id) {
        Some((station, packed)) => (station as u16, packed),
        None => (0, 0),
    }
}

/// The InfoID of a point, as the trend limits file keys it.
pub fn info_id_of(station: u16, packed: u16) -> u32 {
    ((station as u32) << 16) | packed as u32
}

/// `station:0xPACKED` for a point without a tag.
pub fn key_text(station: u16, packed: u16) -> String {
    format!("{station}:0x{packed:04X}")
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct PeriodRow {
    pub index: u8,
    pub seconds: u32,
    pub groups: u8,
    pub points: u32,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct GroupRow {
    pub index: u8,
    pub name: String,
    pub period: u8,
    pub points: u32,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct PointRow {
    pub station: u16,
    pub packed: u16,
    pub tag: String,
    pub group: u8,
    pub period: u8,
    pub qs: bool,
    pub precision: f32,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct LimitRow {
    pub info_id: u32,
    pub tag: String,
    pub max: f64,
    pub min: f64,
}

/// Everything the page shows of the history configuration.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct HistView {
    pub periods: Vec<PeriodRow>,
    pub groups: Vec<GroupRow>,
    pub points: Vec<PointRow>,
    pub limits: Vec<LimitRow>,
    pub file_keep: Option<u32>,
    pub save_path: String,
    pub version: u32,
}

/// Tag of a point as the project names it, or its `station:0xPACKED` key.
pub fn tag_of(catalog: &HashMap<(u16, u16), &CatalogPoint>, station: u16, packed: u16) -> String {
    catalog
        .get(&(station, packed))
        .map(|p| p.tag.clone())
        .unwrap_or_else(|| key_text(station, packed))
}

/// Build the view from the parsed configuration, the trend limits and the point catalogue.
pub fn build_view(
    cfg: &HdbConfig,
    limits: &[DisplayLimit],
    catalog: &[CatalogPoint],
    version: u32,
) -> HistView {
    let by_key: HashMap<(u16, u16), &CatalogPoint> =
        catalog.iter().map(|p| ((p.station, p.packed), p)).collect();
    let periods = cfg
        .periods
        .iter()
        .map(|p| PeriodRow {
            index: p.index,
            seconds: p.seconds,
            groups: p.groups(),
            points: p.points,
        })
        .collect();
    let groups = cfg
        .groups
        .iter()
        .map(|g| GroupRow {
            index: g.index,
            name: g.name.clone(),
            period: g.period,
            points: g.points,
        })
        .collect();
    let points = cfg
        .points
        .iter()
        .map(|p| PointRow {
            station: p.station as u16,
            packed: p.packed_index,
            tag: tag_of(&by_key, p.station as u16, p.packed_index),
            group: p.group,
            period: p.period,
            qs: p.qs_follow(),
            precision: p.precision,
        })
        .collect();
    let limits = limits
        .iter()
        .map(|l| {
            let (station, packed) = info_key(l.info_id);
            LimitRow {
                info_id: l.info_id,
                tag: tag_of(&by_key, station, packed),
                max: l.max(),
                min: l.min(),
            }
        })
        .collect();
    HistView {
        periods,
        groups,
        points,
        limits,
        file_keep: cfg.file_keep,
        save_path: cfg.save_path.clone(),
        version,
    }
}

/// Points of the catalogue whose tag or comment contains `query` (case-insensitive), at most
/// `limit` of them, in tag order.
pub fn search<'a>(catalog: &'a [CatalogPoint], query: &str, limit: usize) -> Vec<&'a CatalogPoint> {
    let needle = query.trim().to_ascii_uppercase();
    let mut hits: Vec<&CatalogPoint> = catalog
        .iter()
        .filter(|p| {
            needle.is_empty()
                || p.tag.to_ascii_uppercase().contains(&needle)
                || p.comment.to_ascii_uppercase().contains(&needle)
        })
        .collect();
    hits.sort_by(|a, b| a.tag.cmp(&b.tag));
    hits.truncate(limit);
    hits
}

/// Parse a record-type period in seconds: 1 to 30 days (the vendor limit).
pub fn parse_seconds(text: &str) -> Result<u32, String> {
    let value: u32 = text
        .trim()
        .parse()
        .map_err(|_| "周期要填整数秒".to_owned())?;
    if value == 0 || value > 0x278CFF {
        return Err("周期要在 1 秒到 30 天之间".into());
    }
    Ok(value)
}

/// Parse a number typed by the operator (precision, display limits).
pub fn parse_number(text: &str, what: &str) -> Result<f64, String> {
    let value: f64 = text.trim().parse().map_err(|_| format!("{what}要填数字"))?;
    if !value.is_finite() {
        return Err(format!("{what}要是有限的数"));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::history::{HdbCfgLayout, HdbConfig, HdbGroup, HdbPeriod, HdbPointConfig};

    fn cfg() -> HdbConfig {
        HdbConfig {
            version: 2,
            layout: HdbCfgLayout::Sparse,
            capacity: 0,
            file_keep: Some(30),
            save_path: String::new(),
            periods: vec![
                HdbPeriod {
                    index: 0,
                    flag: 1,
                    seconds: 0,
                    points: 1,
                },
                HdbPeriod {
                    index: 1,
                    flag: 1,
                    seconds: 60,
                    points: 2,
                },
            ],
            groups: vec![HdbGroup {
                index: 0,
                name: "G0".into(),
                period: 0,
                points: 1,
            }],
            points: vec![HdbPointConfig {
                station: 0,
                packed_index: 5,
                period: 0,
                group: 0,
                mode: 1,
                precision: 0.5,
            }],
        }
    }

    fn catalog() -> Vec<CatalogPoint> {
        vec![
            CatalogPoint {
                station: 0,
                packed: 5,
                tag: "TAG0601".into(),
                comment: "反应温度".into(),
            },
            CatalogPoint {
                station: 0,
                packed: 9,
                tag: "TAG0101".into(),
                comment: "进料阀".into(),
            },
        ]
    }

    #[test]
    fn the_view_names_points_by_their_tag_and_falls_back_to_the_key() {
        let limits = [DisplayLimit {
            info_id: info_id_of(0, 9),
            low: 100.0,
            high: 0.0,
        }];
        let view = build_view(&cfg(), &limits, &catalog(), 7);
        assert_eq!(view.points[0].tag, "TAG0601");
        assert!(view.points[0].qs);
        assert_eq!(view.limits[0].tag, "TAG0101");
        assert_eq!(view.limits[0].max, 100.0);
        assert_eq!(view.file_keep, Some(30));
        assert_eq!(view.version, 7);

        let unknown = build_view(&cfg(), &[], &[], 0);
        assert_eq!(unknown.points[0].tag, "0:0x0005");
    }

    #[test]
    fn the_tag_search_matches_tag_or_comment() {
        let points = catalog();
        assert_eq!(search(&points, "tag06", 10).len(), 1);
        assert_eq!(search(&points, "阀", 10)[0].tag, "TAG0101");
        assert_eq!(search(&points, "", 1).len(), 1);
        assert!(search(&points, "nothing", 10).is_empty());
    }

    #[test]
    fn steps_have_chinese_labels_and_kinds() {
        let names = |s: u16, p: u16| key_text(s, p);
        let add = Step::Hdb(HdbOp::AddPoint {
            station: 0,
            packed: 5,
            group: 0,
            qs_follow: true,
            precision: 0.0,
        });
        assert_eq!(add.kind(), StepKind::Add);
        assert!(add.label(&names).contains("加入记录点"));
        let del = Step::Dl(DlOp::Remove {
            info_id: info_id_of(0, 5),
        });
        assert_eq!(del.kind(), StepKind::Remove);
        assert!(del.label(&names).contains("删除趋势上下限"));
    }

    #[test]
    fn numbers_are_checked() {
        assert_eq!(parse_seconds("60"), Ok(60));
        assert!(parse_seconds("0").is_err());
        assert!(parse_seconds("1.5").is_err());
        assert_eq!(parse_number("-2.5", "精度"), Ok(-2.5));
        assert!(parse_number("x", "精度").is_err());
    }
}
