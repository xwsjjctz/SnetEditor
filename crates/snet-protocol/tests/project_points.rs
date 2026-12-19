use snet_protocol::{
    crc32,
    project_points::{edit_points, GroupRename, NewPoint, PointChange, PointType, PointsSpec},
};
use std::{fs, path::PathBuf};

const GROUP_FIXED: usize = 160;

/// Points A (float, idx 0), B (int, idx 1), C (int, idx 3, switch alarm); groups
/// G1 (0x100: A, B) and G3 (0x102: C). Index 2 and group id 0x101 are free.
struct Fixture {
    root: PathBuf,
    source: PathBuf,
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn header(count: u32, version: u32) -> Vec<u8> {
    let mut h = vec![0u8; 72];
    h[4..8].copy_from_slice(&count.to_le_bytes());
    h[20..24].copy_from_slice(&version.to_le_bytes());
    h
}

fn group(id: u32, name: &[u8], members: &[u32]) -> Vec<u8> {
    let mut g = vec![0u8; GROUP_FIXED];
    g[0..4].copy_from_slice(&id.to_le_bytes());
    g[4..4 + name.len()].copy_from_slice(name);
    g[20..24].copy_from_slice(&(members.len() as u32).to_le_bytes());
    for m in members {
        g.extend_from_slice(&m.to_le_bytes());
    }
    g
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("snet-points-test-{}", uuid::Uuid::new_v4()));
        let source = root.join("source");
        let rdb = source.join("Data01/rdb");
        fs::create_dir_all(&rdb).unwrap();
        let mut cfg = vec![0; 512];
        cfg[28..32].copy_from_slice(b"Test");
        cfg[412..416].copy_from_slice(b"CS1\0");
        fs::write(source.join("ProjectCfg.cfg"), cfg).unwrap();

        let mut base = vec![0u8; 76];
        base[8..12].copy_from_slice(&3u32.to_le_bytes());
        base[4..8].copy_from_slice(&100u32.to_le_bytes());
        base[20..24].copy_from_slice(&200u32.to_le_bytes());
        for (idx, flags, tag) in [(0u16, 0x0120u16, "A"), (1, 0x0160, "B"), (3, 0x0160, "C")] {
            let mut rec = vec![0u8; 52];
            rec[0..2].copy_from_slice(&idx.to_le_bytes());
            rec[2..4].copy_from_slice(&flags.to_le_bytes());
            rec[8..8 + tag.len()].copy_from_slice(tag.as_bytes());
            rec[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
            base.extend(rec);
        }
        let mut curinfo = vec![0u8; 76 + 4 * 8192];
        curinfo[4..8].copy_from_slice(&200u32.to_le_bytes());
        let mut info = header(1, 1);
        let mut row = vec![0u8; 68];
        row[4..5].copy_from_slice(b"a");
        info.extend(row);
        let dev_v1 = header(0, 2);
        let dev = header(0, 1);
        let mut alarm = header(1, 1);
        let mut row = vec![0u8; 40];
        row[0..4].copy_from_slice(&3u32.to_le_bytes());
        row[4..8].copy_from_slice(&0x20u32.to_le_bytes());
        row[12..16].copy_from_slice(&50f32.to_le_bytes());
        alarm.extend(row);
        let mut dgrp = header(2, 0);
        dgrp[10..12].copy_from_slice(&7u16.to_le_bytes());
        dgrp.extend(group(0x100, b"G1", &[0, 1]));
        dgrp.extend(group(0x102, b"G3", &[3]));

        for (name, bytes, crc) in [
            ("base.db", &base, true),
            ("curinfo.db", &curinfo, false),
            ("info.db", &info, false),
            ("dev_v1.db", &dev_v1, true),
            ("dev.db", &dev, true),
            ("alarm.db", &alarm, true),
            ("dgrp.db", &dgrp, false),
        ] {
            fs::write(rdb.join(name), bytes).unwrap();
            if crc {
                fs::write(
                    rdb.join(name.replace(".db", "_c.db")),
                    crc32::ieee(bytes).to_le_bytes(),
                )
                .unwrap();
            }
        }
        Self { root, source }
    }
    fn rdb(&self, dir: &str, name: &str) -> Vec<u8> {
        fs::read(self.root.join(dir).join("Data01/rdb").join(name)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn new_point(tag: &str, value_type: PointType) -> NewPoint {
    NewPoint {
        tag: tag.into(),
        value_type,
        comment: None,
        initial: None,
        range: None,
        group: None,
        alarm: false,
        alarm_like: None,
    }
}

fn change(tag: &str) -> PointChange {
    PointChange {
        tag: tag.into(),
        rename: None,
        comment: None,
        initial: None,
        group: None,
    }
}

fn groups(dgrp: &[u8]) -> Vec<(u32, String, Vec<u32>)> {
    let mut p = 72;
    let mut out = Vec::new();
    for _ in 0..u32_at(dgrp, 4) {
        let n = u32_at(dgrp, p + 20) as usize;
        let name = String::from_utf8_lossy(&dgrp[p + 4..p + 20])
            .trim_end_matches('\0')
            .to_owned();
        let members = (0..n).map(|k| u32_at(dgrp, p + 160 + 4 * k)).collect();
        out.push((u32_at(dgrp, p), name, members));
        p += 160 + 4 * n;
    }
    assert_eq!(p, dgrp.len());
    out
}

#[test]
fn adds_a_group_and_points_like_the_database_tool() {
    let f = Fixture::new();
    let mut k = new_point("NEW_K", PointType::Float);
    k.comment = Some("配比K".into());
    k.initial = Some(2.6);
    k.range = Some([0.0, 5.0]);
    k.group = Some("G2".into());
    let mut alm = new_point("NEW_ALM", PointType::Int);
    alm.alarm_like = Some("C".into());
    alm.group = Some("G2".into());
    let spec = PointsSpec {
        add_groups: vec!["G2".into()],
        add_points: vec![k, alm],
        ..Default::default()
    };

    // Preview writes nothing.
    let preview = edit_points(&f.source, "Data01", &spec, None).unwrap();
    assert!(preview.output.is_none());
    assert!(!f.root.join("copy").exists());

    let report = edit_points(&f.source, "Data01", &spec, Some(&f.root.join("copy"))).unwrap();
    assert_eq!(report.added_groups, vec![("G2".into(), 0x101)]);
    // Lowest free packed indices: 2, then 4.
    assert_eq!(
        report.added_points,
        vec![("NEW_K".into(), 2), ("NEW_ALM".into(), 4)]
    );

    // base.db: sorted by index, count and both save counters bumped.
    let base = f.rdb("copy", "base.db");
    assert_eq!(u32_at(&base, 8), 5);
    assert_eq!((u32_at(&base, 4), u32_at(&base, 20)), (101, 201));
    let order: Vec<u16> = base[76..]
        .as_chunks::<52>()
        .0
        .iter()
        .map(|r| u16::from_le_bytes(r[0..2].try_into().unwrap()))
        .collect();
    assert_eq!(order, vec![0, 1, 2, 3, 4]);
    let k_rec = &base[76 + 2 * 52..76 + 3 * 52];
    assert_eq!(&k_rec[2..4], &0x0120u16.to_le_bytes());
    assert_eq!(&k_rec[4..8], &2.6f32.to_le_bytes());
    assert_eq!(&k_rec[8..14], b"NEW_K\0");
    assert_eq!(&k_rec[40..44], &u32::MAX.to_le_bytes());
    assert_eq!(
        fs::read(f.root.join("copy/Data01/rdb/base_c.db")).unwrap(),
        crc32::ieee(&base).to_le_bytes()
    );

    // curinfo.db holds the initial value at slot = index.
    let cur = f.rdb("copy", "curinfo.db");
    assert_eq!(&cur[76 + 8..76 + 12], &2.6f32.to_le_bytes());
    assert_eq!(u32_at(&cur, 4), 201);

    // info.db: description appended (GBK).
    let info = f.rdb("copy", "info.db");
    assert_eq!(u32_at(&info, 4), 2);
    assert_eq!(u32_at(&info, 72 + 68), 2);
    let (gbk, _, _) = encoding_rs::GBK.encode("配比K");
    assert_eq!(&info[72 + 68 + 4..72 + 68 + 4 + gbk.len()], &gbk[..]);

    // dev_v1.db / dev.db: one virtual conversion row for the ranged float.
    let v1 = f.rdb("copy", "dev_v1.db");
    assert_eq!(u32_at(&v1, 4), 1);
    let row = &v1[72..140];
    assert_eq!(u32_at(row, 0), 2);
    assert!(row[12..44].iter().all(|&b| b == 0xFF));
    assert_eq!(u32_at(row, 44), 1);
    assert_eq!(&row[52..56], &5f32.to_le_bytes());
    assert_eq!(&row[56..60], &0f32.to_le_bytes());
    assert_eq!(&row[60..64], &1f32.to_le_bytes());
    let legacy = f.rdb("copy", "dev.db");
    assert_eq!(&legacy[72 + 48..72 + 52], &5f32.to_le_bytes());
    assert_eq!(
        fs::read(f.root.join("copy/Data01/rdb/dev_v1_c.db")).unwrap(),
        crc32::ieee(&v1).to_le_bytes()
    );

    // alarm.db: C's record copied with the new index.
    let alarm = f.rdb("copy", "alarm.db");
    assert_eq!(u32_at(&alarm, 4), 2);
    assert_eq!(u32_at(&alarm, 72 + 40), 4);
    assert_eq!(&alarm[72 + 40 + 4..72 + 80], &alarm[72 + 4..72 + 40]);

    // dgrp.db: G2 sorted between G1 and G3, holding both new points; counter bumped.
    let dgrp = f.rdb("copy", "dgrp.db");
    assert_eq!(u16::from_le_bytes(dgrp[10..12].try_into().unwrap()), 8);
    assert_eq!(
        groups(&dgrp),
        vec![
            (0x100, "G1".into(), vec![0, 1]),
            (0x101, "G2".into(), vec![2, 4]),
            (0x102, "G3".into(), vec![3]),
        ]
    );

    // The catalogue parser reads the copy.
    let parsed = snet_protocol::parse_project_directory(f.root.join("copy"), None).unwrap();
    let k = parsed.points.iter().find(|p| p.tag == "NEW_K").unwrap();
    assert_eq!(k.packed_index, 2);
    assert_eq!(k.comment.as_deref(), Some("配比K"));
    assert_eq!(
        (k.engineering_low, k.engineering_high),
        (Some(0.0), Some(5.0))
    );
}

#[test]
fn changes_existing_points_and_groups() {
    let f = Fixture::new();
    let mut a = change("A");
    a.comment = Some("aa".into());
    let mut b = change("B");
    b.comment = Some("bb".into());
    b.initial = Some(1.0);
    b.group = Some("G9".into());
    let mut c = change("C");
    c.rename = Some("C2".into());
    let spec = PointsSpec {
        rename_groups: vec![GroupRename {
            from: "G3".into(),
            to: "G9".into(),
        }],
        set_points: vec![a, b, c],
        ..Default::default()
    };
    let report = edit_points(&f.source, "Data01", &spec, Some(&f.root.join("copy"))).unwrap();
    assert_eq!(report.changed_points.len(), 3);
    assert_eq!(report.warnings.len(), 1, "rename warns about pictures");

    let info = f.rdb("copy", "info.db");
    assert_eq!(u32_at(&info, 4), 2);
    assert_eq!(&info[72 + 4..72 + 7], b"aa\0", "A's row edited in place");
    assert_eq!(u32_at(&info, 72 + 68), 1, "B's row appended");
    let base = f.rdb("copy", "base.db");
    assert_eq!(&base[76 + 52 + 4..76 + 52 + 8], &1i32.to_le_bytes());
    assert_eq!(&base[76 + 104 + 8..76 + 104 + 11], b"C2\0");
    assert_eq!(
        &f.rdb("copy", "curinfo.db")[76 + 4..76 + 8],
        &1i32.to_le_bytes()
    );
    assert_eq!(
        groups(&f.rdb("copy", "dgrp.db")),
        vec![
            (0x100, "G1".into(), vec![0]),
            (0x102, "G9".into(), vec![3, 1])
        ]
    );
    // Files nothing touched stay identical.
    assert_eq!(f.rdb("copy", "dev.db"), f.rdb("source", "dev.db"));
    assert_eq!(f.rdb("copy", "alarm.db"), f.rdb("source", "alarm.db"));
}

#[test]
fn refuses_invalid_requests() {
    let f = Fixture::new();
    let reject = |spec: PointsSpec, why: &str| {
        let err = edit_points(&f.source, "Data01", &spec, None).unwrap_err();
        assert!(
            err.to_string().contains(why),
            "expected {why:?}, got {err:#}"
        );
    };
    let one = |p: NewPoint| PointsSpec {
        add_points: vec![p],
        ..Default::default()
    };
    reject(one(new_point("a", PointType::Int)), "already exists");
    reject(one(new_point("1X", PointType::Int)), "ASCII letters");
    let mut p = new_point("X", PointType::Int);
    p.group = Some("NOPE".into());
    reject(one(p), "unknown group");
    let mut p = new_point("X", PointType::Float);
    p.alarm = true;
    reject(one(p), "switch alarm");
    let mut p = new_point("X", PointType::Int);
    p.range = Some([0.0, 1.0]);
    reject(one(p), "only float points");
    let mut p = new_point("X", PointType::Int);
    p.initial = Some(0.5);
    reject(one(p), "whole initial value");
    reject(
        PointsSpec {
            add_groups: vec!["g1".into()],
            ..Default::default()
        },
        "already exists",
    );
    reject(PointsSpec::default(), "changes nothing");
    // A broken checksum is refused.
    fs::write(f.source.join("Data01/rdb/alarm_c.db"), [0u8; 4]).unwrap();
    let mut p = new_point("X", PointType::Int);
    p.alarm = true;
    reject(one(p), "checksum");
}

// ---------------------------------------------------------------------------------------
// Delete points / groups and the point attributes (not yet verified against a vendor save)
// ---------------------------------------------------------------------------------------

use snet_protocol::{
    alarm_config::{AlarmEdit, LevelEdit, LimitEdit},
    project::UnitCatalog,
    project_points::{edit_points_with_units, PointAttributes, UnitSpec},
    project_range::ConversionEdit,
    rdb_files::{parse_base_db, parse_dev_db, parse_dev_v1_db, AlarmFile, CurInfoDb},
};

fn attrs(tag: &str) -> PointAttributes {
    PointAttributes {
        tag: tag.into(),
        ..Default::default()
    }
}

fn attr_spec(attr: PointAttributes) -> PointsSpec {
    PointsSpec {
        point_attributes: vec![attr],
        ..Default::default()
    }
}

#[test]
fn deletes_points_like_the_tools_item_clear() {
    let f = Fixture::new();
    // Give B and C values in curinfo so the clearing is visible.
    let mut cur = fs::read(f.source.join("Data01/rdb/curinfo.db")).unwrap();
    cur[76 + 4..76 + 8].copy_from_slice(&7i32.to_le_bytes());
    cur[76 + 12..76 + 16].copy_from_slice(&9i32.to_le_bytes());
    fs::write(f.source.join("Data01/rdb/curinfo.db"), cur).unwrap();
    let spec = PointsSpec {
        delete_points: vec!["b".into(), "C".into()],
        ..Default::default()
    };
    let report = edit_points(&f.source, "Data01", &spec, Some(&f.root.join("copy"))).unwrap();
    assert_eq!(
        report.deleted_points,
        vec![("B".into(), 1), ("C".into(), 3)]
    );
    assert_eq!(report.unverified_operations, vec!["delete_points"]);
    assert!(report
        .warnings
        .iter()
        .any(|w| w.contains("NOT YET VERIFIED")));

    let base_bytes = f.rdb("copy", "base.db");
    let base = parse_base_db(&base_bytes).unwrap();
    assert_eq!(base.records.len(), 1);
    assert_eq!(base.records[0].tag_text(), "A");
    // Counters: VS and OptVS +2 (one per deleted point), group version +2.
    assert_eq!(
        (u32_at(&base_bytes, 4), u32_at(&base_bytes, 20)),
        (102, 202)
    );
    let cur = CurInfoDb::parse(&f.rdb("copy", "curinfo.db")).unwrap();
    assert_eq!(cur.slots[1], [0; 4], "the freed slot's value is cleared");
    assert_eq!(cur.slots[3], [0; 4]);
    assert_eq!(
        u32::from_le_bytes(cur.header[4..8].try_into().unwrap()),
        202
    );
    // C's alarm record goes with it; the checksum follows.
    let alarm_bytes = f.rdb("copy", "alarm.db");
    assert_eq!(AlarmFile::parse(&alarm_bytes).unwrap().records.len(), 0);
    assert_eq!(
        fs::read(f.root.join("copy/Data01/rdb/alarm_c.db")).unwrap(),
        crc32::ieee(&alarm_bytes).to_le_bytes()
    );
    // The points leave their groups; the groups stay.
    let dgrp = f.rdb("copy", "dgrp.db");
    assert_eq!(u16::from_le_bytes(dgrp[10..12].try_into().unwrap()), 9);
    assert_eq!(
        groups(&dgrp),
        vec![(0x100, "G1".into(), vec![0]), (0x102, "G3".into(), vec![])]
    );
    // The catalogue still parses.
    let parsed = snet_protocol::parse_project_directory(f.root.join("copy"), None).unwrap();
    assert_eq!(parsed.points.len(), 1);
}

#[test]
fn freed_indices_and_group_ids_are_reused_lowest_first() {
    let f = Fixture::new();
    let mut again = new_point("NEW1", PointType::Float);
    again.group = Some("G1".into());
    let spec = PointsSpec {
        delete_points: vec!["A".into(), "B".into()],
        delete_groups: vec!["G1".into()],
        add_groups: vec!["G0".into()],
        add_points: vec![again, new_point("NEW2", PointType::Int)],
        ..Default::default()
    };
    // NEW1 joins G1, which is deleted last: the tool would refuse, so do we.
    let err = edit_points(&f.source, "Data01", &spec, None).unwrap_err();
    assert!(err.to_string().contains("still holds 1 points"), "{err:#}");

    let mut spec = spec;
    spec.add_points[0].group = Some("G0".into());
    let report = edit_points(&f.source, "Data01", &spec, Some(&f.root.join("copy"))).unwrap();
    // Indices 0 and 1 were freed: the new points take them (2 is free too, but is not the lowest).
    assert_eq!(
        report.added_points,
        vec![("NEW1".into(), 0), ("NEW2".into(), 1)]
    );
    assert_eq!(report.deleted_groups, vec![("G1".into(), 0x100)]);
    // G1 still existed while G0 was added, so G0 took the free id 0x101.
    assert_eq!(report.added_groups, vec![("G0".into(), 0x101)]);
    assert_eq!(
        groups(&f.rdb("copy", "dgrp.db")),
        vec![(0x101, "G0".into(), vec![0]), (0x102, "G3".into(), vec![3])]
    );
}

#[test]
fn deleting_things_that_do_not_work_is_refused() {
    let f = Fixture::new();
    let reject = |spec: PointsSpec, why: &str| {
        let err = edit_points(&f.source, "Data01", &spec, None).unwrap_err();
        assert!(
            err.to_string().contains(why),
            "expected {why:?}, got {err:#}"
        );
    };
    reject(
        PointsSpec {
            delete_groups: vec!["G1".into()],
            ..Default::default()
        },
        "still holds 2 points",
    );
    reject(
        PointsSpec {
            delete_groups: vec!["NOPE".into()],
            ..Default::default()
        },
        "unknown group",
    );
    reject(
        PointsSpec {
            delete_points: vec!["NOPE".into()],
            ..Default::default()
        },
        "unknown point",
    );
    reject(
        PointsSpec {
            delete_points: vec!["A".into(), "a".into()],
            ..Default::default()
        },
        "listed twice",
    );
    // A deleted point cannot be edited afterwards.
    let mut a = attrs("A");
    a.retain = Some(false);
    reject(
        PointsSpec {
            delete_points: vec!["A".into()],
            point_attributes: vec![a],
            ..Default::default()
        },
        "unknown point",
    );
}

#[test]
fn point_attributes_write_unit_retain_feature() {
    let f = Fixture::new();
    let units = UnitCatalog::parse_ini(b"2049=degC\n16384=m3/h\n").unwrap();
    let mut a = attrs("A");
    a.unit = Some(UnitSpec::Name("m3/h".into()));
    a.retain = Some(false);
    a.feature = Some("AB12 3???".into());
    let mut b = attrs("B");
    b.unit = Some(UnitSpec::Id(2049));
    let spec = PointsSpec {
        point_attributes: vec![a, b],
        ..Default::default()
    };
    let report = edit_points_with_units(
        &f.source,
        "Data01",
        &spec,
        Some(&f.root.join("copy")),
        Some(&units),
    )
    .unwrap();
    assert_eq!(
        report.attribute_changes.len(),
        2,
        "{:?}",
        report.attribute_changes
    );
    assert!(report
        .unverified_operations
        .contains(&"point_attributes.feature"));
    let base = parse_base_db(&f.rdb("copy", "base.db")).unwrap();
    let a = &base.records[0];
    assert_eq!(a.unit_id(), Some(16384));
    assert_eq!(
        a.flags, 0x0100,
        "retain bit cleared, type and category kept"
    );
    assert_eq!(a.feature_text(), "AB12 3???");
    assert_eq!(&a.feature[..], &[10, 11, 1, 2, 3, 0xFF, 0xFF, 0xFF]);
    assert_eq!(base.records[1].unit_id(), Some(2049));
    // Unit by name needs the table; an id the table does not know is refused.
    let mut by_name = attrs("A");
    by_name.unit = Some(UnitSpec::Name("m3/h".into()));
    assert!(edit_points(&f.source, "Data01", &attr_spec(by_name), None).is_err());
    let mut unknown = attrs("A");
    unknown.unit = Some(UnitSpec::Id(5));
    assert!(
        edit_points_with_units(&f.source, "Data01", &attr_spec(unknown), None, Some(&units))
            .is_err()
    );
    // Clearing.
    let mut clear = attrs("A");
    clear.clear_unit = true;
    let mut set = attrs("A");
    set.unit = Some(UnitSpec::Id(7));
    edit_points(
        &f.source,
        "Data01",
        &attr_spec(set),
        Some(&f.root.join("with")),
    )
    .unwrap();
    edit_points(
        &f.root.join("with"),
        "Data01",
        &attr_spec(clear),
        Some(&f.root.join("copy2")),
    )
    .unwrap();
    assert_eq!(
        parse_base_db(&f.rdb("copy2", "base.db")).unwrap().records[0].unit_id(),
        None
    );
}

#[test]
fn analog_alarm_settings_land_in_alarm_db_in_index_order() {
    let f = Fixture::new();
    // A (float, index 0) gets an alarm; C (int, index 3) already has one, so A's record sorts before it.
    let mut a = attrs("A");
    a.alarm = Some(AlarmEdit {
        level: Some(LevelEdit::Name("severe".into())),
        high_high: Some(LimitEdit::Value(95.0)),
        high: Some(LimitEdit::Value(85.0)),
        low: Some(LimitEdit::Value(15.0)),
        low_low: Some(LimitEdit::Value(5.0)),
        deadband: Some(2.0),
        ..Default::default()
    });
    let mut c = attrs("C");
    c.alarm = Some(AlarmEdit {
        switch: Some("off".into()),
        ..Default::default()
    });
    let spec = PointsSpec {
        point_attributes: vec![a, c],
        ..Default::default()
    };
    edit_points(&f.source, "Data01", &spec, Some(&f.root.join("copy"))).unwrap();
    let alarm_bytes = f.rdb("copy", "alarm.db");
    let alarm = AlarmFile::parse(&alarm_bytes).unwrap();
    let rows: Vec<_> = alarm.point_records().collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].index, 0);
    assert_eq!((rows[0].mask, rows[0].level_word), (0x1E, 2));
    assert_eq!(
        (
            rows[0].high_high,
            rows[0].high,
            rows[0].low,
            rows[0].low_low,
            rows[0].deadband
        ),
        (95.0, 85.0, 15.0, 5.0, 2.0)
    );
    assert_eq!(rows[1].index, 3);
    assert_eq!(rows[1].mask, 0x40, "C's switch type changed to 数关");
    assert_eq!(rows[1].high_high, 50.0, "C's other numbers stay");
    assert_eq!(
        fs::read(f.root.join("copy/Data01/rdb/alarm_c.db")).unwrap(),
        crc32::ieee(&alarm_bytes).to_le_bytes()
    );
    // Turning it off again removes the record; a float point cannot take a switch type.
    let mut off = attrs("C");
    off.alarm = Some(AlarmEdit {
        enabled: false,
        ..Default::default()
    });
    edit_points(
        &f.source,
        "Data01",
        &attr_spec(off),
        Some(&f.root.join("copy2")),
    )
    .unwrap();
    assert_eq!(
        AlarmFile::parse(&f.rdb("copy2", "alarm.db"))
            .unwrap()
            .records
            .len(),
        0
    );
    let mut bad = attrs("A");
    bad.alarm = Some(AlarmEdit {
        switch: Some("on".into()),
        ..Default::default()
    });
    assert!(edit_points(&f.source, "Data01", &attr_spec(bad), None).is_err());
}

#[test]
fn a_new_point_takes_alarm_and_conversion_in_the_same_spec() {
    let f = Fixture::new();
    let mut tt = attrs("TT");
    tt.alarm = Some(AlarmEdit {
        high: Some(LimitEdit::Value(80.0)),
        ..Default::default()
    });
    tt.conversion = Some(ConversionEdit {
        low: Some(0.0),
        high: Some(100.0),
        reverse: Some(true),
        ..Default::default()
    });
    let spec = PointsSpec {
        add_points: vec![new_point("TT", PointType::Float)],
        point_attributes: vec![tt],
        ..Default::default()
    };
    let report = edit_points(&f.source, "Data01", &spec, Some(&f.root.join("copy"))).unwrap();
    assert_eq!(report.added_points, vec![("TT".into(), 2)]);
    let v1 = parse_dev_v1_db(&f.rdb("copy", "dev_v1.db")).unwrap();
    assert_eq!(v1.records.len(), 1);
    let c = v1.records[0].conversion().unwrap();
    assert_eq!((c.low, c.high, c.k1, c.k2), (0.0, 100.0, -1.0, 100.0));
    assert!(report.warnings.iter().any(|w| w.contains("K2 rule")));
    let legacy = parse_dev_db(&f.rdb("copy", "dev.db")).unwrap();
    assert_eq!(legacy.records[0].conversion(), Some(c));
    let alarm = AlarmFile::parse(&f.rdb("copy", "alarm.db")).unwrap();
    let tt = alarm.point_records().find(|r| r.index == 2).unwrap();
    assert_eq!(tt.mask, 0x08);
    // The checksums follow all four edited files.
    for name in ["dev_v1", "dev", "alarm", "base"] {
        assert_eq!(
            fs::read(f.root.join(format!("copy/Data01/rdb/{name}_c.db"))).unwrap(),
            crc32::ieee(&f.rdb("copy", &format!("{name}.db"))).to_le_bytes(),
            "{name}"
        );
    }
}

#[test]
fn conversion_can_be_edited_and_switched_off() {
    let f = Fixture::new();
    let mut on = attrs("A");
    on.conversion = Some(ConversionEdit {
        low: Some(0.0),
        high: Some(100.0),
        ..Default::default()
    });
    edit_points(
        &f.source,
        "Data01",
        &attr_spec(on),
        Some(&f.root.join("step1")),
    )
    .unwrap();
    // Second step on the copy: change the range and K2.
    let mut edit = attrs("A");
    edit.conversion = Some(ConversionEdit {
        high: Some(50.0),
        k2: Some(2.0),
        ..Default::default()
    });
    edit_points(
        &f.root.join("step1"),
        "Data01",
        &attr_spec(edit),
        Some(&f.root.join("step2")),
    )
    .unwrap();
    let v1 = parse_dev_v1_db(&f.rdb("step2", "dev_v1.db")).unwrap();
    let c = v1.records[0].conversion().unwrap();
    assert_eq!((c.low, c.high, c.k1, c.k2), (0.0, 50.0, 1.0, 2.0));
    let mut off = attrs("A");
    off.conversion = Some(ConversionEdit {
        enabled: Some(false),
        ..Default::default()
    });
    edit_points(
        &f.root.join("step2"),
        "Data01",
        &attr_spec(off),
        Some(&f.root.join("step3")),
    )
    .unwrap();
    // A virtual point with the conversion off has no link record at all.
    assert_eq!(
        parse_dev_v1_db(&f.rdb("step3", "dev_v1.db"))
            .unwrap()
            .records
            .len(),
        0
    );
    assert_eq!(
        parse_dev_db(&f.rdb("step3", "dev.db"))
            .unwrap()
            .records
            .len(),
        0
    );
    // Integer points take no conversion; low >= high is refused.
    let mut int = attrs("B");
    int.conversion = Some(ConversionEdit {
        low: Some(0.0),
        high: Some(1.0),
        ..Default::default()
    });
    assert!(edit_points(&f.source, "Data01", &attr_spec(int), None).is_err());
    let mut bad = attrs("A");
    bad.conversion = Some(ConversionEdit {
        low: Some(5.0),
        high: Some(5.0),
        ..Default::default()
    });
    assert!(edit_points(&f.source, "Data01", &attr_spec(bad), None).is_err());
}

#[test]
fn the_spec_json_accepts_the_new_operations() {
    let spec: PointsSpec = serde_json::from_str(
        r#"{
            "delete_points": ["X1"],
            "delete_groups": ["OLD"],
            "point_attributes": [
                {"tag": "T1", "unit": "TT", "retain": true, "feature": "0000 0000",
                 "alarm": {"level": "较重", "high": 80, "low": false},
                 "conversion": {"low": 0, "high": 150, "reverse": true}},
                {"tag": "T2", "unit": 2049, "alarm": {"enabled": false}}
            ]
        }"#,
    )
    .unwrap();
    assert_eq!(spec.point_attributes.len(), 2);
    assert_eq!(spec.point_attributes[1].unit, Some(UnitSpec::Id(2049)));
    assert!(
        serde_json::from_str::<PointsSpec>(r#"{"point_attributes":[{"tag":"T","bogus":1}]}"#)
            .is_err()
    );
}
