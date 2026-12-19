//! Exercise the actual CLI with two synthetic stations reusing a packed index.
use serde_json::Value;
use std::{fs, path::Path, process::Command};
fn run(args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_snet"))
        .args(args)
        .args(["--output", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
fn station(root: &Path, number: u8, tags: &[&str]) {
    let rdb = root.join(format!("Data{number:02}/rdb"));
    fs::create_dir_all(&rdb).unwrap();
    let mut base = vec![0u8; 76];
    base[0] = number - 1;
    base[8] = tags.len() as u8;
    for (i, tag) in tags.iter().enumerate() {
        let mut point = [0u8; 52];
        point[0] = i as u8;
        point[8..8 + tag.len()].copy_from_slice(tag.as_bytes());
        base.extend(point);
    }
    fs::write(rdb.join("base.db"), base).unwrap();
}
#[test]
fn index_trace_and_audit_keep_station_identity() {
    let path = std::env::temp_dir().join(format!("snet-index-{}", uuid::Uuid::new_v4()));
    station(&path, 1, &["LV01", "LV01_AM", "LV010", "FIQ01", "FICQ01"]);
    station(&path, 2, &["LV01"]);
    let mut config = vec![0u8; 800];
    config[28..32].copy_from_slice(b"Demo");
    config[412..416].copy_from_slice(b"CS01");
    config[404 + 148] = 1;
    config[412 + 148..416 + 148].copy_from_slice(b"CS02");
    fs::write(path.join("ProjectCfg.cfg"), config).unwrap();
    let p = path.to_str().unwrap();
    assert_eq!(run(&["project", "index", p])["points"], 6);
    let trace = run(&["trace", p, "--tag", "lv01"]);
    assert_eq!(trace["points"].as_array().unwrap().len(), 3);
    let trace = run(&["trace", p, "--tag", "lv01", "--station", "1"]);
    assert_eq!(trace["points"].as_array().unwrap().len(), 1);
    assert_eq!(trace["points"][0]["point"]["station"], 1);
    let audit = run(&["project", "audit", p]);
    assert_eq!(audit["issues"][0]["rule"], "similar-tags");
    assert_eq!(
        run(&["project", "audit", p, "--station", "1"])["issue_count"],
        0
    );
    assert_eq!(
        run(&["pic", "find", p, "--tag", "LV01"])["references"],
        serde_json::json!([])
    );
    let mut cache = vec![0u8; 76];
    cache.extend_from_slice(&12.5f32.to_le_bytes());
    fs::write(path.join("Data01/rdb/curinfo.db"), cache).unwrap();
    let snap = run(&[
        "project",
        "snapshot",
        p,
        "--station",
        "0",
        "--point",
        "LV01",
    ]);
    assert_eq!(snap["live_verified"], false);
    assert_eq!(snap["stations"][0]["points"][0]["value"], 12.5);
    assert!(snap["stations"][0]["modified_ms"].is_number());
    assert_eq!(
        run(&["project", "snapshot", p, "--station", "1"])["stations"][0]["available"],
        false
    );
    let diff = run(&["project", "diff", p, p]);
    assert_eq!(diff["counts"]["modified"], 0);
    let cap = path.join("empty.snetcap");
    snet_protocol::write_capture(&cap, &[]).unwrap();
    assert_eq!(
        run(&["capture", "summary", cap.to_str().unwrap()])["records"],
        0
    );
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn advertised_commands_parse_help() {
    let version = run(&["version", "--json"]);
    assert_eq!(version["schema_version"], 1);
    for name in version["capabilities"].as_array().unwrap() {
        let output = Command::new(env!("CARGO_BIN_EXE_snet"))
            .args(name.as_str().unwrap().split('.'))
            .arg("--help")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            name,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
