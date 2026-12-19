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
fn project_config(path: &Path) {
    let mut config = vec![0u8; 800];
    config[28..32].copy_from_slice(b"Demo");
    config[412..416].copy_from_slice(b"CS01");
    config[404 + 148] = 1;
    config[412 + 148..416 + 148].copy_from_slice(b"CS02");
    fs::write(path.join("ProjectCfg.cfg"), config).unwrap();
}

#[test]
fn index_trace_and_audit_keep_station_identity() {
    let path = std::env::temp_dir().join(format!("snet-index-{}", uuid::Uuid::new_v4()));
    station(&path, 1, &["LV01", "LV01_AM", "LV010", "FIQ01", "FICQ01"]);
    station(&path, 2, &["LV01"]);
    project_config(&path);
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
fn picture_scene_queries_keep_spatial_and_binding_evidence_separate() {
    let root = std::env::temp_dir().join(format!("snet-scene-{}", uuid::Uuid::new_v4()));
    station(&root, 1, &["LV01", "LV02"]);
    station(&root, 2, &["LV01"]);
    project_config(&root);
    let dir = root.join("Data63/pic");
    fs::create_dir_all(&dir).unwrap();
    let node = |kind, id, x, tag: &str, children: &str| {
        let mut text = format!("<O>\n{kind}\n<Ps>\n");
        for (prop, value) in [(1, x), (2, 20), (3, 30), (4, 40), (192, id)] {
            text.push_str(&format!("<P>\n7\n{prop}\n{value}\n</P>\n"));
        }
        if !tag.is_empty() {
            text.push_str(&format!(
                "<P>\n7\n28\n0\n<L>\n5\n\"{tag}.AV\"\n</L>\n</P>\n"
            ));
        }
        format!("{text}</Ps>\n{children}</O>\n")
    };
    let group = node(100, 10, 10, "", &node(11, 11, 10, "LV01", ""));
    let data = node(1001, 1, 0, "", &(group + &node(11, 12, 50, "LV02", "")));
    let file = dir.join("P_MAIN.pic");
    fs::write(&file, &data).unwrap();
    let p = root.to_str().unwrap();
    let query = |command: &str, extra: &[&str]| {
        let mut args = vec!["pic", command, p, "--picture", "Data63/P_MAIN"];
        args.extend_from_slice(extra);
        run(&args)
    };
    let scene = query("scene", &[]);
    assert_eq!(scene["objects"][2]["path"], "0/0/0");
    assert_eq!(
        scene["objects"][2]["bounds"],
        serde_json::json!([10.0, 20.0, 30.0, 40.0])
    );
    let hit = query("hit", &["--at", "15,25"]);
    assert_eq!(hit["objects"][0]["id"], 11);
    assert_eq!(hit["objects"][1]["id"], 10);
    let selected = query("select", &["--rect", "10,20,30,40"]);
    assert_eq!(selected["objects"].as_array().unwrap().len(), 2);
    let focus = query("context", &["--at", "15,25"]);
    assert_eq!(focus["evidence"]["points"].as_array().unwrap().len(), 2);
    assert_eq!(focus["nearby"][0]["id"], 12);
    assert_eq!(focus["ancestors"][1]["id"], 10);
    let by_tag = query("context", &["--tag", "LV01", "--station", "1"]);
    assert_eq!(by_tag["evidence"]["points"][0]["station"], 1);
    assert_eq!(by_tag["focus_paths"], focus["focus_paths"]);
    let by_group = query("context", &["--object", "10"]);
    assert_eq!(by_group["objects"].as_array().unwrap().len(), 2);
    let out = root.join("labels.svg");
    let svg = out.to_str().unwrap();
    let annotated = query("annotate", &["--out", svg, "--labels", "link"]);
    assert_eq!(annotated["objects"].as_array().unwrap().len(), 2);
    let original = fs::read_to_string(&out).unwrap();
    assert!(original.contains("data-snet-annotations"));
    for args in [
        vec!["annotate", p, "--picture", "Data63/P_MAIN", "--out", svg],
        vec!["scene", p, "--picture", "Data63/.."],
        vec![
            "select",
            p,
            "--picture",
            "Data63/P_MAIN",
            "--rect",
            "1,2,0,3",
        ],
        vec!["hit", p, "--picture", "Data63/P_MAIN", "--at", "NaN,4"],
        vec![
            "context",
            p,
            "--picture",
            "Data63/P_MAIN",
            "--object",
            "10",
            "--tag",
            "LV01",
        ],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_snet"))
            .arg("pic")
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
    }
    assert_eq!(fs::read_to_string(&out).unwrap(), original);
    assert_eq!(fs::read_to_string(&file).unwrap(), data);
    fs::remove_file(root.join("ProjectCfg.cfg")).unwrap();
    let geometry_only = query("context", &["--object", "11"]);
    assert_eq!(geometry_only["evidence"]["available"], false);
    assert_eq!(geometry_only["objects"][0]["id"], 11);
    fs::remove_dir_all(root).unwrap();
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
