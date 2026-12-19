use snet_protocol::{
    crc32,
    project_range::{set_point_ranges, RangeEdit},
};
use std::{fs, path::PathBuf};

/// Two points: SCALED (conversion on, 0~15000) and RAW (conversion off).
struct Fixture {
    root: PathBuf,
    source: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("snet-range-test-{}", uuid::Uuid::new_v4()));
        let source = root.join("source");
        let rdb = source.join("Data01/rdb");
        fs::create_dir_all(&rdb).unwrap();
        let mut cfg = vec![0; 512];
        cfg[28..32].copy_from_slice(b"Test");
        cfg[412..416].copy_from_slice(b"CS1\0");
        fs::write(source.join("ProjectCfg.cfg"), cfg).unwrap();
        let mut base = vec![0; 76];
        base[8..12].copy_from_slice(&2u32.to_le_bytes());
        for (i, name) in [&b"SCALED"[..], &b"RAW"[..]].iter().enumerate() {
            let mut rec = vec![0; 52];
            rec[..4].copy_from_slice(&(i as u32).to_le_bytes());
            rec[8..8 + name.len()].copy_from_slice(name);
            base.extend(rec);
        }
        fs::write(rdb.join("base.db"), base).unwrap();
        // (name, record size, version, high offset, low offset)
        for (name, size, version, high, low) in [
            ("dev_v1.db", 68usize, 2u32, 0x34usize, 0x38usize),
            ("dev.db", 64, 1, 0x30, 0x34),
        ] {
            let mut bytes = vec![0; 72];
            bytes[4..8].copy_from_slice(&2u32.to_le_bytes());
            bytes[20..24].copy_from_slice(&version.to_le_bytes());
            for i in 0..2u16 {
                let mut rec = vec![0u8; size];
                rec[..2].copy_from_slice(&i.to_le_bytes());
                if i == 0 {
                    rec[0x2C..0x30].copy_from_slice(&1u32.to_le_bytes());
                    rec[high..high + 4].copy_from_slice(&15000f32.to_le_bytes());
                    rec[low..low + 4].copy_from_slice(&0f32.to_le_bytes());
                }
                // A neighbouring conversion word that must survive untouched.
                let neighbour = if size == 68 { 0x3C } else { 0x38 };
                rec[neighbour..neighbour + 4].copy_from_slice(&1f32.to_le_bytes());
                bytes.extend(rec);
            }
            fs::write(
                rdb.join(name.replace(".db", "_c.db")),
                crc32::ieee(&bytes).to_le_bytes(),
            )
            .unwrap();
            fs::write(rdb.join(name), bytes).unwrap();
        }
        fs::write(source.join("untouched.txt"), b"preserve me").unwrap();
        Self { root, source }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn edit(text: &str) -> RangeEdit {
    text.parse().unwrap()
}

fn diff_offsets(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.iter()
        .zip(b)
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect()
}

#[test]
fn writes_only_high_low_and_checksums_to_a_new_copy() {
    let f = Fixture::new();
    let v1_before = fs::read(f.source.join("Data01/rdb/dev_v1.db")).unwrap();
    let legacy_before = fs::read(f.source.join("Data01/rdb/dev.db")).unwrap();
    let dest = f.root.join("copy");
    let report =
        set_point_ranges(&f.source, "Data01", &[edit("SCALED:0:15")], Some(&dest)).unwrap();
    assert_eq!(report.changed_points, 1);
    assert_eq!(report.written_files.len(), 4);
    let change = &report.changes[0];
    assert_eq!((change.before_low, change.before_high), (0.0, 15000.0));
    assert_eq!((change.after_low, change.after_high), (0.0, 15.0));
    assert!(!change.legacy_differed);

    // Source untouched.
    assert_eq!(
        fs::read(f.source.join("Data01/rdb/dev_v1.db")).unwrap(),
        v1_before
    );

    // dev_v1.db: only the high float (record 0 at 72, +0x34) changes; low is already 0.
    let v1_after = fs::read(dest.join("Data01/rdb/dev_v1.db")).unwrap();
    let changed = diff_offsets(&v1_before, &v1_after);
    assert!(!changed.is_empty());
    assert!(
        changed.iter().all(|&i| (72 + 0x34..72 + 0x38).contains(&i)),
        "{changed:?}"
    );
    assert_eq!(
        f32::from_le_bytes(v1_after[72 + 0x34..72 + 0x38].try_into().unwrap()),
        15.0
    );
    assert_eq!(
        fs::read(dest.join("Data01/rdb/dev_v1_c.db")).unwrap(),
        crc32::ieee(&v1_after).to_le_bytes()
    );

    // Legacy dev.db kept in step at its own offset (+0x30).
    let legacy_after = fs::read(dest.join("Data01/rdb/dev.db")).unwrap();
    let changed = diff_offsets(&legacy_before, &legacy_after);
    assert!(
        changed.iter().all(|&i| (72 + 0x30..72 + 0x34).contains(&i)),
        "{changed:?}"
    );
    assert_eq!(
        fs::read(dest.join("Data01/rdb/dev_c.db")).unwrap(),
        crc32::ieee(&legacy_after).to_le_bytes()
    );
    assert_eq!(
        fs::read(dest.join("untouched.txt")).unwrap(),
        b"preserve me"
    );

    // The catalogue parser sees the new range.
    let parsed = snet_protocol::parse_project_directory(&dest, None).unwrap();
    let scaled = parsed.points.iter().find(|p| p.tag == "SCALED").unwrap();
    assert_eq!(
        (scaled.engineering_low, scaled.engineering_high),
        (Some(0.0), Some(15.0))
    );
}

#[test]
fn preview_writes_nothing() {
    let f = Fixture::new();
    let report = set_point_ranges(&f.source, "Data01", &[edit("SCALED:0:15")], None).unwrap();
    assert!(report.output.is_none());
    assert_eq!(report.changed_points, 1);
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
}

#[test]
fn unchanged_range_writes_no_files() {
    let f = Fixture::new();
    let report = set_point_ranges(&f.source, "Data01", &[edit("SCALED:0:15000")], None).unwrap();
    assert_eq!(report.changed_points, 0);
    assert!(report.written_files.is_empty());
}

#[test]
fn rejects_disabled_conversion_unknown_tags_and_bad_ranges() {
    let f = Fixture::new();
    let disabled = set_point_ranges(&f.source, "Data01", &[edit("RAW:0:10")], None).unwrap_err();
    assert!(
        disabled.to_string().contains("conversion is not enabled"),
        "{disabled}"
    );
    let unknown = set_point_ranges(&f.source, "Data01", &[edit("NOPE:0:10")], None).unwrap_err();
    assert!(unknown.to_string().contains("unknown tag"), "{unknown}");
    let inverted = set_point_ranges(&f.source, "Data01", &[edit("SCALED:15:0")], None).unwrap_err();
    assert!(inverted.to_string().contains("LOW < HIGH"), "{inverted}");
    let duplicate = set_point_ranges(
        &f.source,
        "Data01",
        &[edit("SCALED:0:15"), edit("SCALED:0:20")],
        None,
    )
    .unwrap_err();
    assert!(
        duplicate.to_string().contains("duplicate tag"),
        "{duplicate}"
    );
}

#[test]
fn refuses_when_existing_checksum_is_wrong() {
    let f = Fixture::new();
    fs::write(f.source.join("Data01/rdb/dev_v1_c.db"), [0u8; 4]).unwrap();
    let err = set_point_ranges(
        &f.source,
        "Data01",
        &[edit("SCALED:0:15")],
        Some(&f.root.join("copy")),
    )
    .unwrap_err();
    assert!(err.to_string().contains("checksum does not match"), "{err}");
    assert!(!f.root.join("copy").exists());
}
