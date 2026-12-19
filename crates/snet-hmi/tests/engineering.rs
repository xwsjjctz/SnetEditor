use axum::{
    body::{to_bytes, Body},
    http::Request,
    Router,
};
use serde_json::{json, Value};
use snet_engineering::project::ops::{plan_new, write_plan, NewProject};
use snet_hmi::{
    core::Capability,
    testing::{memory_pool, synthetic_registry, FixedPrincipal},
    HmiConfig, HmiState,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tower::ServiceExt;
use uuid::Uuid;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn source() -> Temp {
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    let project = dir.join("src");
    let plan = plan_new(
        &NewProject {
            name: "Demo".into(),
            comment: String::new(),
            template: None,
        },
        &project,
    )
    .unwrap();
    write_plan(&plan, None, &project).unwrap();
    Temp(dir)
}
async fn app(dir: &Path, cap: Capability, export: Option<PathBuf>) -> Router {
    let fixed = dir.join("sample.snetcap");
    let cfg = HmiConfig {
        engineering_capture: fixed.is_file().then(|| fixed.clone()),
        engineering_baseline: fixed.is_file().then(|| dir.join("src")),
        project: Some(dir.join("src")),
        engineering_exports: export,
        authenticator_override: Some(Arc::new(FixedPrincipal::session("test", &[cap]))),
        ..Default::default()
    };
    let state = HmiState::start_with_registry(cfg, memory_pool().await, synthetic_registry(), None)
        .await
        .unwrap();
    snet_hmi::router(state)
}
async fn call(app: &Router, name: &str, body: Value, status: u16) -> Value {
    let request = Request::builder()
        .uri(format!("/engineering/{name}"))
        .header("content-type", "application/json");
    let req = if body.is_null() {
        request.body(Body::empty())
    } else {
        request.method("POST").body(Body::from(body.to_string()))
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let code = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        code.as_u16(),
        status,
        "{name}: {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}
fn rename() -> Value {
    json!({"kind":"station","action":{"rename_project":{"name":"Copy"}}})
}

#[tokio::test]
async fn permissions_and_default_no_export() {
    let dir = source();
    let viewer = app(&dir.0, Capability::View, None).await;
    call(&viewer, "projects", Value::Null, 403).await;
    call(&viewer, "preview", rename(), 403).await;
    let eng = app(&dir.0, Capability::Engineering, None).await;
    call(
        &eng,
        "preview",
        json!({"kind":"points","station":"../Data01","spec":{}}),
        400,
    )
    .await;
    call(
        &eng,
        "preview",
        json!({"kind":"new","name":"Demo","target":"ignored"}),
        400,
    )
    .await;
    let p = call(&eng, "preview", rename(), 200).await;
    assert_eq!(p["export_enabled"], false);
    call(
        &eng,
        "copies",
        json!({"preview_id":p["preview_id"],"confirm":true}),
        503,
    )
    .await;
}

#[tokio::test]
async fn only_latest_preview_can_export_once_into_a_new_directory() {
    let dir = source();
    let eng = app(&dir.0, Capability::Engineering, Some(dir.0.clone())).await;
    let original = fs::read(dir.0.join("src/ProjectCfg.cfg")).unwrap();
    assert_eq!(
        call(&eng, "projects", Value::Null, 200).await["name"],
        "Demo"
    );
    call(&eng, "checks", Value::Null, 200).await;
    let old = call(&eng, "preview", rename(), 200).await;
    let p = call(&eng, "preview", rename(), 200).await;
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    call(
        &eng,
        "copies",
        json!({"preview_id":old["preview_id"],"confirm":true}),
        409,
    )
    .await;
    call(
        &eng,
        "copies",
        json!({"preview_id":p["preview_id"],"confirm":false}),
        400,
    )
    .await;
    let request = json!({"preview_id":p["preview_id"],"confirm":true});
    let copy = call(&eng, "copies", request.clone(), 200).await;
    assert!(copy["verification"]["changed_files"].as_u64().unwrap() > 0);
    assert!(copy["report"].is_array());
    call(&eng, "copies", request, 409).await;
    let out = dir.0.join(copy["copy_id"].as_str().unwrap());
    assert_eq!(
        snet_engineering::project::load::load_snapshot(&out)
            .unwrap()
            .config
            .name,
        "Copy"
    );
    assert_eq!(
        original,
        fs::read(dir.0.join("src/ProjectCfg.cfg")).unwrap()
    );
}

#[tokio::test]
async fn rejects_export_inside_source() {
    let dir = source();
    let eng = app(&dir.0, Capability::Engineering, Some(dir.0.join("src"))).await;
    let p = call(&eng, "preview", rename(), 200).await;
    call(
        &eng,
        "copies",
        json!({"preview_id":p["preview_id"],"confirm":true}),
        400,
    )
    .await;
}

#[test]
fn change_formats_are_path_free() {
    use snet_engineering::service::Change;
    for req in [
        json!({"kind":"new","name":"Demo"}),
        rename(),
        json!({"kind":"points","station":"Data01","spec":{"add_groups":["Test"]}}),
        json!({"kind":"hardware","station":"Data01","ops":[{"op":"change_board","slot":2,"board_type":1}]}),
        json!({"kind":"program","station":"Data01","spec":{"pou":"Demo","ops":[{"op":"set_input","block":1,"pin":2,"value":1}]}}),
        json!({"kind":"structure","station":"Data01","spec":{"ops":[{"op":"rename_pou","from":"A","to":"B"}]}}),
        json!({"kind":"history","steps":[{"hdb":{"op":"add_period","seconds":30}}]}),
        json!({"kind":"pictures","ops":[{"add_group":{"parent":"Root","name":"Group"}}]}),
        json!({"kind":"pictures","ops":[{"op":"set_popup_target","picture":"Main","object":42,"event":"left_click","from":"Old","target":"New"},{"op":"set_link","picture":"Main","object":42,"prop":120,"expression":"LV02.AV"}]}),
    ] {
        serde_json::from_value::<Change>(req.clone()).unwrap_or_else(|e| panic!("{req}: {e}"));
    }
}

#[tokio::test]
async fn diagnostics_require_session_capability_and_server_selected_inputs() {
    let dir = source();
    let viewer = app(&dir.0, Capability::View, None).await;
    call(&viewer, "capture-summary", Value::Null, 403).await;
    call(&viewer, "project-snapshot", json!({}), 403).await;
    let eng = app(&dir.0, Capability::Engineering, None).await;
    call(&eng, "project-diff", Value::Null, 404).await;
    call(&eng, "capture-summary", Value::Null, 404).await;
    call(
        &eng,
        "motor-diagnosis",
        json!({"tag":"P01","use_capture":true}),
        404,
    )
    .await;
    call(
        &eng,
        "pid-analysis",
        json!({"station":63,"tag":"LV01"}),
        400,
    )
    .await;
    call(
        &eng,
        "history-plot",
        json!({"points":["A"],"data":"../Data01"}),
        400,
    )
    .await;
    call(&eng, "project-snapshot", json!({"tag":"A"}), 400).await;
    let req = Request::post("/engineering/motor-diagnosis")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"tag":"P01","capture":"../sample.snetcap"}"#))
        .unwrap();
    assert_eq!(eng.oneshot(req).await.unwrap().status(), 422);
    snet_protocol::write_capture(dir.0.join("sample.snetcap"), &[]).unwrap();
    let eng = app(&dir.0, Capability::Engineering, None).await;
    assert_eq!(
        call(&eng, "capture-summary", Value::Null, 200).await["records"],
        0
    );
    assert_eq!(
        call(&eng, "project-diff", Value::Null, 200).await["counts"]["added"],
        0
    );
}

#[tokio::test]
async fn batch_requires_a_fresh_preview_and_publishes_exact_reviewed_files() {
    let dir = source();
    let root = dir.0.join("src");
    let his = root.join("Data63/his");
    fs::create_dir_all(&his).unwrap();
    let mut image = vec![0u8; 0x48C + 255 * 36];
    image[0] = 1;
    image[8..12].copy_from_slice(&(-1i32).to_le_bytes());
    image[0x118] = 2;
    fs::write(his.join("hdb.cfg"), &image).unwrap();
    let viewer = app(&dir.0, Capability::View, None).await;
    let eng = app(&dir.0, Capability::Engineering, Some(dir.0.clone())).await;
    let plan = json!({"kind":"batch","steps":[{"kind":"history","steps":[{"hdb":{"op":"add_period","seconds":60}}]}]});
    call(&viewer, "preview", plan.clone(), 403).await;
    let p = call(&eng, "preview", plan.clone(), 200).await;
    assert!(!p.to_string().contains("snet-batch-"));
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    fs::write(root.join("changed.txt"), b"changed").unwrap();
    call(
        &eng,
        "copies",
        json!({"preview_id":p["preview_id"],"confirm":true}),
        400,
    )
    .await;
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    let p = call(&eng, "preview", plan, 200).await;
    let req = json!({"preview_id":p["preview_id"],"confirm":true});
    let copy = call(&eng, "copies", req.clone(), 200).await;
    assert_eq!(copy["report"], p["report"]);
    let out = dir.0.join(copy["copy_id"].as_str().unwrap());
    let report: Value = serde_json::from_slice(&fs::read(out.join("diff.json")).unwrap()).unwrap();
    assert_eq!(report, p["report"]);
    assert_eq!(
        fs::read(out.join("backup/Data63/his/hdb.cfg")).unwrap(),
        image
    );
    assert_ne!(
        fs::read(out.join("modified/Data63/his/hdb.cfg")).unwrap(),
        image
    );
    assert_eq!(fs::read(his.join("hdb.cfg")).unwrap(), image);
    call(&eng, "copies", req, 409).await;
}

#[tokio::test]
async fn batch_edits_algorithm_and_popup_on_the_same_copy() {
    use snet_protocol::{
        crc32::ieee,
        picture_edit::{build, events_to_lines, PicProjectFile},
        project_files::{new_container, plain_of, OsRandom},
    };
    let dir = source();
    let root = dir.0.join("src");
    let apu = root.join("Cfg/apu");
    fs::create_dir_all(&apu).unwrap();
    let mut source = b"4.1.20220317".to_vec();
    source.resize(32, 0);
    let body = concat!(
        "\r\nCONFIGURATION Demo \r\n",
        "{6|50|0|4|0|\"\"|0|\"\"|\"\"|\"\"|0|1|0|0|0|1|2|0}",
        "END_CONFIGURATION\r\n\r\nFUNCTION_BLOCK DemoBlock \r\n",
        "{11|2097153|4|0|0|1.0000|10|-1|-1|0|0|0}",
        "{12|0|0|\"\"|\"\"|0|0|0|0|\"\"|-1|0|\"FFFFFFFFFFFFFFFF\"|0|5|5}",
        "\r\nVAR_INPUT\r\nEND_VAR\r\n\r\nEND_FUNCTION_BLOCK\r\n"
    );
    source.extend_from_slice(body.replace('|', "\u{1}").as_bytes());
    let wrap = |bytes: &[u8]| new_container(bytes, &mut OsRandom).unwrap();
    for (file, bytes) in [
        ("CtrlPrjSrc.iec", wrap(&source)),
        (
            "ArithID.def",
            snet_apu::arithdef::ArithDef::empty().to_bytes(),
        ),
    ] {
        fs::write(apu.join(format!("{file}.hash")), ieee(&bytes).to_le_bytes()).unwrap();
        fs::write(apu.join(file), bytes).unwrap();
    }
    let pic = root.join("Data63/pic");
    fs::create_dir_all(&pic).unwrap();
    let groups="[Root*0]\r\nMain=42|0||0|0|200|150|0|1|0|0\r\nNew=99|1||0|0|200|150|0|2|0|0\r\n[<Root*0>]\r\n";
    fs::write(
        pic.join("PicGroup.cfg"),
        wrap(groups.replace('|', "\u{1}").as_bytes()),
    )
    .unwrap();
    let settings = PicProjectFile {
        general: vec!["0".into(); 8],
        order: vec!["Main".into()],
        user: vec![],
    };
    fs::write(pic.join("PicProject.cfg"), wrap(&settings.to_bytes())).unwrap();
    let actions = events_to_lines(&[build::left_down(vec![build::open_picture("Old")])]).join("\n");
    for (name, id) in [("Main", 42), ("New", 99)] {
        let events = if id == 42 { actions.as_str() } else { "" };
        let text=format!("<sfz>\n0\n</sfz>\n<O>\n1001\n<Ps>\n<P>\n7\n192\n0\n3\n0\n1\n0\n{id}\n</P>\n</Ps>\n<Es>\n{events}\n</Es>\n</O>\n");
        fs::write(pic.join(format!("{name}.pic")), wrap(text.as_bytes())).unwrap();
    }
    let eng = app(&dir.0, Capability::Engineering, Some(dir.0.clone())).await;
    let standalone=call(&eng,"preview",json!({"kind":"pictures","ops":[
        {"op":"set_popup_target","picture":"Main","object":42,"event":"left_down","from":"Old","target":"New"}
    ]}),200).await;
    let path = pic.join("New.pic");
    let original = fs::read(&path).unwrap();
    let mut modified = String::from_utf8(plain_of(&original).unwrap()).unwrap();
    modified = modified.replace("\n99\n", "\n98\n");
    fs::write(&path, wrap(modified.as_bytes())).unwrap();
    call(
        &eng,
        "copies",
        json!({"preview_id":standalone["preview_id"],"confirm":true}),
        400,
    )
    .await;
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    fs::write(&path, original).unwrap();
    let p=call(&eng,"preview",json!({"kind":"batch","steps":[
        {"kind":"structure","station":"Cfg","spec":{"ops":[{"op":"rename_pou","from":"DemoBlock","to":"OtherBlock"}]}},
        {"kind":"pictures","ops":[{"op":"set_popup_target","picture":"Main","object":42,"event":"left_down","from":"Old","target":"New"}]}
    ]}),200).await;
    let copy = call(
        &eng,
        "copies",
        json!({"preview_id":p["preview_id"],"confirm":true}),
        200,
    )
    .await;
    let out = dir
        .0
        .join(copy["copy_id"].as_str().unwrap())
        .join("modified");
    assert_eq!(copy["report"]["verification"]["status"], "pending");
    let text =
        |p: &Path| String::from_utf8_lossy(&plain_of(&fs::read(p).unwrap()).unwrap()).into_owned();
    assert!(text(&out.join("Cfg/apu/CtrlPrjSrc.iec")).contains("FUNCTION_BLOCK OtherBlock"));
    assert!(text(&out.join("Data63/pic/Main.pic")).contains("\"New\""));
    assert!(text(&pic.join("Main.pic")).contains("\"Old\""));
    assert!(text(&apu.join("CtrlPrjSrc.iec")).contains("FUNCTION_BLOCK DemoBlock"));
}
