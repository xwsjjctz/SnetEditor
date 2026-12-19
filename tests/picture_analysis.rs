//! Synthetic drawings only. Exercise the CLI boundary including paths, joins and exports.
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn property(id: u32, value: impl std::fmt::Display) -> String {
    format!("<P>\n7\n{id}\n1\n0\n0\n30\n0\n{value}\n</P>\n")
}
fn shape(id: u32, x: i32, y: i32, scale: i32, color: u32, tag: &str) -> String {
    let props = [
        (192, id as i32),
        (1, x),
        (2, y),
        (3, 40 * scale),
        (4, 20 * scale),
    ]
    .into_iter()
    .map(|(id, v)| property(id, v))
    .collect::<String>();
    let link = if tag.is_empty() {
        String::new()
    } else {
        format!("\n<L>\n5\n\"{tag}.AV\"\n2\n0\n\"\"\n0\n</L>")
    };
    format!("<O>\n11\n<Ps>\n{props}<P>\n7\n28\n1\n0\n0\n30\n0\n{color}{link}\n</P>\n</Ps>\n</O>\n")
}
fn drawing(children: &str) -> String {
    format!(
        "<O>\n1001\n<Ps>\n{}{}{}</Ps>\n{children}</O>\n",
        property(192, 900),
        property(3, 800),
        property(4, 600)
    )
}
fn put(project: &Path, name: &str, data: &str) {
    let path = project.join("Data63/pic");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join(format!("{name}.pic")), data).unwrap();
}
fn cli(args: &[&str], success: bool) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_snet"))
        .args(args)
        .args(["--output", "json"])
        .output()
        .unwrap();
    assert_eq!(
        result.status.success(),
        success,
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    if !success {
        return Value::Null;
    }
    serde_json::from_slice(&result.stdout).unwrap()
}
fn fixture() -> Fixture {
    Fixture(std::env::temp_dir().join(format!("snet-survey-{}", uuid::Uuid::new_v4())))
}

fn line(id: i32, ends: [i32; 4], style: i32) -> String {
    let props = [
        (192, id),
        (80, style),
        (1000, ends[0]),
        (1001, ends[1]),
        (1002, ends[2]),
        (1003, ends[3]),
    ]
    .into_iter()
    .map(|(id, v)| property(id, v))
    .collect::<String>();
    format!("<O>\n1\n<Ps>\n{props}</Ps>\n</O>\n")
}

#[test]
fn pipe_crossings_are_not_connections_and_graph_candidates_are_optional() {
    let tmp = fixture();
    let project = tmp.0.join("CS01");
    let p = project.to_str().unwrap();
    let source = drawing(
        &(line(1, [0, 50, 100, 50], 10)
            + &line(2, [50, 10, 50, 90], 10)
            + &line(3, [75, 10, 75, 50], 10)
            + &line(4, [100, 50, 130, 50], 1)),
    );
    put(&project, "Main", &source);
    let topology = cli(&["pic", "topology", p, "--picture", "Data63/Main"], true);
    assert_eq!(topology["pipes"].as_array().unwrap().len(), 3);
    assert_eq!(topology["connections"].as_array().unwrap().len(), 1);
    assert_eq!(topology["crossings"].as_array().unwrap().len(), 1);
    assert_eq!(topology["connections"][0]["direction"], "unknown");
    let dot = tmp.0.join("graph.dot");
    let graph = cli(
        &[
            "process",
            "graph",
            p,
            "--picture",
            "Data63/Main",
            "--object",
            "1",
            "--depth",
            "1",
            "--out",
            dot.to_str().unwrap(),
        ],
        true,
    );
    assert_eq!(graph["coverage"]["indexed"], false);
    let edges = graph["edges"].as_array().unwrap();
    assert_eq!(
        edges
            .iter()
            .filter(|e| e["kind"] == "pipe_contact" && e["status"] == "candidate")
            .count(),
        1
    );
    assert!(fs::read_to_string(&dot).unwrap().contains("dir=none"));
    let only = cli(&["process", "graph", p, "--no-candidates"], true);
    assert!(only["edges"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["kind"] != "pipe_contact"));
    cli(
        &[
            "process",
            "graph",
            p,
            "--picture",
            "Data63/Main",
            "--object",
            "4",
            "--depth",
            "0",
        ],
        true,
    );
    cli(
        &[
            "pic",
            "topology",
            p,
            "--picture",
            "Data63/Main",
            "--tolerance",
            "NaN",
        ],
        false,
    );
}

#[test]
fn previews_templates_and_annotations_do_not_change_a_drawing() {
    let tmp = fixture();
    let project = tmp.0.join("CS01");
    let p = project.to_str().unwrap();
    let first = shape(11, 10, 10, 1, 255, "M").replace(
        "</L>",
        "<r_st>\n9\n1\n3\n2\n0\n0\n255\n1\n1\n65280\n</r_st>\n</L>",
    );
    let source = drawing(&(first + &shape(12, 60, 10, 1, 128, "")));
    put(&project, "Main", &source);
    fs::write(project.join("ProjectCfg.cfg"), vec![0u8; 800]).unwrap();
    let spec = tmp.0.join("states.json");
    let html = tmp.0.join("states.html");
    let template = tmp.0.join("template.json");
    let params = tmp.0.join("params.json");
    let knowledge = tmp.0.join("knowledge.json");
    fs::write(
        &spec,
        json!({"scenarios":[{"name":"test","points":{"M.AV":1}},{"name":"missing","points":{}}]})
            .to_string(),
    )
    .unwrap();
    let review = [
        "pic",
        "preview",
        p,
        "--picture",
        "Data63/Main",
        "--scenarios",
        spec.to_str().unwrap(),
        "--out",
        html.to_str().unwrap(),
    ];
    let r = cli(&review, true);
    assert_eq!(r["scenarios"][0]["applied"].as_array().unwrap().len(), 1);
    assert_eq!(r["scenarios"][1]["unknown"].as_array().unwrap().len(), 1);
    cli(&review, false);
    let clusters = cli(&["pic", "clusters", p, "--picture", "Data63/Main"], true);
    assert_eq!(clusters["clusters"][0]["member_paths"], json!(["0/1"]));
    let init = [
        "process",
        "knowledge",
        "init",
        p,
        "--out",
        knowledge.to_str().unwrap(),
    ];
    cli(&init, true);
    cli(&init, false);
    cli(
        &[
            "process",
            "knowledge",
            "init",
            p,
            "--out",
            project.join("test.json").to_str().unwrap(),
        ],
        false,
    );
    let mut doc: Value = serde_json::from_slice(&fs::read(&knowledge).unwrap()).unwrap();
    doc["confirmations"] = json!([{"from":{"picture":"Data63/Main","object":11},"to":{"picture":"Data63/Main","object":12},"relation":"feeds","note":"Synthetic relation"}]);
    fs::write(&knowledge, doc.to_string()).unwrap();
    let check = [
        "process",
        "knowledge",
        "check",
        p,
        "--knowledge",
        knowledge.to_str().unwrap(),
    ];
    assert_eq!(cli(&check, true)["valid"].as_array().unwrap().len(), 1);
    let graph = cli(
        &[
            "process",
            "graph",
            p,
            "--knowledge",
            knowledge.to_str().unwrap(),
            "--no-candidates",
        ],
        true,
    );
    assert!(graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "feeds" && e["status"] == "user_confirmed"));
    let extract = [
        "pic",
        "template",
        "extract",
        p,
        "--picture",
        "Data63/Main",
        "--object",
        "11",
        "--out",
        template.to_str().unwrap(),
    ];
    assert_eq!(cli(&extract, true)["object"], 11);
    fs::write(&params, r#"{"dx":100,"dy":0,"values":{}}"#).unwrap();
    let plan = [
        "pic",
        "template",
        "plan",
        p,
        "--template",
        template.to_str().unwrap(),
        "--params",
        params.to_str().unwrap(),
    ];
    assert_eq!(cli(&plan, true)["preview_only"], true);
    assert_eq!(
        fs::read_to_string(project.join("Data63/pic/Main.pic")).unwrap(),
        source
    );
    // An identical drawing in another project root cannot inherit approvals or templates.
    let other = tmp.0.join("CS02");
    put(&other, "Main", &source);
    fs::write(other.join("ProjectCfg.cfg"), vec![0u8; 800]).unwrap();
    let mut foreign_plan = plan;
    foreign_plan[3] = other.to_str().unwrap();
    let mut foreign_check = check;
    foreign_check[3] = other.to_str().unwrap();
    cli(&foreign_plan, false);
    cli(&foreign_check, false);
    let stale_graph = cli(
        &[
            "process",
            "graph",
            foreign_check[3],
            "--knowledge",
            knowledge.to_str().unwrap(),
        ],
        true,
    );
    assert_eq!(
        stale_graph["knowledge_rejected"][0]["reason"],
        "root_mismatch"
    );
    assert!(!stale_graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["status"] == "user_confirmed"));
    put(&project, "Main", &source.replace("M.AV", "N.AV"));
    cli(&check, false);
    cli(&plan, false);
}

#[test]
fn surveys_are_scoped_and_geometry_does_not_imply_shared_bindings() {
    let base = fixture();
    let a = base.0.join("CS01");
    let b = base.0.join("CS02");
    let (p, q) = (a.to_str().unwrap(), b.to_str().unwrap());
    let first = drawing(&shape(11, 10, 30, 1, 255, "M001_FB"));
    put(&a, "Main", &first);
    put(
        &a,
        "Second",
        &drawing(&shape(27, 210, 120, 2, 65280, "B02_YX")),
    );
    put(&a, "Broken", "not a picture");
    put(
        &b,
        "Main",
        &drawing(&shape(11, 30, 30, 1, 16711680, "P_RUN")),
    );
    let profile = cli(&["project", "profile", p], true);
    assert_eq!(profile["coverage"]["pictures"], 2);
    assert_eq!(profile["stations"][0]["station"], "Data63");
    assert!(profile["coverage"]["warnings"]
        .to_string()
        .contains("Broken"));
    assert_eq!(
        cli(&["project", "profile", q], true)["stations"][0]["colors"]["fill"]["items"][0]["raw"],
        16711680
    );
    let list = cli(&["pic", "patterns", p, "--examples", "1"], true);
    let row = &list["patterns"][0];
    assert_eq!(row["count"], 2);
    assert_eq!(row["omitted"], 1);
    let id = row["pattern"].as_str().unwrap();
    assert_eq!(cli(&["pic", "patterns", q], true)["patterns"], json!([]));
    let local = cli(
        &[
            "pic",
            "patterns",
            p,
            "--picture",
            "Data63/Main",
            "--min-count",
            "1",
        ],
        true,
    );
    assert_eq!(local["patterns"][0]["pattern"], id);
    let similar = cli(
        &[
            "pic",
            "similar",
            p,
            "--picture",
            "Data63/Main",
            "--object",
            "11",
        ],
        true,
    );
    assert_eq!(similar["matches"][0]["id"], 27);
    assert_eq!(similar["matches"][0]["picture"], "Data63/Second");
    let bindings = cli(&["pic", "bindings", p, "--pattern", id], true);
    let slots = bindings["slots"].as_array().unwrap();
    assert!(slots
        .iter()
        .any(|v| v["kind"] == "link" && v["state"] == "different"));
    let devices = cli(&["pic", "devices", p], true);
    assert_eq!(devices["count"], 2);
    assert_eq!(devices["candidates"][0]["status"], "candidate");
    let evidence = cli(&["pic", "conventions", p, "--picture", "Data63/Main"], true);
    assert_eq!(
        evidence["pictures"][0]["colors"]["dynamic"]["links"][0]["expression"],
        "M001_FB.AV"
    );
    let svg = base.0.join("atlas.svg");
    let atlas = ["pic", "atlas", p, "--out", svg.to_str().unwrap()];
    cli(&atlas, true);
    cli(&atlas, false);
    let svg = fs::read_to_string(svg).unwrap();
    assert!(svg.contains(id) && svg.contains("data:image/svg+xml"));
    let html = base.0.join("diff.html");
    let diff = [
        "pic",
        "diff",
        p,
        q,
        "--picture",
        "Data63/Main",
        "--out",
        html.to_str().unwrap(),
    ];
    let changes = cli(&diff, true);
    cli(&diff, false);
    assert_eq!(changes["counts"]["modified"], 1);
    let fields = changes["changes"][0]["fields"].as_array().unwrap();
    for name in ["bounds", "links", "prop:7:28"] {
        assert!(fields.iter().any(|f| f["field"] == name));
    }
    assert!(fs::read_to_string(html).unwrap().contains("sandbox=\"\""));
    cli(&["pic", "patterns", p, "--picture", "Data63/Broken"], false);
    assert_eq!(
        fs::read_to_string(a.join("Data63/pic/Main.pic")).unwrap(),
        first
    );
}

#[test]
fn proposed_layout_validates_disjoint_ids_and_preserves_outer_edges() {
    let root = fixture();
    let p = root.0.to_str().unwrap();
    let contents = drawing(
        &(shape(1, 10, 10, 1, 0, "") + &shape(2, 80, 30, 2, 0, "") + &shape(3, 210, 10, 1, 0, "")),
    );
    put(&root.0, "Main", &contents);
    let plan = |mode: &str, ids: &str, ok: bool| {
        cli(
            &[
                "pic",
                "layout",
                p,
                "--picture",
                "Data63/Main",
                "--mode",
                mode,
                "--objects",
                ids,
            ],
            ok,
        )
    };
    let align = plan("top", "1,2,3", true);
    assert_eq!(align["spec"]["ops"][0]["dy"], -20.0);
    let spread = plan("distribute-x", "3,1,2", true);
    assert_eq!(spread["gap"], 40.0);
    assert_eq!(spread["changes"].as_array().unwrap().len(), 1);
    assert_eq!(
        spread["spec"]["ops"][0],
        json!({"op":"move_object","picture":"Main","object":2,"dx":10.0,"dy":0.0})
    );
    assert_eq!(spread["preview_only"], true);
    plan("left", "1,1", false);
    plan("center-y", "900,1", false);
    plan("distribute-y", "1,2,3", false);
    assert_eq!(
        fs::read_to_string(root.0.join("Data63/pic/Main.pic")).unwrap(),
        contents
    );
}
