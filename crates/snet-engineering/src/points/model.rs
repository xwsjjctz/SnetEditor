//! The point table of the open project, as rows the page can show and filter. Reading is file work
//! (`load`); building the rows and the filter are pure, so they are tested on synthetic data.

use snet_protocol::{
    alarm_config::{read_alarm_db, AlarmDb, AlarmRecord, AlarmSettings},
    parse_project_directory,
    project_points::{read_point_groups, PointGroup},
    ProjectCatalog, ProjectPoint, ProjectValueType,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// One row of the point table.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct PointRow {
    pub tag: String,
    pub packed_index: u16,
    /// 浮点 / 整型 / 其它.
    pub kind: &'static str,
    pub value_type: ProjectValueType,
    pub comment: String,
    /// Engineering range `(low, high)` when both are set.
    pub range: Option<(f32, f32)>,
    pub unit: String,
    /// The point group's name, or empty.
    pub group: String,
    /// `槽 3 / 通道 5`, or empty when the point is not linked to a channel.
    pub io: String,
    /// The alarm in words (`严重 · HH 95 H 80`), or empty when the point has no alarm record.
    pub alarm: String,
}

/// One point group.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct GroupRow {
    pub name: String,
    pub id: u32,
    pub members: usize,
}

/// Everything the points page shows about one project.
#[derive(Clone, Debug, serde::Serialize)]
pub struct PointsModel {
    #[serde(skip)]
    pub root: PathBuf,
    pub project_name: String,
    /// `Data01` and so on: the station folder the points belong to.
    pub data_directory: String,
    pub station_name: String,
    pub rows: Vec<PointRow>,
    pub groups: Vec<GroupRow>,
    /// Points that have an alarm record.
    pub alarm_points: usize,
    /// Things that could not be read (the table still shows).
    pub notes: Vec<String>,
}

impl PointsModel {
    /// Names of the groups, in file order.
    pub fn group_names(&self) -> Vec<String> {
        self.groups.iter().map(|group| group.name.clone()).collect()
    }
}

/// Read the point table of the project at `root`. The station is the one the library selects (the
/// largest `rdb/base.db`), which is the only station with points in the usual project.
pub fn load(root: &Path) -> Result<PointsModel, String> {
    let catalog = parse_project_directory(root, None).map_err(|error| error.to_string())?;
    let rdb = root.join(&catalog.data_directory).join("rdb");
    let mut notes = Vec::new();
    let groups = match read_point_groups(&rdb) {
        Ok(groups) => groups,
        Err(error) => {
            notes.push(format!("点组 dgrp.db 没读出来：{error}"));
            Vec::new()
        }
    };
    let alarms: Option<AlarmDb> = match read_alarm_db(&rdb.join("alarm.db")) {
        Ok(db) => Some(db),
        Err(error) => {
            notes.push(format!("报警 alarm.db 没读出来，报警列留空：{error}"));
            None
        }
    };
    Ok(build_model(root, &catalog, &groups, alarms.as_ref(), notes))
}

/// The model from the parsed pieces. Pure.
pub fn build_model(
    root: &Path,
    catalog: &ProjectCatalog,
    groups: &[PointGroup],
    alarms: Option<&AlarmDb>,
    notes: Vec<String>,
) -> PointsModel {
    let mut group_of: HashMap<u16, String> = HashMap::new();
    for group in groups {
        for member in &group.members {
            group_of
                .entry(*member)
                .or_insert_with(|| group.name.clone());
        }
    }
    let by_index = alarms.map(AlarmDb::by_index).unwrap_or_default();
    let mut rows: Vec<PointRow> = catalog
        .points
        .iter()
        .map(|point| {
            let alarm = by_index
                .get(&point.packed_index)
                .map(|record| alarm_text(record, point.value_type))
                .unwrap_or_default();
            point_row(point, group_of.get(&point.packed_index), alarm)
        })
        .collect();
    rows.sort_by_key(|row| row.packed_index);
    PointsModel {
        root: root.to_path_buf(),
        project_name: catalog.project_name.clone(),
        data_directory: catalog.data_directory.clone(),
        station_name: catalog.station_name.clone(),
        rows,
        groups: groups
            .iter()
            .map(|group| GroupRow {
                name: group.name.clone(),
                id: group.id,
                members: group.members.len(),
            })
            .collect(),
        alarm_points: by_index.len(),
        notes,
    }
}

fn point_row(point: &ProjectPoint, group: Option<&String>, alarm: String) -> PointRow {
    PointRow {
        tag: point.tag.clone(),
        packed_index: point.packed_index,
        kind: kind_name(point.value_type),
        value_type: point.value_type,
        comment: point.comment.clone().unwrap_or_default(),
        range: match (point.engineering_low, point.engineering_high) {
            (Some(low), Some(high)) => Some((low, high)),
            _ => None,
        },
        unit: point.unit.clone().unwrap_or_default(),
        group: group.cloned().unwrap_or_default(),
        io: match (point.module_address, point.channel) {
            (Some(slot), Some(channel)) => format!("槽 {slot} / 通道 {channel}"),
            _ => String::new(),
        },
        alarm,
    }
}

/// 浮点 / 整型 / 其它.
pub fn kind_name(value_type: ProjectValueType) -> &'static str {
    match value_type {
        ProjectValueType::Float32 => "浮点",
        ProjectValueType::Int32 => "整型",
        ProjectValueType::Unknown => "其它",
    }
}

/// The alarm of one record in words: the level, then the limits that are on (analog) or the switch
/// type (switch).
pub fn alarm_text(record: &AlarmRecord, value_type: ProjectValueType) -> String {
    let level = record.level().name_zh();
    match record.settings(value_type) {
        AlarmSettings::Analog(analog) => {
            let limits: Vec<String> = [
                ("HH", analog.high_high),
                ("H", analog.high),
                ("L", analog.low),
                ("LL", analog.low_low),
                ("变差", analog.deviation),
            ]
            .into_iter()
            .filter_map(|(name, value)| value.map(|value| format!("{name} {value}")))
            .collect();
            if limits.is_empty() {
                format!("{level} · 无限值")
            } else {
                format!("{level} · {}", limits.join(" "))
            }
        }
        AlarmSettings::Switch(Some(kind)) => format!("{level} · {}", kind.name_zh()),
        AlarmSettings::Switch(None) => format!("{level} · 未选类型"),
        AlarmSettings::Other => format!("{level} · 其它"),
    }
}

/// What the table shows: a group, and a search text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub query: String,
    pub group: Option<String>,
}

impl Filter {
    pub fn matches(&self, row: &PointRow) -> bool {
        let in_group = match &self.group {
            Some(group) => row.group == *group,
            None => true,
        };
        in_group && matches_query(row, self.query.trim())
    }
}

fn matches_query(row: &PointRow, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let query = query.to_lowercase();
    row.tag.to_lowercase().contains(&query)
        || row.comment.to_lowercase().contains(&query)
        || row.unit.to_lowercase().contains(&query)
        || row.group.to_lowercase().contains(&query)
        || row.io.to_lowercase().contains(&query)
        || row.packed_index.to_string() == query
}

/// Indices of the rows that pass the filter, in table order.
pub fn visible(rows: &[PointRow], filter: &Filter) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| filter.matches(row))
        .map(|(index, _)| index)
        .collect()
}

/// `0 ~ 100`, or a dash when the range is not set.
pub fn range_text(range: Option<(f32, f32)>) -> String {
    match range {
        Some((low, high)) => format!("{low} ~ {high}"),
        None => String::new(),
    }
}

/// Synthetic data for the tests of this page (no field project is read).
#[cfg(test)]
pub mod fixtures {
    use super::*;
    use snet_protocol::{project_points::PointGroup, ProjectCatalog, ProjectPoint};

    pub fn point(tag: &str, index: u16, value_type: ProjectValueType) -> ProjectPoint {
        ProjectPoint {
            station: 0,
            packed_index: index,
            info_id: 0,
            tag: tag.to_owned(),
            comment: Some(format!("{tag} 注释")),
            unit_id: None,
            unit: Some("℃".to_owned()),
            engineering_low: Some(0.0),
            engineering_high: Some(100.0),
            value_type,
            value_type_code: 0,
            module_address: Some(3),
            channel: Some(5),
            base_flags: 0,
            mapping_confidence: "test",
            raw_base: Vec::new(),
            raw_info: None,
            raw_dev: None,
        }
    }

    pub fn catalog() -> ProjectCatalog {
        ProjectCatalog {
            project_name: "合成工程".to_owned(),
            wire_project_id: None,
            station: 0,
            station_name: "CS1".to_owned(),
            fingerprint: String::new(),
            parser_version: 1,
            data_directory: "Data01".to_owned(),
            points: vec![
                point("FV1001", 7, ProjectValueType::Float32),
                point("PI1002", 2, ProjectValueType::Float32),
                point("MOT2001", 9, ProjectValueType::Int32),
            ],
        }
    }

    /// One group `CALC` holding `FV1001`.
    pub fn groups() -> Vec<PointGroup> {
        vec![PointGroup {
            id: 0x100,
            name: "CALC".to_owned(),
            members: vec![7],
        }]
    }

    /// The model of `catalog()` with `groups()` and no alarm records.
    pub fn model() -> PointsModel {
        build_model(
            Path::new("synthetic"),
            &catalog(),
            &groups(),
            None,
            Vec::new(),
        )
    }

    pub fn analog_record(index: u16) -> AlarmRecord {
        AlarmRecord {
            index,
            system: false,
            reserved_02: 0,
            // Every limit on: HH, H, L, LL and the deviation.
            mask: 0x10 | 0x08 | 0x02 | 0x04 | 0x01,
            level_word: 2, // 严重
            reserved_08: 0,
            reserved_0a: 0,
            high_high: 90.0,
            high: 80.0,
            low: 20.0,
            low_low: 10.0,
            deviation: 1.0,
            deadband: 0.0,
            reserved_24: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use snet_protocol::alarm_config::{AlarmDbHeader, AlarmRecord};

    #[test]
    fn rows_come_in_packed_index_order_with_group_and_alarm() {
        let groups = vec![PointGroup {
            id: 0x100,
            name: "CALC".to_owned(),
            members: vec![7],
        }];
        let alarms = AlarmDb {
            header: AlarmDbHeader {
                station: 0,
                point_records: 1,
                system_records: 0,
                project_id: 0,
                flag_14: 1,
            },
            records: vec![analog_record(7)],
        };
        let model = build_model(
            Path::new("synthetic"),
            &catalog(),
            &groups,
            Some(&alarms),
            Vec::new(),
        );
        let tags: Vec<&str> = model.rows.iter().map(|row| row.tag.as_str()).collect();
        assert_eq!(tags, ["PI1002", "FV1001", "MOT2001"]);
        let fv = model
            .rows
            .iter()
            .find(|row| row.tag == "FV1001")
            .expect("row");
        assert_eq!(fv.group, "CALC");
        assert_eq!(fv.io, "槽 3 / 通道 5");
        assert_eq!(fv.alarm, "严重 · HH 90 H 80 L 20 LL 10 变差 1");
        assert_eq!(fv.range, Some((0.0, 100.0)));
        assert_eq!(model.alarm_points, 1);
        assert_eq!(model.groups[0].members, 1);
        let pi = model
            .rows
            .iter()
            .find(|row| row.tag == "PI1002")
            .expect("row");
        assert!(pi.group.is_empty() && pi.alarm.is_empty());
    }

    #[test]
    fn a_switch_alarm_names_its_type() {
        let record = AlarmRecord {
            mask: 2 << 5, // 数关
            level_word: 1,
            ..analog_record(9)
        };
        assert_eq!(alarm_text(&record, ProjectValueType::Int32), "较重 · 数关");
    }

    #[test]
    fn the_filter_matches_group_text_and_index() {
        let groups = vec![PointGroup {
            id: 0x100,
            name: "CALC".to_owned(),
            members: vec![7],
        }];
        let model = build_model(
            Path::new("synthetic"),
            &catalog(),
            &groups,
            None,
            Vec::new(),
        );
        let rows = &model.rows;
        let all = visible(rows, &Filter::default());
        assert_eq!(all.len(), 3);
        let by_group = visible(
            rows,
            &Filter {
                query: String::new(),
                group: Some("CALC".to_owned()),
            },
        );
        assert_eq!(
            by_group
                .iter()
                .map(|i| rows[*i].tag.as_str())
                .collect::<Vec<_>>(),
            ["FV1001"]
        );
        let by_text = visible(
            rows,
            &Filter {
                query: "fv10".to_owned(),
                group: None,
            },
        );
        assert_eq!(by_text.len(), 1);
        let by_index = visible(
            rows,
            &Filter {
                query: "9".to_owned(),
                group: None,
            },
        );
        assert_eq!(rows[by_index[0]].tag, "MOT2001");
        let none = visible(
            rows,
            &Filter {
                query: "没有这个".to_owned(),
                group: None,
            },
        );
        assert!(none.is_empty());
    }

    #[test]
    fn range_text_shows_a_dash_when_unset() {
        assert_eq!(range_text(None), "");
        assert_eq!(range_text(Some((0.0, 100.5))), "0 ~ 100.5");
    }
}
