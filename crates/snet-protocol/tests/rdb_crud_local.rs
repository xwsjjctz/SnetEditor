//! The new point operations (delete point / group, alarm, conversion, unit, retain, feature id)
//! against real local projects. Ignored by default (needs real projects, never committed).
//!
//! ```powershell
//! $env:SNET_RDB_PROJECTS = "C:\...\CS01;C:\...\CS02"
//! $env:SNET_RDB_OUT = "C:\...\scratch"          # where the edited copies go (default: temp dir)
//! cargo test -p snet-protocol --test rdb_crud_local -- --ignored --nocapture
//! ```
//!
//! The source projects are only read; every edit goes to a new directory.
use snet_protocol::{
    alarm_config::{AlarmEdit, LimitEdit},
    project_points::{edit_points, NewPoint, PointAttributes, PointType, PointsSpec, UnitSpec},
    project_range::ConversionEdit,
    rdb_files::{
        parse_base_db, parse_dev_v1_db, verify_rdb_roundtrip, AlarmFile, BaseValueType, CrcState,
        DgrpDb,
    },
};
use std::{fs, path::PathBuf};

fn plain(path: &std::path::Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    if bytes.starts_with(&[0x43, 2]) || bytes.starts_with(b"CRPTUWN1") {
        snet_protocol::decode_project_file(&bytes).unwrap()
    } else {
        bytes
    }
}

#[test]
#[ignore = "needs real local projects: set SNET_RDB_PROJECTS"]
fn the_new_operations_work_on_real_projects() {
    let Ok(list) = std::env::var("SNET_RDB_PROJECTS") else {
        eprintln!("SNET_RDB_PROJECTS is not set; nothing to check");
        return;
    };
    let out_root = std::env::var("SNET_RDB_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    for (n, project) in list
        .split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .enumerate()
    {
        let project = PathBuf::from(project);
        let rdb = project.join("Data01/rdb");
        let before_bytes = fs::read(rdb.join("base.db")).unwrap();
        let base = parse_base_db(&plain(&rdb.join("base.db"))).unwrap();
        let alarm = AlarmFile::parse(&plain(&rdb.join("alarm.db"))).unwrap();
        let dev_v1 = parse_dev_v1_db(&plain(&rdb.join("dev_v1.db"))).unwrap();
        let dgrp = DgrpDb::parse(&plain(&rdb.join("dgrp.db"))).unwrap();
        let has_alarm = |index: u16| alarm.point_records().any(|r| r.index == index);
        let has_dev = |index: u16| dev_v1.records.iter().any(|r| r.index() == index);

        // The smallest non-empty group goes away together with its points.
        let victim = dgrp
            .groups
            .iter()
            .filter(|g| !g.members.is_empty() && g.members.len() <= 40)
            .min_by_key(|g| g.members.len())
            .expect("a small group");
        let tag_of = |index: u32| {
            base.records
                .iter()
                .find(|r| u32::from(r.index) == index)
                .unwrap()
                .tag_text()
        };
        let victim_tags: Vec<String> = victim.members.iter().map(|&m| tag_of(m)).collect();
        assert!(base
            .records
            .iter()
            .filter(|r| victim.members.contains(&u32::from(r.index)))
            .all(|r| r.value_type() != BaseValueType::String));
        let victim_index = |t: &str| {
            base.records
                .iter()
                .find(|r| r.tag_text() == t)
                .unwrap()
                .index
        };
        let outside = |r: &&snet_protocol::rdb_files::BaseRecord| {
            !victim.members.contains(&u32::from(r.index))
        };
        // Candidates: a float point without alarm and conversion, an int point with an alarm.
        let float_point = base
            .records
            .iter()
            .filter(outside)
            .find(|r| {
                r.value_type() == BaseValueType::Float && !has_alarm(r.index) && !has_dev(r.index)
            })
            .expect("a plain float point");
        let int_point = base
            .records
            .iter()
            .filter(outside)
            .find(|r| r.value_type() == BaseValueType::Int && has_alarm(r.index));
        let unit_donor = base
            .records
            .iter()
            .find(|r| r.unit_id().is_some())
            .and_then(|r| r.unit_id());

        let mut attributes = vec![PointAttributes {
            tag: float_point.tag_text(),
            unit: unit_donor.map(UnitSpec::Id),
            retain: Some(false),
            feature: Some("0000 0000".into()),
            alarm: Some(AlarmEdit {
                high_high: Some(LimitEdit::Value(95.0)),
                high: Some(LimitEdit::Value(85.0)),
                low: Some(LimitEdit::Value(15.0)),
                low_low: Some(LimitEdit::Value(5.0)),
                deadband: Some(2.0),
                ..Default::default()
            }),
            conversion: Some(ConversionEdit {
                low: Some(0.0),
                high: Some(100.0),
                reverse: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }];
        if let Some(int_point) = int_point {
            attributes.push(PointAttributes {
                tag: int_point.tag_text(),
                alarm: Some(AlarmEdit {
                    switch: Some("off".into()),
                    ..Default::default()
                }),
                ..Default::default()
            });
        }
        let freed: Vec<u16> = victim_tags.iter().map(|t| victim_index(t)).collect();
        let spec = PointsSpec {
            delete_points: victim_tags.clone(),
            delete_groups: vec![victim.name_text()],
            add_groups: vec!["ZZ_NEW".into()],
            add_points: vec![NewPoint {
                tag: "ZZ_NEW_PT".into(),
                value_type: PointType::Float,
                comment: Some("new".into()),
                initial: None,
                range: None,
                group: Some("ZZ_NEW".into()),
                alarm: false,
                alarm_like: None,
            }],
            point_attributes: attributes,
            ..Default::default()
        };
        let out = out_root.join(format!("snet-rdb-crud-{n}"));
        let _ = fs::remove_dir_all(&out);
        let report = edit_points(&project, "Data01", &spec, Some(&out)).expect("edit");
        println!("{report:#?}");
        // The new point took the lowest free index: one of the freed ones or an older hole.
        let new_index = report.added_points[0].1;
        let mut free_before: Vec<u16> = (0..8192u16)
            .filter(|i| !base.records.iter().any(|r| r.index == *i) || freed.contains(i))
            .collect();
        free_before.sort_unstable();
        assert_eq!(new_index, free_before[0]);
        // The source is untouched.
        assert_eq!(fs::read(rdb.join("base.db")).unwrap(), before_bytes);

        // The copy is consistent: every file round-trips, checksums match, the catalogue parses.
        let out_rdb = out.join("Data01/rdb");
        for file in verify_rdb_roundtrip(&out_rdb).unwrap() {
            assert!(file.identical, "{} differs", file.name);
            assert!(
                matches!(file.crc, CrcState::Matches | CrcState::NotApplicable),
                "{}: {:?}",
                file.name,
                file.crc
            );
        }
        let after = parse_base_db(&plain(&out_rdb.join("base.db"))).unwrap();
        assert_eq!(
            after.records.len(),
            base.records.len() - victim_tags.len() + 1
        );
        assert!(after.records.windows(2).all(|w| w[0].index < w[1].index));
        let dgrp_after = DgrpDb::parse(&plain(&out_rdb.join("dgrp.db"))).unwrap();
        assert!(dgrp_after
            .groups
            .iter()
            .all(|g| g.id != victim.id || g.name_text() != victim.name_text()));
        let alarm_after = AlarmFile::parse(&plain(&out_rdb.join("alarm.db"))).unwrap();
        assert!(alarm_after
            .point_records()
            .all(|r| !freed.contains(&r.index) || r.index == new_index));
        assert!(alarm_after
            .point_records()
            .collect::<Vec<_>>()
            .windows(2)
            .all(|w| w[0].index < w[1].index));
        let catalogue = snet_protocol::parse_project_directory(&out, None).unwrap();
        assert_eq!(catalogue.points.len(), after.records.len());
    }
}
