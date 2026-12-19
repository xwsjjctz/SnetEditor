use snet_protocol::{
    blackbox::{decode_project_file, reencode_project_file},
    crc32,
    project_mapping::{remap_project, IoMapping},
};
use std::{fs, path::PathBuf};

struct Fixture {
    root: PathBuf,
    source: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("pep-mapping-test-{}", uuid::Uuid::new_v4()));
        let source = root.join("source");
        let rdb = source.join("Data01/rdb");
        fs::create_dir_all(&rdb).unwrap();
        let mut cfg = vec![0; 512];
        cfg[28..32].copy_from_slice(b"Test");
        cfg[412..416].copy_from_slice(b"CS2\0");
        fs::write(source.join("ProjectCfg.cfg"), cfg).unwrap();
        let mut base = vec![0; 76];
        base[8..12].copy_from_slice(&2u32.to_le_bytes());
        for (i, name) in [b"TAG_A", b"TAG_B"].iter().enumerate() {
            let mut rec = vec![0; 52];
            rec[..4].copy_from_slice(&(i as u32).to_le_bytes());
            rec[8..13].copy_from_slice(*name);
            base.extend(rec);
        }
        fs::write(rdb.join("base.db"), base).unwrap();
        for (name, size, v1) in [("dev.db", 64, false), ("dev_v1.db", 68, true)] {
            let mut bytes = vec![0; 72];
            bytes[4..8].copy_from_slice(&2u32.to_le_bytes());
            bytes[20..24].copy_from_slice(&(if v1 { 2u32 } else { 1u32 }).to_le_bytes());
            for i in 0..2u16 {
                let mut rec = vec![0x77; size];
                rec[..2].copy_from_slice(&i.to_le_bytes());
                rec[2..4].copy_from_slice(&1u16.to_le_bytes());
                rec[4..12].fill(0);
                if v1 {
                    rec[12..16].copy_from_slice(&[i as u8, 0, 0, 0xc0]);
                    rec[16..48].fill(0xff);
                } else {
                    rec[14] = i as u8;
                    rec[15] = 0;
                }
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
    fn rows(&self) -> Vec<IoMapping> {
        vec![
            IoMapping {
                tag: "TAG_A".into(),
                station: 1,
                module: 0,
                channel: 1,
                module_channels: None,
                expected_register: Some("S01M00T00.AV".into()),
            },
            IoMapping {
                tag: "TAG_B".into(),
                station: 1,
                module: 0,
                channel: 0,
                module_channels: None,
                expected_register: None,
            },
        ]
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn documented_mappings_preview_the_same_swap() {
    let f = Fixture::new();
    let doc = include_str!("../../../docs/io-remap.md");
    for ext in ["csv", "json"] {
        let (_, block) = doc.split_once(&format!("```{ext}")).unwrap();
        let (example, _) = block.split_once("```").unwrap();
        let path = f.root.join(format!("mapping.{ext}"));
        fs::write(&path, example.trim()).unwrap();
        let rows = snet_protocol::project_mapping::read_mapping_file(&path).unwrap();
        let report = remap_project(&f.source, "Data01", &rows, None).unwrap();
        assert!(report.output.is_none());
        assert_eq!(report.changed_points, 2);
        assert_eq!(report.changes[0].after, "S01M00T01.AV");
        assert_eq!(report.changes[1].after, "S01M00T00.AV");
    }
}

#[test]
fn swap_writes_only_validated_bytes_and_checksums_to_new_copy() {
    let f = Fixture::new();
    let before = fs::read(f.source.join("Data01/rdb/dev_v1.db")).unwrap();
    let dest = f.root.join("copy");
    let report = remap_project(&f.source, "Data01", &f.rows(), Some(&dest)).unwrap();
    assert_eq!(report.changed_points, 2);
    assert_eq!(report.written_files.len(), 4);
    assert_eq!(
        fs::read(f.source.join("Data01/rdb/dev_v1.db")).unwrap(),
        before
    );
    let after = fs::read(dest.join("Data01/rdb/dev_v1.db")).unwrap();
    let diffs: Vec<_> = before
        .iter()
        .zip(&after)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(diffs, vec![84, 152]);
    assert_eq!(
        fs::read(dest.join("Data01/rdb/dev_v1_c.db")).unwrap(),
        crc32::ieee(&after).to_le_bytes()
    );
    assert_eq!(
        fs::read(dest.join("untouched.txt")).unwrap(),
        b"preserve me"
    );
    let parsed = snet_protocol::parse_project_directory(&dest, None).unwrap();
    assert_eq!(parsed.points[0].channel, Some(1));
    assert_eq!(parsed.points[1].channel, Some(0));
}

#[test]
fn preview_has_no_output_and_does_not_change_source() {
    let f = Fixture::new();
    let before = fs::read(f.source.join("Data01/rdb/dev.db")).unwrap();
    let report = remap_project(&f.source, "Data01", &f.rows(), None).unwrap();
    assert!(report.output.is_none());
    assert_eq!(
        fs::read(f.source.join("Data01/rdb/dev.db")).unwrap(),
        before
    );
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
}

#[test]
fn writes_vendor_station_zero_based_golden_addresses() {
    let f = Fixture::new();
    let dest = f.root.join("golden-copy");
    remap_project(&f.source, "Data01", &f.rows(), Some(&dest)).unwrap();
    let raw = fs::read(dest.join("Data01/rdb/dev_v1.db")).unwrap();
    // Independent golden values from the vendor's point-name formatter:
    // C0000001 -> S01M00T01.AV; C0000000 -> S01M00T00.AV.
    assert_eq!(&raw[84..88], &0xc0000001u32.to_le_bytes());
    assert_eq!(&raw[152..156], &0xc0000000u32.to_le_bytes());
}

#[test]
fn reports_next_station_instead_of_aliasing_it_to_current_station() {
    let f = Fixture::new();
    let path = f.source.join("Data01/rdb/dev_v1.db");
    let mut bytes = fs::read(&path).unwrap();
    bytes[86] = 1;
    fs::write(&path, &bytes).unwrap();
    fs::write(
        f.source.join("Data01/rdb/dev_v1_c.db"),
        crc32::ieee(&bytes).to_le_bytes(),
    )
    .unwrap();
    let mut rows = f.rows();
    rows[0].expected_register = Some("S02M00T00.AV".into());
    let report = remap_project(&f.source, "Data01", &rows, None).unwrap();
    assert_eq!(report.changes[0].before.as_deref(), Some("S02M00T00.AV"));
    rows[0].expected_register = Some("S01M00T00.AV".into());
    assert!(remap_project(&f.source, "Data01", &rows, None).is_err());
}

#[test]
fn rejects_bad_rows_before_creating_output() {
    let f = Fixture::new();
    let dest = f.root.join("copy");
    let check = |rows: &[IoMapping]| {
        assert!(remap_project(&f.source, "Data01", rows, Some(&dest)).is_err());
        assert!(!dest.exists());
    };
    check(&[]);
    let mut rows = f.rows();
    rows[0].tag = "MISSING".into();
    check(&rows);
    let mut rows = f.rows();
    rows[0].station = 2;
    check(&rows);
    let mut rows = f.rows();
    rows[0].module = 63;
    check(&rows);
    let mut rows = f.rows();
    rows[0].channel = 32;
    check(&rows);
    let mut rows = f.rows();
    rows[0].expected_register = Some("wrong".into());
    check(&rows);
    let mut rows = f.rows();
    rows[1].tag = rows[0].tag.clone();
    check(&rows);
    let mut rows = f.rows();
    rows[1].channel = rows[0].channel;
    check(&rows);
    check(&f.rows()[..1]); // Occupied by TAG_B outside the batch.
}

#[test]
fn rejects_overwrite_nested_output_and_corrupt_checksum() {
    let f = Fixture::new();
    assert!(remap_project(&f.source, "Data01", &f.rows(), Some(&f.source)).is_err());
    assert!(remap_project(
        &f.source,
        "Data01",
        &f.rows(),
        Some(&f.source.join("nested"))
    )
    .is_err());
    assert!(remap_project(&f.source, "../Data01", &f.rows(), None).is_err());
    fs::write(f.source.join("Data01/rdb/dev_v1_c.db"), [0; 4]).unwrap();
    assert!(remap_project(&f.source, "Data01", &f.rows(), Some(&f.root.join("copy"))).is_err());
}

#[test]
fn csv_bom_and_json_inputs_preserve_identifiers() {
    let f = Fixture::new();
    let file = f.root.join("rows.csv");
    fs::write(&file, "\u{feff}tag,station,module,channel\nTAG_A,1,0,1\n").unwrap();
    let rows = snet_protocol::project_mapping::read_mapping_file(&file).unwrap();
    assert_eq!(rows[0].tag, "TAG_A");
    assert_eq!(rows[0].channel, 1);
    let file = f.root.join("rows.json");
    fs::write(&file, serde_json::to_vec(&f.rows()).unwrap()).unwrap();
    assert_eq!(
        snet_protocol::project_mapping::read_mapping_file(&file)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn requires_explicit_capacity_for_channels_absent_from_existing_links() {
    let f = Fixture::new();
    let mut rows = f.rows();
    rows[0].channel = 15;
    assert!(remap_project(&f.source, "Data01", &rows, None).is_err());
    rows[0].module_channels = Some(16);
    assert!(remap_project(&f.source, "Data01", &rows, None).is_ok());
    rows[1].module_channels = Some(8);
    assert!(remap_project(&f.source, "Data01", &rows, None).is_err());
}

#[test]
fn parser_prefers_v1_over_stale_legacy_and_retains_raw_record() {
    let f = Fixture::new();
    let path = f.source.join("Data01/rdb/dev_v1.db");
    let mut bytes = fs::read(&path).unwrap();
    bytes[84] = 1;
    fs::write(path, bytes).unwrap();
    let catalogue = snet_protocol::parse_project_directory(&f.source, None).unwrap();
    assert_eq!(catalogue.points[0].channel, Some(1));
}

#[test]
fn remapping_preserves_encryption_and_other_files() {
    use snet_protocol::{encode_large_with_metadata, WireAlgorithm};
    let f = Fixture::new();
    let path = f.source.join("Data01/rdb/dev_v1.db");
    let bytes = fs::read(&path).unwrap();
    let mut wrapped = vec![0; 26];
    wrapped[..2].copy_from_slice(&[0x43, 2]);
    wrapped[6..10].copy_from_slice(&((bytes.len() + 20) as u32).to_le_bytes());
    wrapped
        .extend(encode_large_with_metadata(&bytes, WireAlgorithm::Camellia128, [7; 20]).unwrap());
    fs::write(&path, &wrapped).unwrap(); // Existing checksum covers plaintext.
    let dest = f.root.join("encrypted-copy");
    remap_project(&f.source, "Data01", &f.rows(), Some(&dest)).unwrap();
    let encoded = fs::read(dest.join("Data01/rdb/dev_v1.db")).unwrap();
    assert_eq!(&encoded[..26], &wrapped[..26]);
    let decoded = decode_project_file(&encoded).unwrap();
    assert_eq!(decoded[84], 1);
    assert_eq!(fs::read(&path).unwrap(), wrapped);
}

#[test]
fn reencodes_multiblock_and_short_tail_without_changing_header() {
    use snet_protocol::{encode_large_with_metadata, WireAlgorithm};
    for (size, algorithm) in [
        (1, WireAlgorithm::Rc5_32_12_16),
        (20, WireAlgorithm::Rc6_32_20_16),
        (4096, WireAlgorithm::Camellia128),
        (4113, WireAlgorithm::Camellia128),
    ] {
        let mut plain = vec![0x35; size];
        let mut template = vec![0; 26];
        template[..2].copy_from_slice(&[0x43, 2]);
        template[2..6].copy_from_slice(&((size / 4096) as u32).to_le_bytes());
        template[6..10].copy_from_slice(
            &(if size % 4096 == 0 {
                0
            } else {
                size % 4096 + 20
            } as u32)
                .to_le_bytes(),
        );
        for chunk in plain.chunks(4096) {
            template.extend(encode_large_with_metadata(chunk, algorithm, [7; 20]).unwrap());
        }
        assert_eq!(reencode_project_file(&template, &plain).unwrap(), template);
        plain[0] = 0x99;
        let edited = reencode_project_file(&template, &plain).unwrap();
        assert_eq!(&edited[..26], &template[..26]);
        assert_eq!(decode_project_file(&edited).unwrap(), plain);
        assert!(reencode_project_file(&template, &[]).is_err());
    }
}
