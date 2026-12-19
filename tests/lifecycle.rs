//! End-to-end checks of the library-only create / delete / edit commands:
//! `project new|station|hardware-edit`, `history config-edit`.
//!
//! Everything runs on synthetic projects generated in a temp directory (`snet project new`
//! plus a few hand-built plain files); no field data is involved. The contract under test is
//! the editors' shared discipline: preview by default, `--to` writes a *new* directory, the
//! source stays byte-identical, and every result says it is not verified against a vendor save.

use serde_json::Value;
use snet_protocol::{
    crc32,
    history_config::HdbCfgImage,
    io_config::STATION_TYPE_OFFSET,
    io_design::DESIGN_IO_LEN,
    project_files::{plain_of, ProjectCfgFile},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("snet-lifecycle-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Run `snet <args>`; returns (success, stdout, stderr).
fn run(args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_snet"))
        .args(args)
        .output()
        .expect("run snet");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn run_json(args: &[&str]) -> Value {
    let mut full = vec!["--output", "json"];
    full.extend_from_slice(args);
    let (ok, stdout, stderr) = run(&full);
    assert!(ok, "snet {} failed: {stderr}", full.join(" "));
    serde_json::from_str(&stdout).expect("json output")
}

fn s(path: &Path) -> &str {
    path.to_str().expect("utf-8 path")
}

fn write_spec(dir: &Path, name: &str, json: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, json).expect("write spec");
    path
}

/// Relative path -> bytes of every file below `root`.
fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .expect("inside root")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).expect("read"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn project_id(project: &Path) -> u64 {
    let raw = fs::read(project.join("ProjectCfg.cfg")).expect("ProjectCfg.cfg");
    ProjectCfgFile::parse(&plain_of(&raw).expect("plain"))
        .expect("parse")
        .project_id()
}

/// A fresh synthetic project with control station Data01 and operator station Data63.
fn new_project(dir: &Path) -> PathBuf {
    let spec = write_spec(
        dir,
        "new.json",
        r#"{"name":"Synthetic","stations":[
            {"id":0,"name":"CS1","snet_address":4},
            {"operator":true,"name":"OS"}]}"#,
    );
    let target = dir.join("base");
    let report = run_json(&["project", "new", "--spec", s(&spec), "--to", s(&target)]);
    assert_eq!(report["mode"], "written");
    assert_eq!(report["verified_against_vendor"], false);
    target
}

#[test]
fn project_new_previews_then_writes_a_new_directory_only() {
    let dir = workspace();
    let spec = write_spec(&dir, "new.json", r#"{"name":"Synthetic"}"#);
    let target = dir.join("fresh");

    let preview = run_json(&["project", "new", "--spec", s(&spec)]);
    assert_eq!(preview["mode"], "preview");
    assert_eq!(preview["verified_against_vendor"], false);
    assert!(preview["warnings"].as_array().expect("warnings").len() >= 2);
    assert!(!target.exists(), "a preview must not create anything");

    let written = run_json(&["project", "new", "--spec", s(&spec), "--to", s(&target)]);
    assert_eq!(written["mode"], "written");
    assert!(target.join("ProjectCfg.cfg").is_file());
    assert!(target.join("Data63").join("pic").is_dir());

    // The ID's high half is random per project (and never read from the machine).
    let second = dir.join("fresh2");
    run_json(&["project", "new", "--spec", s(&spec), "--to", s(&second)]);
    assert_ne!(project_id(&target) >> 32, project_id(&second) >> 32);

    // An existing directory is never overwritten.
    let (ok, _, stderr) = run(&["project", "new", "--spec", s(&spec), "--to", s(&target)]);
    assert!(!ok && stderr.contains("already exists"), "{stderr}");
    fs::remove_dir_all(dir).expect("cleanup");
}

#[test]
fn project_station_chains_operations_and_leaves_the_source_alone() {
    let dir = workspace();
    let base = new_project(&dir);
    let before = snapshot(&base);
    let spec = write_spec(
        &dir,
        "st.json",
        r#"{"ops":[
            {"op":"add_station","id":1,"station_type":100,"name":"CS2","comment":"","snet_address":6,"controllers":2},
            {"op":"rename_station","id":1,"name":"CS2B","comment":"说明"},
            {"op":"rename_project","name":"Renamed","comment":"..."}
        ]}"#,
    );
    let preview = run_json(&["project", "station", s(&base), "--spec", s(&spec)]);
    assert_eq!(preview["mode"], "preview");
    assert_eq!(preview["verified_against_vendor"], false);
    assert_eq!(
        preview["operation"],
        "add_station + rename_station + rename_project"
    );
    let ops = preview["ops"].as_array().expect("ops");
    // Net effect: ProjectCfg.cfg appears once although three operations rewrote it.
    assert_eq!(
        ops.iter()
            .filter(|op| op["path"] == "ProjectCfg.cfg")
            .count(),
        1
    );
    assert_eq!(snapshot(&base), before, "preview changed the source");

    let target = dir.join("edited");
    let written = run_json(&[
        "project",
        "station",
        s(&base),
        "--spec",
        s(&spec),
        "--to",
        s(&target),
    ]);
    assert_eq!(written["mode"], "written");
    assert!(target
        .join("Data02")
        .join("cfg")
        .join("StnLinkSf.cfg")
        .is_file());
    assert_eq!(snapshot(&base), before, "the source was modified");
    assert_eq!(project_id(&target), project_id(&base));

    let raw = fs::read(target.join("ProjectCfg.cfg")).unwrap();
    let cfg = ProjectCfgFile::parse(&plain_of(&raw).unwrap()).unwrap();
    assert_eq!(cfg.name(), "Renamed");
    assert!(cfg.stations().iter().any(|st| st.name() == "CS2B"));

    // Remove the station again on top of the edited copy.
    let remove = write_spec(
        &dir,
        "rm.json",
        r#"{"ops":[{"op":"remove_station","id":1}]}"#,
    );
    let removed = dir.join("removed");
    run_json(&[
        "project",
        "station",
        s(&target),
        "--spec",
        s(&remove),
        "--to",
        s(&removed),
    ]);
    assert!(!removed.join("Data02").exists());
    assert!(removed.join("Data01").is_dir());

    // --to must be new and outside the source.
    let (ok, _, stderr) = run(&[
        "project",
        "station",
        s(&base),
        "--spec",
        s(&spec),
        "--to",
        s(&target),
    ]);
    assert!(!ok && stderr.contains("already exists"), "{stderr}");
    let inside = base.join("inside");
    let (ok, _, stderr) = run(&[
        "project",
        "station",
        s(&base),
        "--spec",
        s(&spec),
        "--to",
        s(&inside),
    ]);
    assert!(!ok && stderr.contains("outside"), "{stderr}");
    assert!(!inside.exists());

    // An unknown field in the spec is an error, not silently ignored.
    let bad = write_spec(
        &dir,
        "bad.json",
        r#"{"ops":[{"op":"rename_project","nme":"x"}]}"#,
    );
    let (ok, _, _) = run(&["project", "station", s(&base), "--spec", s(&bad)]);
    assert!(!ok);
    fs::remove_dir_all(dir).expect("cleanup");
}

/// A plain (unencrypted) DesignIO.cfg of a station type that takes analog boards, plus `.hash`.
fn write_design_io(station: &Path) {
    let cfg = station.join("cfg");
    fs::create_dir_all(&cfg).expect("cfg dir");
    let mut bytes = vec![0u8; DESIGN_IO_LEN];
    bytes[0x08..0x0B].copy_from_slice(b"CS1");
    bytes[STATION_TYPE_OFFSET] = 5;
    bytes[0x8394] = 0x4C;
    bytes[0x839A..0x839C].copy_from_slice(&[0xFF, 0xFF]);
    fs::write(cfg.join("DesignIO.cfg"), &bytes).expect("DesignIO.cfg");
    fs::write(
        cfg.join("DesignIO.cfg.hash"),
        crc32::ieee(&bytes).to_le_bytes(),
    )
    .expect("hash");
}

#[test]
fn hardware_edit_previews_links_and_writes_a_checked_copy() {
    let dir = workspace();
    let base = new_project(&dir);
    write_design_io(&base.join("Data01"));
    let before = snapshot(&base);
    let spec = write_spec(
        &dir,
        "hw.json",
        r#"{"ops":[
            {"op":"add_module","slot":2,"board_type":6,"terminal":17,"redundancy":"single","cabinet_position":3,"poll_time":100},
            {"op":"set_channel_signal","slot":2,"channel":0,"signal_type":4},
            {"op":"set_poll_time","slot":2,"poll_time":50}
        ]}"#,
    );
    let preview = run_json(&[
        "project",
        "hardware-edit",
        s(&base),
        "--data-directory",
        "Data01",
        "--spec",
        s(&spec),
    ]);
    assert_eq!(preview["mode"], "preview");
    assert_eq!(preview["verified_against_vendor"], false);
    let steps = preview["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 3);
    for step in steps {
        assert!(step["rdb_requirements"].is_array());
        assert!(step["affected_links"].is_array());
        assert!(step["output"].is_null());
        assert_eq!(
            step["source"].as_str().map(|p| p.contains("step")),
            Some(false)
        );
    }
    assert_eq!(snapshot(&base), before, "preview changed the source");

    let target = dir.join("hw-out");
    let written = run_json(&[
        "project",
        "hardware-edit",
        s(&base),
        "--data-directory",
        "Data01",
        "--spec",
        s(&spec),
        "--to",
        s(&target),
    ]);
    assert_eq!(written["mode"], "written");
    assert_eq!(snapshot(&base), before, "the source was modified");
    let design = fs::read(target.join("Data01/cfg/DesignIO.cfg")).expect("copy design");
    assert_ne!(design, before["Data01/cfg/DesignIO.cfg"]);
    assert_eq!(
        fs::read(target.join("Data01/cfg/DesignIO.cfg.hash")).expect("copy hash"),
        crc32::ieee(&design).to_le_bytes(),
        "the .hash follows the rewritten file"
    );
    // Text mode names the flag as well.
    let (ok, stdout, _) = run(&[
        "project",
        "hardware-edit",
        s(&base),
        "--data-directory",
        "Data01",
        "--spec",
        s(&spec),
    ]);
    assert!(ok);
    assert!(stdout.contains("PREVIEW ONLY") && stdout.contains("verified_against_vendor: false"));
    fs::remove_dir_all(dir).expect("cleanup");
}

/// A plain version-2 `hdb.cfg` with no record types, groups or points.
fn write_hdb_cfg(station: &Path) {
    let his = station.join("his");
    fs::create_dir_all(&his).expect("his dir");
    let header = 0x48C;
    let periods = 255 * 12;
    let groups = 255 * 24;
    let mut plain = vec![0u8; header + periods + groups];
    plain[0..4].copy_from_slice(&1u32.to_le_bytes());
    plain[8..12].copy_from_slice(&(-1i32).to_le_bytes());
    plain[0x118] = 2;
    plain[0x11C..0x124].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
    fs::write(his.join("hdb.cfg"), &plain).expect("hdb.cfg");
}

#[test]
fn history_config_edit_writes_only_hdb_cfg_into_a_full_copy() {
    let dir = workspace();
    let base = new_project(&dir);
    write_hdb_cfg(&base.join("Data63"));
    let before = snapshot(&base);
    let spec = write_spec(
        &dir,
        "hist.json",
        r#"{"ops":[
            {"op":"add_period","seconds":60},
            {"op":"add_group","name":"G1","period":0},
            {"op":"add_point","station":0,"packed":5,"group":0,"qs_follow":true,"precision":0.0},
            {"op":"set_file_keep","keep":30}
        ],"dl_ops":[{"op":"set","info_id":16777217,"max":100.0,"min":0.0}]}"#,
    );
    let preview = run_json(&["history", "config-edit", s(&base), "--spec", s(&spec)]);
    assert_eq!(preview["mode"], "preview");
    assert_eq!(preview["verified_against_vendor"], false);
    assert_eq!(preview["hdb_points_before"], 0);
    assert_eq!(preview["hdb_points_after"], 1);
    assert_eq!(preview["outcomes"].as_array().unwrap().len(), 5);
    assert_eq!(snapshot(&base), before, "preview changed the source");

    let target = dir.join("hist-out");
    run_json(&[
        "history",
        "config-edit",
        s(&base),
        "--spec",
        s(&spec),
        "--to",
        s(&target),
    ]);
    assert_eq!(snapshot(&base), before, "the source was modified");
    let after = snapshot(&target);
    let changed: Vec<_> = after
        .iter()
        .filter(|(path, bytes)| before.get(*path) != Some(*bytes))
        .map(|(path, _)| path.as_str())
        .collect();
    // hdb.cfg is rewritten and dl.db (absent before) is created; nothing else differs.
    assert_eq!(
        changed,
        ["Cfg/dl.db", "Data63/his/hdb.cfg"],
        "only the edited files differ"
    );
    assert_eq!(after.len(), before.len() + 1, "the copy is complete");
    let image = HdbCfgImage::from_file_bytes(&after["Data63/his/hdb.cfg"]).expect("parse result");
    assert_eq!(image.point_count(), 1);
    fs::remove_dir_all(dir).expect("cleanup");
}

// An empty FBD program and a point created by the actual editor. A scenario
// drives that point across scans. No installed block library is needed.
fn synthetic_program(root: &Path) {
    let id = project_id(root);
    let dir = root.join("Data01/apu");
    fs::create_dir_all(&dir).unwrap();
    let mut bytes = b"4.1.20220317".to_vec();
    bytes.resize(32, 0);
    let text = format!(
        concat!(
            "\r\nCONFIGURATION Demo \r\n",
            "{{6|50|0|4|0|\"\"|0|\"\"|\"\"|\"\"|0|1|0|0|0|{}|{}|0}}END_CONFIGURATION\r\n\r\n",
            "PROGRAM CALC \r\n",
            "{{11|65537|9|0|0|1.0000|10|-1|-1|0|0|0}}",
            "{{12|51|0|\"\"|\"\"|0|0|0|0|\"\"|-1|0|\"FFFFFFFFFFFFFFFF\"|-1|1|1}}",
            "\r\nVAR_INPUT\r\nEND_VAR\r\n\r\nEND_PROGRAM\r\n"
        ),
        id >> 32,
        id as u32
    );
    bytes.extend_from_slice(text.replace('|', "\u{1}").as_bytes());
    fs::write(
        dir.join("CtrlPrjSrc.iec.hash"),
        crc32::ieee(&bytes).to_le_bytes(),
    )
    .unwrap();
    fs::write(dir.join("CtrlPrjSrc.iec"), bytes).unwrap();
}

#[test]
fn edited_station_runs_only_its_scenarios_and_recheck_finds_regressions() {
    let dir = workspace();
    let base = new_project(&dir);
    empty_point_table(&base);
    synthetic_program(&base);
    let before = snapshot(&base);
    let spec = write_spec(
        &dir,
        "add.json",
        r#"{"add_points":[{"tag":"LV01","type":"float"}]}"#,
    );
    let suites = dir.join("tests");
    for name in ["Data01", "Data02"] {
        fs::create_dir_all(suites.join(name)).unwrap();
    }
    let case = suites.join("Data01/level.json");
    let good = r#"{"pou":["CALC"],"tests":[{"name":"level","seconds":1,"set":{"LV01":3},"expect":[{"point":"LV01","equals":3}]}]}"#;
    fs::write(&case, good).unwrap();
    fs::write(suites.join("Data02/unrelated.json"), "bad json").unwrap();
    let target = dir.join("edited");
    let edit = [
        "project",
        "edit-points",
        s(&base),
        "--data-directory",
        "Data01",
        "--spec",
        s(&spec),
    ];
    let run_with_tests = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_snet"))
            .env("SNET_APU_TEST_DIR", &suites)
            .args(["--output", "json"])
            .args(args)
            .output()
            .unwrap()
    };
    let preview = run_with_tests(&edit);
    assert!(preview.status.success());
    assert!(!String::from_utf8_lossy(&preview.stderr).contains("verification"));
    let result = run_with_tests(&[&edit[..], &["--to", s(&target)]].concat());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    let report: Value = serde_json::from_str(stderr.trim()).unwrap();
    let tests: Vec<_> = report["verification"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["kind"] == "apu_test")
        .collect();
    assert_eq!(tests.len(), 1, "{report}");
    assert_eq!(tests[0]["status"], "pass");
    let verify = ["project", "verify", s(&target), "--baseline", s(&base)];
    let missing = Command::new(env!("CARGO_BIN_EXE_snet"))
        .env_remove("SNET_APU_TEST_DIR")
        .args(["--output", "json"])
        .args(verify)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert!(missing.status.success());
    assert!(report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == "apu_test" && c["status"] == "skipped"));
    fs::write(&case, good.replace("equals\":3", "equals\":4")).unwrap();
    let failed = run_with_tests(&verify);
    let report: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert!(!failed.status.success());
    assert_eq!(report["status"], "fail");
    assert!(report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == "apu_test" && c["detail"]["results"][0]["passed"] == false));
    let rejected = dir.join("diagnostic");
    let failed = run_with_tests(&[&edit[..], &["--to", s(&rejected)]].concat());
    assert!(!failed.status.success() && rejected.is_dir());
    let batch = write_spec(
        &dir,
        "plan.json",
        r#"{"steps":[{"kind":"points","station":"Data01","spec":{"add_points":[{"tag":"LV01","type":"float"}]}}]}"#,
    );
    let package = dir.join("bundle");
    let result = run_with_tests(&[
        "project",
        "batch",
        s(&base),
        "--spec",
        s(&batch),
        "--to",
        s(&package),
    ]);
    assert!(!result.status.success() && !package.exists());
    assert!(String::from_utf8_lossy(&result.stderr).contains("verification failed"));
    assert_eq!(snapshot(&base), before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recheck_reports_new_checksum_failures_without_touching_the_copy() {
    let dir = workspace();
    let base = new_project(&dir);
    let copy = dir.join("copy");
    let spec = write_spec(&dir, "new-again.json", r#"{"name":"Synthetic"}"#);
    run_json(&["project", "new", "--spec", s(&spec), "--to", s(&copy)]);
    fs::write(copy.join("extra.hash"), [0u8; 4]).unwrap();
    let before = snapshot(&copy);
    let (ok, stdout, _) = run(&[
        "--output",
        "json",
        "project",
        "verify",
        s(&copy),
        "--baseline",
        s(&base),
    ]);
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert!(!ok);
    assert!(report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == "checksum" && c["status"] == "fail"));
    assert_eq!(snapshot(&copy), before);
    let same = run_json(&["project", "verify", s(&copy), "--baseline", s(&copy)]);
    assert_eq!(same["changed_files"], 0);
    assert_eq!(same["status"], "warn");
    let pic = copy.join("Data63/pic");
    fs::create_dir_all(&pic).unwrap();
    fs::write(pic.join("Broken.pic"), [0xff, 0, 1, 0xff]).unwrap();
    let (ok, stdout, _) = run(&[
        "--output",
        "json",
        "project",
        "verify",
        s(&copy),
        "--baseline",
        s(&base),
    ]);
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert!(!ok);
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "parse" && c["status"] == "fail"),
        "{report}"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn generated_suites_roundtrip_across_stations_and_detect_a_changed_block() {
    let dir = workspace();
    let base = dir.join("base");
    let new = write_spec(
        &dir,
        "new.json",
        r#"{"name":"Synthetic","stations":[{"id":0,"name":"CS1","snet_address":4},{"id":1,"name":"CS2","snet_address":6},{"operator":true,"name":"OS"}]}"#,
    );
    run_json(&["project", "new", "--spec", s(&new), "--to", s(&base)]);
    empty_point_table(&base);
    let other = base.join("Data02/rdb");
    fs::create_dir_all(&other).unwrap();
    for f in fs::read_dir(base.join("Data01/rdb")).unwrap() {
        let f = f.unwrap();
        fs::copy(f.path(), other.join(f.file_name())).unwrap();
    }
    let add = write_spec(
        &dir,
        "points.json",
        r#"{"add_points":[{"tag":"ALPHA","type":"float"},{"tag":"BETA","type":"float"}]}"#,
    );
    let root = dir.join("source");
    let first = dir.join("first");
    let second = write_spec(
        &dir,
        "other.json",
        r#"{"add_points":[{"tag":"OTHER_IN","type":"float"},{"tag":"OTHER_OUT","type":"float"}]}"#,
    );
    run_json(&[
        "project",
        "edit-points",
        s(&base),
        "--data-directory",
        "Data02",
        "--spec",
        s(&second),
        "--to",
        s(&first),
    ]);
    run_json(&[
        "project",
        "edit-points",
        s(&first),
        "--data-directory",
        "Data01",
        "--spec",
        s(&add),
        "--to",
        s(&root),
    ]);
    let points = snet_protocol::project::parse_station_directory(&root, 0, None)
        .unwrap()
        .points;
    let id = |name: &str| points.iter().find(|p| p.tag == name).unwrap().packed_index;
    synthetic_program(&root);
    let original = fs::read(root.join("Data01/apu/CtrlPrjSrc.iec")).unwrap();
    let write_gate = |station: &str, negated: u8| {
        let folder = root.join(station).join("apu");
        fs::create_dir_all(&folder).unwrap();
        let mut bytes = original[..32].to_vec();
        let body = std::str::from_utf8(&original[32..]).unwrap();
        let record = format!(
            concat!(
                "{{31|6|0|1|22|-1|1|0|\"\"|0|10|20|-1|-1|-1|-1|\"\"|2|1|",
                "0|0|1|-1|5|1|\"\"|0|0|2|{}|3|0|\"\"|",
                "0|{}|2|{}|\"\"|-1|0|0}}\r\n"
            ),
            id("ALPHA"),
            negated,
            id("BETA")
        );
        bytes.extend_from_slice(
            body.replace(
                "VAR_INPUT",
                &format!("{}VAR_INPUT", record.replace('|', "\u{1}")),
            )
            .as_bytes(),
        );
        fs::write(
            folder.join("CtrlPrjSrc.iec.hash"),
            crc32::ieee(&bytes).to_le_bytes(),
        )
        .unwrap();
        fs::write(folder.join("CtrlPrjSrc.iec"), bytes).unwrap();
    };
    write_gate("Data01", 0);
    write_gate("Data02", 0);
    let original = snapshot(&root);
    let output = dir.join("cases");
    let cmd = ["apu", "generate-tests", s(&root)];
    let preview = run_json(&cmd);
    assert_eq!(preview["mode"], "preview");
    assert_eq!(preview["suites"], 2, "{preview}");
    assert_eq!(
        run_json(&[&cmd[..], &["--data-directory", "Data02", "--pou", "CALC"]].concat())["suites"],
        1
    );
    assert!(!run(&[&cmd[..], &["--out", s(&root.join("tests"))]].concat()).0);
    let export = [&cmd[..], &["--out", s(&output)]].concat();
    let report = run_json(&export);
    assert_eq!(report["mode"], "written");
    let saved = snapshot(&output);
    assert!(!run(&export).0);
    let file = output.join("Data02/program-0001.json");
    assert!(fs::read_to_string(&file).unwrap().contains("OTHER_OUT"));
    let check = [
        "apu",
        "test",
        s(&root),
        s(&file),
        "--data-directory",
        "Data02",
    ];
    assert!(run(&check).0);
    assert!(
        !run(&[
            "apu",
            "test",
            s(&root),
            s(&file),
            "--data-directory",
            "Data01"
        ])
        .0
    );
    assert_eq!(snapshot(&root), original);
    let verify = || {
        Command::new(env!("CARGO_BIN_EXE_snet"))
            .env("SNET_APU_TEST_DIR", &output)
            .args(["--output", "json", "project", "verify", s(&root)])
            .output()
            .unwrap()
    };
    let initial = verify();
    let decode = |o: &std::process::Output| serde_json::from_slice::<Value>(&o.stdout).unwrap();
    let ok = decode(&initial);
    assert_eq!(
        ok["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["kind"] == "apu_test" && c["status"] == "pass")
            .count(),
        2,
        "{ok}"
    );
    write_gate("Data02", 1);
    assert!(!run(&check).0);
    let changed = verify();
    let report = decode(&changed);
    assert!(!changed.status.success());
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "apu_test"
                && c["detail"]["station"] == "Data02"
                && c["status"] == "fail"),
        "{report}"
    );
    assert_eq!(snapshot(&output), saved);
    fs::remove_dir_all(dir).unwrap();
}

fn empty_point_table(base: &Path) {
    let rdb = base.join("Data01/rdb");
    fs::create_dir_all(&rdb).unwrap();
    for (name, len, crc) in [
        ("base", 76, true),
        ("curinfo", 76 + 4 * 8192, false),
        ("info", 72, false),
        ("dev_v1", 72, true),
        ("dev", 72, true),
        ("alarm", snet_protocol::alarm_config::ALARM_DB_HEADER, true),
        ("dgrp", 72, false),
    ] {
        let mut bytes = vec![0u8; len];
        if name == "dev_v1" {
            bytes[20] = 2
        }
        fs::write(rdb.join(format!("{name}.db")), &bytes).unwrap();
        if crc {
            fs::write(
                rdb.join(format!("{name}_c.db")),
                crc32::ieee(&bytes).to_le_bytes(),
            )
            .unwrap();
        }
    }
}

#[test]
fn batch_preview_and_delivery_preserve_the_original() {
    let dir = workspace();
    let base = new_project(&dir);
    empty_point_table(&base);
    write_hdb_cfg(&base.join("Data63"));
    write_design_io(&base.join("Data01"));
    fs::write(base.join("links.txt"), b"LV01.AV LV010.AV").unwrap();
    let before = snapshot(&base);
    let spec = write_spec(
        &dir,
        "plan.json",
        r#"{"kind":"batch","steps":[
      {"kind":"points","station":"Data01","spec":{"add_points":[{"tag":"LV01","type":"float"}]}},
      {"kind":"points","station":"Data01","spec":{"set_points":[{"tag":"LV01","rename":"LV02"}]}},
      {"kind":"history","steps":[{"hdb":{"op":"add_period","seconds":60}}]},
      {"kind":"hardware","station":"Data01","ops":[{"op":"add_module","slot":2,"board_type":6,"terminal":17,"redundancy":"single","cabinet_position":3,"poll_time":100}]}
    ]}"#,
    );
    let args = ["project", "batch", s(&base), "--spec", s(&spec)];
    let preview = run_json(&args);
    assert_eq!(preview["mode"], "preview");
    assert_eq!(preview["old_tags"], serde_json::json!(["LV01"]));
    assert_eq!(preview["residuals"]["count"], 1);
    assert_eq!(preview["steps"].as_array().unwrap().len(), 4);
    assert!(preview["verification"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == "audit"));
    assert_eq!(snapshot(&base), before);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    let out = dir.join("delivery");
    let mut export = args.to_vec();
    export.extend(["--to", s(&out)]);
    let report = run_json(&export);
    assert_eq!(report["mode"], "written");
    assert_eq!(snapshot(&out.join("backup")), before);
    assert_ne!(snapshot(&out.join("modified")), before);
    assert_eq!(snapshot(&base), before);
    let saved: Value = serde_json::from_slice(&fs::read(out.join("diff.json")).unwrap()).unwrap();
    assert_eq!(saved["files"], report["files"]);
    assert_eq!(saved["verification"], report["verification"]);
    assert!(saved["manual_review"].as_array().unwrap().len() >= 4);
    assert!(saved["integrity"]["after"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == "rdb_crc32" && c["status"] == "pass"));
    assert!(fs::read_to_string(out.join("变更记录.md"))
        .unwrap()
        .contains("人工复核清单"));
    assert!(!run(&export).0);
    assert!(
        !run(&[
            "project",
            "batch",
            s(&base),
            "--spec",
            s(&spec),
            "--to",
            s(&base.join("inside"))
        ])
        .0
    );
    assert_eq!(snapshot(&base), before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn batch_rejects_nested_or_failed_steps_without_publishing() {
    let dir = workspace();
    let base = new_project(&dir);
    write_hdb_cfg(&base.join("Data63"));
    let before = snapshot(&base);
    let out = dir.join("delivery");
    for body in [
        r#"{"steps":[]}"#,
        r#"{"steps":[{"kind":"batch","steps":[]}]}"#,
        r#"{"steps":[{"kind":"history","steps":[{"hdb":{"op":"add_period","seconds":60}}]},{"kind":"points","station":"../other","spec":{}}]}"#,
    ] {
        let spec = write_spec(&dir, "fail.json", body);
        let (ok, _, err) = run(&[
            "project",
            "batch",
            s(&base),
            "--spec",
            s(&spec),
            "--to",
            s(&out),
        ]);
        assert!(!ok && !out.exists());
        if body.contains("history") {
            assert!(err.contains("step 2"), "{err}")
        }
        assert_eq!(snapshot(&base), before);
    }
    fs::remove_dir_all(dir).unwrap();
}
