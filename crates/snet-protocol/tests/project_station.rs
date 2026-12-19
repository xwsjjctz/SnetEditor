use snet_protocol::{
    blackbox::decode_project_file, crc32, encode_large_with_metadata,
    project_station::set_station_snet_address, WireAlgorithm,
};
use std::{fs, path::PathBuf};

const RECORD: usize = 0x194;

struct Fixture {
    root: PathBuf,
    source: PathBuf,
}

fn station_header(bytes: &mut [u8], at: usize, base: u8) {
    bytes[at + 8..at + 11].copy_from_slice(b"CS2");
    bytes[at + 0x28] = base;
    bytes[at + 0x2C..at + 0x30].copy_from_slice(&2u32.to_le_bytes());
}

fn wrap(plain: &[u8]) -> Vec<u8> {
    let mut wrapped = vec![0; 26];
    wrapped[..2].copy_from_slice(&[0x43, 2]);
    wrapped[6..10].copy_from_slice(&((plain.len() + 20) as u32).to_le_bytes());
    wrapped.extend(encode_large_with_metadata(plain, WireAlgorithm::Camellia128, [7; 20]).unwrap());
    wrapped
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("pep-station-test-{}", uuid::Uuid::new_v4()));
        let source = root.join("source");
        fs::create_dir_all(source.join("Cfg")).unwrap();
        fs::create_dir_all(source.join("Data01/cfg")).unwrap();
        let mut cfg = vec![0; 0x400];
        cfg[RECORD + 4] = 0x64;
        station_header(&mut cfg, RECORD, 26);
        fs::write(source.join("ProjectCfg.cfg"), cfg).unwrap();
        let mut link = vec![0; 0x200];
        link[0] = 1;
        for station in 0..63 {
            let at = 0x40 + 4 * station;
            link[at] = 0xFF;
        }
        link[0x40..0x44].copy_from_slice(&[0, 26, 2, 0]);
        fs::write(source.join("Cfg/PrjStnLinkSfAuth.cfg"), link).unwrap();
        let mut design = vec![0; 0x8CA4];
        station_header(&mut design, 0, 26);
        design[0x394 + 1] = 4; // a configured module stays untouched
        fs::write(
            source.join("Data01/cfg/DesignIO.cfg.hash"),
            crc32::ieee(&design).to_le_bytes(),
        )
        .unwrap();
        fs::write(source.join("Data01/cfg/DesignIO.cfg"), design).unwrap();
        fs::write(source.join("untouched.txt"), b"preserve me").unwrap();
        Self { root, source }
    }

    fn read(&self, dir: &str, rel: &str) -> Vec<u8> {
        fs::read(self.root.join(dir).join(rel)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn preview_reports_all_three_locations_without_writing() {
    let f = Fixture::new();
    let before = f.read("source", "ProjectCfg.cfg");
    let report = set_station_snet_address(&f.source, "Data01", 2, None).unwrap();
    assert_eq!(
        (report.station_index, report.station_name.as_str()),
        (0, "CS2")
    );
    assert_eq!(
        (report.before, report.after, report.controllers),
        (26, 2, 2)
    );
    let offsets: Vec<_> = report
        .changes
        .iter()
        .map(|c| (c.file.replace('\\', "/"), c.offset))
        .collect();
    assert_eq!(
        offsets,
        [
            ("ProjectCfg.cfg".to_owned(), RECORD + 0x28),
            ("Cfg/PrjStnLinkSfAuth.cfg".to_owned(), 0x41),
            ("Data01/cfg/DesignIO.cfg".to_owned(), 0x28),
        ]
    );
    assert_eq!(report.written_files.len(), 4);
    assert!(report.output.is_none());
    assert_eq!(f.read("source", "ProjectCfg.cfg"), before);
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
}

#[test]
fn copy_changes_only_the_address_bytes_and_design_hash() {
    let f = Fixture::new();
    let dest = f.root.join("copy");
    let report = set_station_snet_address(&f.source, "Data01", 2, Some(&dest)).unwrap();
    assert!(report.output.unwrap().ends_with("copy"));
    for (rel, at) in [
        ("ProjectCfg.cfg", RECORD + 0x28),
        ("Cfg/PrjStnLinkSfAuth.cfg", 0x41),
        ("Data01/cfg/DesignIO.cfg", 0x28),
    ] {
        let (old, new) = (f.read("source", rel), f.read("copy", rel));
        assert_eq!((old[at], new[at]), (26, 2), "{rel}");
        let differing = old.iter().zip(&new).filter(|(a, b)| a != b).count();
        assert_eq!(differing, 1, "{rel}");
    }
    assert_eq!(
        f.read("copy", "Data01/cfg/DesignIO.cfg.hash"),
        crc32::ieee(&f.read("copy", "Data01/cfg/DesignIO.cfg")).to_le_bytes()
    );
    assert_eq!(f.read("copy", "untouched.txt"), b"preserve me");
    // The source keeps its original address.
    assert_eq!(f.read("source", "Data01/cfg/DesignIO.cfg")[0x28], 26);
}

#[test]
fn encrypted_files_keep_their_container_and_decode_to_the_new_address() {
    let f = Fixture::new();
    for rel in ["ProjectCfg.cfg", "Cfg/PrjStnLinkSfAuth.cfg"] {
        let plain = f.read("source", rel);
        fs::write(f.source.join(rel), wrap(&plain)).unwrap();
    }
    let dest = f.root.join("encrypted");
    set_station_snet_address(&f.source, "Data01", 2, Some(&dest)).unwrap();
    for (rel, at) in [
        ("ProjectCfg.cfg", RECORD + 0x28),
        ("Cfg/PrjStnLinkSfAuth.cfg", 0x41),
    ] {
        let (old, new) = (f.read("source", rel), f.read("encrypted", rel));
        assert_eq!(&new[..26], &old[..26], "{rel} header");
        let decoded = decode_project_file(&new).unwrap();
        let original = decode_project_file(&old).unwrap();
        assert_eq!((original[at], decoded[at]), (26, 2), "{rel}");
    }
}

#[test]
fn rejects_unsafe_or_inconsistent_requests_before_writing() {
    let f = Fixture::new();
    let reject = |dir: &str, address: u8| {
        set_station_snet_address(&f.source, dir, address, Some(&f.root.join("out"))).is_err()
    };
    assert!(reject("Data01", 26), "same address");
    assert!(reject("Data01", 254), "254..255 exceeds the range");
    for dir in ["Data1", "Data00", "Data64", "Other"] {
        assert!(reject(dir, 2), "{dir}");
    }
    // Overlap with another configured station.
    let link = f.source.join("Cfg/PrjStnLinkSfAuth.cfg");
    let original = fs::read(&link).unwrap();
    let mut other = original.clone();
    other[0x44..0x48].copy_from_slice(&[1, 3, 2, 0]);
    fs::write(&link, &other).unwrap();
    assert!(reject("Data01", 2));
    assert!(!f.root.join("out").exists());
    // Disagreeing link table.
    let mut stale = original.clone();
    stale[0x41] = 24;
    fs::write(&link, &stale).unwrap();
    assert!(reject("Data01", 2));
    fs::write(&link, &original).unwrap();
    // Stale checksum.
    let hash = f.source.join("Data01/cfg/DesignIO.cfg.hash");
    let saved = fs::read(&hash).unwrap();
    fs::write(&hash, [0, 0, 0, 0]).unwrap();
    assert!(reject("Data01", 2));
    fs::write(&hash, saved).unwrap();
    // Existing output and output inside the source.
    fs::create_dir(f.root.join("out")).unwrap();
    assert!(reject("Data01", 2));
    assert!(
        set_station_snet_address(&f.source, "Data01", 2, Some(&f.source.join("nested"))).is_err()
    );
    assert!(!f.source.join("nested").exists());
    assert!(set_station_snet_address(&f.source, "Data01", 2, None).is_ok());
}
