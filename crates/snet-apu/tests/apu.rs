//! End-to-end checks for the APU (algorithm manager) inspector.
//!
//! The fixture is synthetic: a minimal plaintext `CtrlPrjSrc.iec`, an
//! `ArithID.def` header, both compiled heads and a two-record `structctl.db`.
//! The real project samples are intentionally not committed, so this file also
//! serves as the executable specification of the invariant set.

use snet_apu::{inspect_project, ApuCheckStatus, ApuOptions, ApuPouKind};
use snet_protocol::crc32;
use std::{fs, path::PathBuf};

const PROJECT_ID: u64 = 0x0123_4567_89AB_CDEF;
const ID_COUNT: u32 = 2686;
const ENTRY_COUNT: u32 = 3431;
const STRUCTURES: u32 = 2;

struct Fixture {
    root: PathBuf,
}

fn separator() -> char {
    '\u{1}'
}

fn iec_text() -> String {
    let sep = separator();
    let high = (PROJECT_ID >> 32) as u32;
    let low = PROJECT_ID as u32;
    let mut text = format!(
        "\r\nCONFIGURATION 控制工程 \r\n\
         {{6{sep}50{sep}{ID_COUNT}{sep}16{sep}0{sep}\"\"{sep}1793461345{sep}\"2026-10-31 17:42:49\"{sep}\"\"{sep}\"\"{sep}0{sep}1{sep}{ENTRY_COUNT}{sep}0{sep}0{sep}{high}{sep}{low}{sep}0}}\
         {{7{sep}65536{sep}\"\"}}END_CONFIGURATION\r\n\r\n"
    );

    // FUNCTION_BLOCK MotorA: one input, one output. A type-0 instance therefore
    // has 2 inputs (EN + IN1) and 1 output, which is exactly the signature used
    // by the program block below.
    text.push_str(&format!(
        "FUNCTION_BLOCK MotorA \r\n\
         {{11{sep}2097153{sep}0{sep}0{sep}0{sep}1.0000{sep}10{sep}-1{sep}-1{sep}0{sep}0{sep}0}}\
         {{12{sep}82{sep}0{sep}\"\"{sep}\"motor\"{sep}0{sep}0{sep}0{sep}1{sep}\"\"{sep}-1{sep}0{sep}\"FFFFFFFFFFFFFFFF\"{sep}0{sep}1{sep}1}}\r\n\
         {{31{sep}6{sep}0{sep}1{sep}22{sep}-1{sep}4{sep}0{sep}\"\"{sep}0{sep}10{sep}20{sep}-1{sep}-1{sep}-1{sep}-1{sep}\"\"{sep}2{sep}1{sep}\
         0{sep}0{sep}1{sep}-1{sep}5{sep}1{sep}\"\"{sep}\
         0{sep}0{sep}2{sep}1{sep}0{sep}0.0000{sep}\"\"{sep}\
         0{sep}0{sep}2{sep}1{sep}\"\"{sep}-1{sep}0{sep}0}}\r\n\
         {{15{sep}1{sep}1{sep}1{sep}1{sep}1{sep}-1{sep}-1{sep}-1{sep}-1{sep}4{sep}1{sep}1}}\r\n\
         VAR_INPUT\r\nIN1 AT %4294967295: BOOL := 0;(*input*)\r\nEND_VAR\r\n\r\n\
         VAR_OUTPUT\r\nQ1 AT %4294967290: BOOL := 0;\r\nEND_VAR\r\n\r\n\
         VAR\r\nEND_VAR\r\n\r\nEND_FUNCTION_BLOCK\r\n\r\n"
    ));

    // PROGRAM PRG001 with one type-0 block (a MotorA instance).
    text.push_str(&format!(
        "PROGRAM PRG001 \r\n\
         {{11{sep}65537{sep}9{sep}0{sep}0{sep}1.0000{sep}10{sep}-1{sep}-1{sep}0{sep}0{sep}0}}\
         {{12{sep}51{sep}0{sep}\"\"{sep}\"\"{sep}0{sep}0{sep}0{sep}0{sep}\"\"{sep}-1{sep}0{sep}\"FFFFFFFFFFFFFFFF\"{sep}-1{sep}2680{sep}2680}}\r\n\
         {{31{sep}6{sep}0{sep}0{sep}0{sep}-1{sep}1{sep}0{sep}\"\"{sep}-1{sep}10{sep}10{sep}-1{sep}-1{sep}-1{sep}-1{sep}\"\"{sep}2{sep}1{sep}\
         0{sep}0{sep}3{sep}-1{sep}0{sep}0.0000{sep}\"\"{sep}\
         0{sep}0{sep}3{sep}-1{sep}0{sep}0.0000{sep}\"\"{sep}\
         0{sep}0{sep}3{sep}-1{sep}\"\"{sep}-1{sep}0{sep}0}}\r\n\
         {{15{sep}1{sep}1{sep}1{sep}1{sep}1{sep}-1{sep}-1{sep}-1{sep}-1{sep}1{sep}1{sep}1}}\r\n\
         VAR_INPUT\r\nEND_VAR\r\n\r\nEND_PROGRAM\r\n"
    ));
    text
}

fn iec_file() -> Vec<u8> {
    let mut bytes = b"4.1.20220317".to_vec();
    bytes.resize(32, 0);
    bytes.extend_from_slice(iec_text().as_bytes());
    bytes
}

/// Body: both program lists name program 9 (run unit 1), then one section: program 9 has
/// block 1 with the single run unit 1.
const ARITH_BODY: [u32; 14] = [1, 9, 1, 1, 1, 9, 1, 1, 1, 9, 1, 1, 1, 1];

fn arith_file() -> Vec<u8> {
    let mut bytes = vec![0; 0x40];
    bytes.extend(ARITH_BODY.iter().flat_map(|w| w.to_le_bytes()));
    bytes[..12].copy_from_slice(b"20180807.02\0");
    bytes[0x10..0x18].copy_from_slice(&PROJECT_ID.to_le_bytes());
    bytes[0x18..0x1c].copy_from_slice(&ID_COUNT.to_le_bytes());
    bytes[0x1c..0x20].copy_from_slice(&ENTRY_COUNT.to_le_bytes());
    bytes
}

fn program_table() -> Vec<u8> {
    let mut bytes = vec![0; 0x40];
    bytes[0..4].copy_from_slice(&0x40_u32.to_le_bytes());
    bytes[4..12].copy_from_slice(&PROJECT_ID.to_le_bytes());
    bytes[0x0c..0x10].copy_from_slice(&ID_COUNT.to_le_bytes());
    bytes[0x2c..0x30].copy_from_slice(&0x4000_u32.to_le_bytes());
    bytes[0x34..0x38].copy_from_slice(&STRUCTURES.to_le_bytes());
    bytes[0x38..0x3c].copy_from_slice(&50_u32.to_le_bytes());
    bytes[0x3c..0x40].copy_from_slice(&0xffff_fffe_u32.to_le_bytes());
    bytes
}

fn container() -> Vec<u8> {
    let mut bytes = vec![0; 0x100];
    let format = b"UWinIEC V2.01, FMT20180831";
    bytes[..format.len()].copy_from_slice(format);
    bytes[0x1c..0x20].copy_from_slice(&0x7400_0000_u32.to_le_bytes());
    bytes[0x20..0x28].copy_from_slice(&PROJECT_ID.to_le_bytes());
    let len = bytes.len() as u32;
    bytes[0x28..0x2c].copy_from_slice(&len.to_le_bytes());
    bytes[0x2e..0x30].copy_from_slice(&(STRUCTURES as u16).to_le_bytes());
    bytes[0x30..0x34].copy_from_slice(&ID_COUNT.to_le_bytes());
    bytes
}

fn structctl() -> Vec<u8> {
    let mut bytes = vec![0; 0x48 + STRUCTURES as usize * 136];
    bytes[4..8].copy_from_slice(&STRUCTURES.to_le_bytes());
    // Record index field = run unit - 1.
    for record in 0..STRUCTURES as usize {
        let at = 0x48 + record * 136;
        bytes[at..at + 2].copy_from_slice(&(record as u16).to_le_bytes());
    }
    bytes
}

/// Turn the program block's EN pin into the constant 2.5 (record field kind 1).
fn with_constant_en(text: &str) -> String {
    let sep = separator();
    let unconnected = format!("0{sep}0{sep}3{sep}-1{sep}0{sep}0.0000{sep}\"\"");
    let constant = format!("0{sep}0{sep}1{sep}-1{sep}0{sep}2.5000{sep}\"\"");
    let program = text.find("PROGRAM PRG001").unwrap();
    let at = program + text[program..].find(&unconnected).unwrap();
    format!(
        "{}{constant}{}",
        &text[..at],
        &text[at + unconnected.len()..]
    )
}

fn iec_file_from(text: &str) -> Vec<u8> {
    let mut bytes = b"4.1.20220317".to_vec();
    bytes.resize(32, 0);
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

fn write_with_hash(path: &PathBuf, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::write(
        path.with_extension(format!(
            "{}.hash",
            path.extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
        )),
        crc32::ieee(bytes).to_le_bytes(),
    )
    .unwrap();
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("snet-apu-{}", uuid::Uuid::new_v4()));
        let apu = root.join("Data01/apu");
        fs::create_dir_all(&apu).unwrap();
        fs::create_dir_all(root.join("Data01/rdb")).unwrap();

        let mut project_cfg = vec![0; 0x400];
        project_cfg[0x14..0x1c].copy_from_slice(&PROJECT_ID.to_le_bytes());
        project_cfg[0x1c..0x28].copy_from_slice(b"Test_Project");
        fs::write(root.join("ProjectCfg.cfg"), project_cfg).unwrap();

        write_with_hash(&apu.join("CtrlPrjSrc.iec"), &iec_file());
        write_with_hash(&apu.join("ArithID.def"), &arith_file());
        write_with_hash(&apu.join("eng00001.prj"), &program_table());
        write_with_hash(&apu.join("eng00002.prj"), &container());
        fs::write(root.join("Data01/rdb/structctl.db"), structctl()).unwrap();
        Self { root }
    }

    fn report(&self) -> snet_apu::ApuReport {
        inspect_project(&self.root, &ApuOptions::default()).expect("inspect")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn status(report: &snet_apu::ApuReport, name: &str) -> ApuCheckStatus {
    report
        .datasets
        .iter()
        .flat_map(|dataset| dataset.checks.iter())
        .chain(report.checks.iter())
        .find(|check| check.name == name)
        .unwrap_or_else(|| panic!("missing check {name}"))
        .status
}

#[test]
fn inspects_a_synthetic_project_and_passes_every_cross_check() {
    let fixture = Fixture::new();
    let report = fixture.report();

    assert_eq!(report.project_id, Some(PROJECT_ID));
    assert_eq!(report.project_id_hex.as_deref(), Some("0x0123456789ABCDEF"));
    assert!(report.library.is_none());
    assert_eq!(report.datasets.len(), 1);

    let dataset = &report.datasets[0];
    assert_eq!(dataset.directory, "Data01/apu");
    assert_eq!(dataset.document.format_version, "4.1.20220317");
    assert_eq!(dataset.summary.pous, 2);
    assert_eq!(dataset.summary.programs, 1);
    assert_eq!(dataset.summary.function_blocks, 1);
    assert_eq!(dataset.summary.blocks, 2);
    assert_eq!(dataset.summary.variables, 2);
    assert_eq!(
        dataset
            .control_structures
            .as_ref()
            .map(|header| header.count),
        Some(STRUCTURES)
    );
    assert_eq!(
        dataset.arith.as_ref().map(|arith| arith.header.id_count),
        Some(ID_COUNT)
    );
    assert_eq!(dataset.files.len(), 4);
    assert!(dataset.files.iter().all(|file| file.crc32_ok == Some(true)));

    let motor = dataset
        .document
        .pous
        .iter()
        .find(|pou| pou.kind == ApuPouKind::FunctionBlock)
        .unwrap();
    assert_eq!(motor.name, "MotorA");
    assert_eq!(motor.blocks[0].type_name, None);
    assert_eq!(motor.variables[0].variables[0].address, Some(-1));

    for name in [
        "hash:CtrlPrjSrc.iec",
        "hash:ArithID.def",
        "hash:eng00001.prj",
        "hash:eng00002.prj",
        "arith_header",
        "head:eng00001.prj",
        "head:eng00002.prj",
        "structctl",
        "arith_counts",
        "links",
        "block_slots",
        "base_cycle",
        "declared_length",
        "control_structures",
        "project_id",
        "compiled_source",
    ] {
        assert_eq!(status(&report, name), ApuCheckStatus::Pass, "check {name}");
    }
    assert_eq!(status(&report, "project_id_datasets"), ApuCheckStatus::Pass);
    assert_eq!(
        status(&report, "block_library"),
        ApuCheckStatus::Skipped,
        "no --system-dir was given"
    );
}

#[test]
fn resolves_a_type_zero_block_as_an_instance_of_a_local_function_block() {
    let fixture = Fixture::new();
    // A block library with one unrelated definition is enough; type 0 must be
    // resolved from the document's own FUNCTION_BLOCK pin signature.
    let system = fixture.root.join("System");
    fs::create_dir_all(&system).unwrap();
    let mut dodef = vec![0; 0x400];
    let offset = 8;
    dodef[offset..offset + 4].copy_from_slice(&22_u32.to_le_bytes());
    dodef[offset + 4..offset + 8].copy_from_slice(&6_u32.to_le_bytes());
    dodef[offset + 0x0c..offset + 0x10].copy_from_slice(b"MOVE");
    dodef[offset + 0x4c..offset + 0x50].copy_from_slice(b"MOVE");
    dodef[offset + 0x8c..offset + 0x8e].copy_from_slice(&[0xb8, 0xb3]);
    dodef[offset + 0xcc..offset + 0xd0].copy_from_slice(b"move");
    fs::write(system.join("Dodef_0.sfb"), &dodef).unwrap();
    let mut platform = vec![0; 28 + 4];
    platform[2..4].copy_from_slice(&100_u16.to_le_bytes());
    platform[28..30].copy_from_slice(&22_u16.to_le_bytes());
    fs::write(system.join("FBDPlat_100.cnf"), &platform).unwrap();

    let report = inspect_project(
        &fixture.root,
        &ApuOptions {
            system_dir: Some(system),
            platform: Some(100),
        },
    )
    .unwrap();
    let dataset = &report.datasets[0];
    let program = dataset
        .document
        .pous
        .iter()
        .find(|pou| pou.kind == ApuPouKind::Program)
        .unwrap();
    let instance = &program.blocks[0];
    assert_eq!(instance.type_id, 0);
    assert_eq!(instance.instance_of.as_deref(), Some("MotorA"));
    assert_eq!(instance.type_name.as_deref(), Some("MotorA"));
    assert_eq!(
        status(&report, "user_block_instances"),
        ApuCheckStatus::Pass
    );
    assert_eq!(status(&report, "block_types"), ApuCheckStatus::Pass);
    assert_eq!(status(&report, "platform_blocks"), ApuCheckStatus::Pass);
}

#[test]
fn reports_a_hash_mismatch_without_refusing_the_rest_of_the_report() {
    let fixture = Fixture::new();
    let iec = fixture.root.join("Data01/apu/CtrlPrjSrc.iec");
    let mut bytes = fs::read(&iec).unwrap();
    bytes.push(b' ');
    fs::write(&iec, bytes).unwrap();

    let report = fixture.report();
    let dataset = &report.datasets[0];
    let check = dataset
        .checks
        .iter()
        .find(|check| check.name == "hash:CtrlPrjSrc.iec")
        .unwrap();
    assert_eq!(check.status, ApuCheckStatus::Fail);
    assert!(check.detail.contains("MISMATCH") || check.detail.contains("vs .hash"));
    assert!(dataset
        .files
        .iter()
        .any(|file| file.name == "CtrlPrjSrc.iec" && file.crc32_ok == Some(false)));
}

#[test]
fn compares_source_constants_with_the_compiled_run_units() {
    let fixture = Fixture::new();
    let apu = fixture.root.join("Data01/apu");
    write_with_hash(
        &apu.join("CtrlPrjSrc.iec"),
        &iec_file_from(&with_constant_en(&iec_text())),
    );

    // Compiled slot still says "unconnected" (reference 0, value 0): saved but not compiled.
    let report = fixture.report();
    assert_eq!(status(&report, "compiled_source"), ApuCheckStatus::Fail);
    let differences = &report.datasets[0]
        .compiled_comparison
        .as_ref()
        .unwrap()
        .differences;
    assert_eq!(differences.len(), 1, "{differences:?}");
    assert!(
        differences[0].contains("input 0: source constant 2.5"),
        "{differences:?}"
    );

    // After a compile the slot holds reference -1 and the value.
    let mut table = structctl();
    let slot = 0x48 + 8;
    table[slot + 4..slot + 8].copy_from_slice(&(-1i32).to_le_bytes());
    table[slot + 8..slot + 16].copy_from_slice(&2.5f64.to_le_bytes());
    fs::write(fixture.root.join("Data01/rdb/structctl.db"), table).unwrap();
    let report = fixture.report();
    assert_eq!(status(&report, "compiled_source"), ApuCheckStatus::Pass);
    let comparison = report.datasets[0].compiled_comparison.as_ref().unwrap();
    assert_eq!((comparison.blocks, comparison.pins), (1, 1));
}

#[test]
fn reports_a_block_whose_run_unit_was_never_compiled() {
    let fixture = Fixture::new();
    // structctl.db without the record of run unit 1.
    let mut table = structctl();
    table[0x48..0x4a].copy_from_slice(&7u16.to_le_bytes());
    fs::write(fixture.root.join("Data01/rdb/structctl.db"), table).unwrap();
    let report = fixture.report();
    assert_eq!(status(&report, "compiled_source"), ApuCheckStatus::Fail);
    let detail = &report.datasets[0]
        .compiled_comparison
        .as_ref()
        .unwrap()
        .differences[0];
    assert!(
        detail.contains("run unit 1 has no structctl.db record"),
        "{detail}"
    );
}

#[test]
fn rejects_a_directory_without_algorithm_sources() {
    let root = std::env::temp_dir().join(format!("snet-apu-empty-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join("Data01/rdb")).unwrap();
    let error = inspect_project(&root, &ApuOptions::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("no DataNN/apu"), "{error}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn redraws_a_program_as_printable_svg() {
    use snet_apu::{block_box, render_pou_pages, render_pou_svg, Paper, RenderOptions};

    let fixture = Fixture::new();
    let report = fixture.report();
    let document = &report.datasets[0].document;
    let program = document
        .pous
        .iter()
        .find(|pou| pou.name == "PRG001")
        .expect("program POU");
    let options = RenderOptions {
        document: Some(document),
        tags: None,
        scale: 1.0,
        header: true,
        title: true,
    };
    let svg = render_pou_svg(program, &options);

    assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
    assert!(svg.contains("viewBox=\"0 0 "), "{svg}");
    // Name band, the instance's FUNCTION_BLOCK type and its declared pins.
    assert!(svg.contains("PRG001"));
    assert!(svg.contains(">MotorA<"), "{svg}");
    assert!(svg.contains(">EN<"), "{svg}");
    assert!(svg.contains(">IN1<"), "{svg}");
    assert!(svg.contains(">Q1<"), "{svg}");
    // The block is drawn as a 63-unit box whose top is 16 units above its `y`.
    let (left, top, width, height) = block_box(&program.blocks[0]);
    assert_eq!(width, 63.0);
    assert_eq!(top, f64::from(program.blocks[0].y) - 16.0);
    assert!((left - (f64::from(program.blocks[0].x) - 31.5)).abs() < f64::EPSILON);
    assert!(height > 16.0);

    // Tiling slices the same drawing over as many pages as the paper needs.
    let paper = Paper::parse("a4").expect("a4");
    let pages = render_pou_pages(program, &options, paper);
    assert!(!pages.is_empty());
    assert_eq!(pages[0].suffix, "r1c1");
    assert!(pages.iter().all(|page| page.svg.contains("<svg")));
    let (_, _, tile_w, tile_h) = pages[0].area;
    assert!(tile_w <= paper.width_mm && tile_h <= paper.height_mm);
    assert_eq!(
        Paper::parse("A3-portrait").map(|p| (p.width_mm, p.height_mm)),
        Some((297.0, 420.0))
    );
    assert!(Paper::parse("b5").is_none());
}
