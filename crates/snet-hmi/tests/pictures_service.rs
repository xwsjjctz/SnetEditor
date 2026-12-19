//! Picture service tests on a synthetic project: model, state evaluation, event resolution.

#[path = "pictures_support.rs"]
mod support;

use serde_json::{json, Value};
use snet_hmi::{
    core::TagRegistry, pictures::PictureService, testing::synthetic_registry, HmiConfig,
};
use std::{collections::HashMap, sync::Arc};
use support::*;

async fn make_service(project: &TempProject, live: FakeLive) -> Arc<PictureService> {
    let config = HmiConfig {
        project: Some(project.root.clone()),
        ..HmiConfig::default()
    };
    let registry: TagRegistry = synthetic_registry();
    PictureService::start(
        &config,
        Arc::new(registry),
        Arc::new(live),
        Arc::new(FakeSymbols),
    )
    .await
    .expect("start")
}

fn find<'a>(nodes: &'a Value, id: &str) -> Option<&'a Value> {
    nodes.as_array()?.iter().find_map(|node| {
        if node["id"] == id {
            Some(node)
        } else {
            find(&node["children"], id)
        }
    })
}

fn model(service: &PictureService, name: &str) -> Value {
    serde_json::from_slice(&service.picture(name).expect("picture").body).expect("json")
}

#[tokio::test]
async fn lists_the_picture_project() {
    let project = build_project();
    let service = make_service(&project, FakeLive::default()).await;
    let list = service.list().unwrap();
    assert_eq!(list["available"], true);
    assert_eq!(list["startup"], "Main");
    assert_eq!(list["order"], json!(["Main"]));
    let pictures = list["pictures"].as_array().unwrap();
    assert_eq!(pictures.len(), 3);
    assert_eq!(pictures[0]["name"], "Main");
    assert_eq!(pictures[0]["kind"], "main");
    assert_eq!(pictures[0]["width"], 800);
    assert_eq!(pictures[0]["group"], "Root");
    assert_eq!(pictures[0]["id"], 1);
    assert_eq!(pictures[1]["kind"], "popup");
    assert_eq!(pictures[1]["height"], 380);
    assert_eq!(pictures[0]["file"], true);
    assert_eq!(pictures[2]["file"], false);
}

#[tokio::test]
async fn no_project_means_an_empty_list() {
    let service = PictureService::start(
        &HmiConfig::default(),
        Arc::new(TagRegistry::default()),
        Arc::new(FakeLive::default()),
        Arc::new(FakeSymbols),
    )
    .await
    .unwrap();
    assert_eq!(service.list().unwrap()["pictures"], json!([]));
    assert_eq!(service.list().unwrap()["available"], false);
    assert_eq!(service.picture("Main").err().unwrap().status, 404);
}

#[tokio::test]
async fn model_resolves_geometry_properties_widgets_and_instances() {
    let project = build_project();
    let service = make_service(&project, FakeLive::default()).await;
    let model = model(&service, "Main");
    assert_eq!(model["canvas"], json!({"width": 800, "height": 600}));
    assert_eq!(model["color_format"], "colorref_bgr");

    // Geometry: stored values stay, omitted x/y/w/h come from the parent (the canvas).
    let rect = find(&model["objects"], "10").unwrap();
    assert_eq!(rect["kind_name"], "rect");
    assert_eq!(
        rect["geometry"],
        json!({"x": 10, "y": 20, "w": 30, "h": 40})
    );
    let label = find(&model["objects"], "11").unwrap();
    assert_eq!(label["geometry"]["w"], 50.0);
    assert_eq!(label["geometry"]["h"], 16.0);
    assert_eq!(label["geometry"]["x"], 0.0);

    // Static properties are typed: numbers stay numbers, quoted text stays text.
    let props = label["props"].as_array().unwrap();
    let text = props.iter().find(|p| p["id"] == 100).unwrap();
    assert_eq!(text["class"], 7);
    assert_eq!(text["value"], "液位");
    assert_eq!(text["value_type"], 4);
    assert_eq!(props.iter().find(|p| p["id"] == 3).unwrap()["value"], 50);

    // Links are typed.
    let link = &rect["links"][0];
    assert_eq!(link["key"], "10/7:24");
    assert_eq!(link["link"]["rule"]["kind"], "linear");
    assert_eq!(link["link"]["script_type"], "single_point");
    assert_eq!(link["items"], json!(["FV1001.AV"]));
    let table = &label["links"][0]["link"]["rule"];
    assert_eq!(table["kind"], "table");
    assert_eq!(table["mode"], "equal");
    assert_eq!(table["entries"][1]["value"], "Level");

    // The gallery instance is expanded: children inherit its geometry and know their binding.
    let gallery = find(&model["objects"], "20").unwrap();
    assert_eq!(gallery["instance"]["tag"], "FV1001");
    assert_eq!(gallery["instance"]["in_registry"], true);
    let ext = gallery["instance"]["ext"].as_array().unwrap();
    assert_eq!(ext.len(), 3);
    assert_eq!(ext[0]["name"], "NAME");
    assert_eq!(ext[0]["value"], "Pump");
    assert_eq!(ext[1]["value"], 65280);
    assert_eq!(ext[2]["dynamic"], true);
    let child = find(&model["objects"], "21").unwrap();
    assert_eq!(
        child["geometry"],
        json!({"x": 100, "y": 100, "w": 60, "h": 60})
    );
    assert_eq!(child["links"][0]["instance_tag"], "FV1001");
    assert_eq!(child["links"][0]["items"], json!([".QS"]));

    // The line end omitted in the file is rebuilt from the angle (90 = towards the top of the
    // screen) and the box height: the start lies 100 below the stored end.
    let line = find(&model["objects"], "30").unwrap();
    assert_eq!(line["line"], json!([50, 400, 50, 300]));

    // .dtx widgets.
    let button = find(&model["objects"], "40").unwrap();
    assert_eq!(button["widget"]["type"], "button");
    assert_eq!(button["widget"]["caption"], "Run");
    assert_eq!(button["widget"]["face_color"], 0x00D2_7619u32);
    let value_box = find(&model["objects"], "41").unwrap();
    assert_eq!(value_box["widget"]["type"], "value_box");
    assert_eq!(value_box["widget"]["tag"], "TI1001");
    assert_eq!(value_box["widget"]["bound_tag"]["name"], "TI1001");
    assert_eq!(value_box["widget"]["bound_tag"]["index"], 12);
    assert_eq!(value_box["widget"]["decimals"], 1);

    // Events are typed with their actions.
    let events = button["events"].as_array().unwrap();
    assert_eq!(events[0]["kind"], "left_down");
    assert_eq!(events[0]["actions"][1]["delay_ms"], 2000);
    assert_eq!(
        events[1]["actions"][0]["op"]["method"]["type"],
        "analog_dialog"
    );
    assert_eq!(events[1]["actions"][1]["op"]["type"], "open_picture");

    // Every object has a unique id.
    fn collect(node: &Value, ids: &mut Vec<String>) {
        ids.push(node["id"].as_str().unwrap().to_owned());
        for child in node["children"].as_array().unwrap() {
            collect(child, ids);
        }
    }
    let mut ids = Vec::new();
    for root in model["objects"].as_array().unwrap() {
        collect(root, &mut ids);
    }
    let unique: std::collections::BTreeSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len());
    assert_eq!(model["stats"]["objects"], ids.len());
}

#[tokio::test]
async fn model_is_cached_and_the_etag_follows_the_file() {
    let project = build_project();
    let service = make_service(&project, FakeLive::default()).await;
    let first = service.picture("Main").unwrap();
    let again = service.picture("Main").unwrap();
    assert!(Arc::ptr_eq(&first, &again), "unchanged files hit the cache");
    assert!(first.etag.starts_with('"') && first.etag.ends_with('"'));

    // Changing the file (new content and length) gives a new model and a new ETag.
    project.write_text(
        "Main.pic",
        &format!("{}\n", main_picture().replace("液位", "液位计")),
    );
    let changed = service.picture("Main").unwrap();
    assert_ne!(changed.etag, first.etag);
    assert!(String::from_utf8_lossy(&changed.body).contains("液位计"));
}

#[tokio::test]
async fn refuses_names_that_leave_the_folder() {
    let project = build_project();
    let service = make_service(&project, FakeLive::default()).await;
    for name in ["..", "../Data01/x", "a/b", "a\\b", ""] {
        let error = service.picture(name).err().unwrap();
        assert!(
            error.status == 400 || error.status == 404,
            "{name}: {}",
            error.status
        );
    }
    assert_eq!(service.picture("Missing").err().unwrap().status, 404);
}

fn state(service: &PictureService, overrides: &[(&str, f64)]) -> Value {
    let map: HashMap<String, f64> = overrides
        .iter()
        .map(|(k, v)| ((*k).to_owned(), *v))
        .collect();
    service.state("Main", &map).unwrap()
}

#[tokio::test]
async fn state_evaluates_links_with_live_values() {
    let project = build_project();
    // FV1001 = 25 (index 10), P1001_Y = 0 (index 11), TI1001 = 80.5 (index 12, stale).
    let live = FakeLive::with(&[(10, 25.0), (11, 0.0), (12, 80.5)]).mark_stale(12);
    let service = make_service(&project, live).await;
    let state = state(&service, &[]);
    let values = &state["values"];

    // Linear rule: 0..100 -> 0..100.
    assert_eq!(values["10/7:24"], 25.0);
    // Template-relative items resolve against the instance's binding (FV1001):
    // .QS is the raw quality word, .AV the value formatted by the rule.
    assert_eq!(values["21/7:120"], 0x44);
    assert_eq!(values["23/7:100"], "25.0");
    // .AM is a template pin that is neither a point attribute nor a block pin.
    assert!(values["22/7:28"]["unsupported"]
        .as_str()
        .unwrap()
        .contains("AM"));
    // Scripts in the supported subset: IF ... THEN ... table of strings.
    assert_eq!(values["52/7:100"], "high");
    // Bare tag in a simple expression: not P1001_Y with P1001_Y = 0.
    assert_eq!(values["52/7:28"], 1);
    // A script outside the subset is reported, not guessed.
    assert!(values["52/7:131"]["unsupported"]
        .as_str()
        .unwrap()
        .contains("script"));
    // Point attribute on a bare path.
    assert_eq!(values["52/7:120"], 0x44);
    // Language point without an override: unknown item, so unsupported (client keeps the
    // stored label).
    assert!(values["11/7:100"]["unsupported"]
        .as_str()
        .unwrap()
        .contains("CN_En"));
    // Value box shows the live value; the stale point is listed.
    assert_eq!(values["41/widget:value"], 80.5);
    assert_eq!(state["stale_tags"], json!(["TI1001"]));
    // `.NAME` / `.运行颜色` name extension properties of the instance (template parameters):
    // the stored value is substituted into the expression.
    assert_eq!(values["24/7:100"], "Pump");
    assert_eq!(values["25/7:28"], 65281);
    // A dynamic extension property (value table on the language point) needs the language.
    assert!(values["26/7:100"]["unsupported"]
        .as_str()
        .unwrap()
        .contains("LABEL"));
    // The binding itself is not a dynamic property.
    assert!(values.get("20/9:9999").is_none());
}

#[tokio::test]
async fn state_without_live_values_is_unavailable_not_wrong() {
    let project = build_project();
    let service = make_service(&project, FakeLive::default()).await;
    let state = state(&service, &[]);
    assert!(state["values"]["10/7:24"]["unavailable"]
        .as_str()
        .unwrap()
        .contains("FV1001"));
    assert!(state["values"]["41/widget:value"]["unavailable"].is_string());
}

#[tokio::test]
async fn language_override_switches_value_tables() {
    let project = build_project();
    let service = make_service(&project, FakeLive::default()).await;
    assert_eq!(
        state(&service, &[("CN_EN.AV", 1.0)])["values"]["11/7:100"],
        "Level"
    );
    assert_eq!(
        state(&service, &[("CN_EN.AV", 0.0)])["values"]["11/7:100"],
        "液位"
    );
    // Extension properties with a language link follow it too.
    assert_eq!(
        state(&service, &[("CN_EN.AV", 1.0)])["values"]["26/7:100"],
        "Pump"
    );
    assert_eq!(
        state(&service, &[("CN_EN.AV", 0.0)])["values"]["26/7:100"],
        "泵"
    );
}

#[tokio::test]
async fn relative_items_outside_an_instance_are_unsupported() {
    let project = build_project();
    let service = make_service(&project, FakeLive::default()).await;
    let state = service.state("Pop1", &HashMap::new()).unwrap();
    let reason = state["values"]["70/7:120"]["unsupported"].as_str().unwrap();
    assert!(reason.contains(".AM"), "{reason}");
}

fn resolve(service: &PictureService, object: &str, event: Value) -> Value {
    service
        .resolve("Main", object, &json!({ "event": event }))
        .unwrap()
}

#[tokio::test]
async fn press_pulse_becomes_one_pulse_draft() {
    let project = build_project();
    let service = make_service(&project, FakeLive::with(&[(10, 25.0)])).await;
    let result = resolve(&service, "40", json!("left_down"));
    let drafts = result["drafts"].as_array().unwrap();
    assert_eq!(drafts.len(), 1);
    let draft = &drafts[0];
    assert_eq!(draft["kind"], "op");
    assert_eq!(draft["op"]["operation"], "pulse");
    assert_eq!(draft["op"]["target"], "P1001_Y");
    assert_eq!(draft["op"]["pulse_ms"], 2000);
    assert_eq!(draft["op"]["value"], 1.0);
    assert_eq!(draft["target_tag"]["index"], 11);
    assert_eq!(draft["steps"], json!([0, 1]));
    assert!(draft["op"]["origin"]
        .as_str()
        .unwrap()
        .contains("object:40"));
}

#[tokio::test]
async fn dialogs_and_navigation() {
    let project = build_project();
    let service = make_service(&project, FakeLive::with(&[(10, 25.0)])).await;
    let result = resolve(&service, "40", json!(2));
    let drafts = result["drafts"].as_array().unwrap();
    assert_eq!(drafts.len(), 2);
    let dialog = &drafts[0];
    assert_eq!(dialog["kind"], "op");
    assert_eq!(dialog["op"]["operation"], "write");
    assert_eq!(dialog["op"]["value"], Value::Null);
    assert_eq!(dialog["confirm"], true);
    assert_eq!(dialog["dialog"]["kind"], "analog");
    assert_eq!(dialog["dialog"]["prompt"], "设定值");
    // "limits from the data source" takes the registry range (0..100), not the action's 0..50.
    assert_eq!(dialog["dialog"]["limits"]["source"], "tag_range");
    assert_eq!(dialog["dialog"]["limits"]["high"], 100.0);
    assert_eq!(dialog["dialog"]["action_limits"]["high"], 50.0);
    assert_eq!(dialog["dialog"]["current"], 25.0);
    let navigate = &drafts[1];
    assert_eq!(navigate["kind"], "navigate");
    assert_eq!(navigate["navigate"]["action"], "open_picture");
    assert_eq!(navigate["navigate"]["picture"], "Pop1");
    assert_eq!(navigate["navigate"]["known"], true);
}

#[tokio::test]
async fn arithmetic_symbols_and_unresolvable_targets() {
    let project = build_project();
    let service = make_service(&project, FakeLive::with(&[(10, 25.0)])).await;
    let result = resolve(&service, "50", json!({"id": 2}));
    let drafts = result["drafts"].as_array().unwrap();
    assert_eq!(drafts.len(), 4);
    // add 5 to the live value.
    assert_eq!(drafts[0]["op"]["operation"], "write");
    assert_eq!(drafts[0]["op"]["target"], "FV1001");
    assert_eq!(drafts[0]["op"]["value"], 30.0);
    assert_eq!(drafts[0]["basis"]["current"], 25.0);
    assert_eq!(drafts[0]["needs_current_value"], false);
    // A block pin symbol goes through the resolver and lands on a registry tag.
    assert_eq!(drafts[1]["op"]["target"], "FV1001");
    assert_eq!(drafts[1]["target_via"], "symbol");
    assert_eq!(drafts[1]["op"]["value"], 3.0);
    // Unknown tag and instance-relative target without an instance: unsupported with reasons.
    assert_eq!(drafts[2]["kind"], "unsupported");
    assert!(drafts[2]["unsupported"].as_str().unwrap().contains("NOPE"));
    assert_eq!(drafts[3]["kind"], "unsupported");

    // Without a live value the arithmetic result is required from the client.
    let cold = make_service(&project, FakeLive::default()).await;
    let result = resolve(&cold, "50", json!(2));
    assert_eq!(result["drafts"][0]["op"]["value"], Value::Null);
    assert_eq!(result["drafts"][0]["needs_current_value"], true);
}

#[tokio::test]
async fn conditions_are_reported_and_evaluated() {
    let project = build_project();
    let service = make_service(&project, FakeLive::with(&[(10, 25.0)])).await;
    let draft = &resolve(&service, "51", json!(2))["drafts"][0];
    assert_eq!(draft["condition"], "FV1001.AV > 10");
    assert_eq!(draft["condition_value"], true);
    assert_eq!(draft["confirm"], true);
    let cold = make_service(&project, FakeLive::with(&[(10, 5.0)])).await;
    assert_eq!(
        resolve(&cold, "51", json!(2))["drafts"][0]["condition_value"],
        false
    );
}

#[tokio::test]
async fn session_script_and_other_methods() {
    let project = build_project();
    let service = make_service(&project, FakeLive::with(&[(11, 1.0), (12, 3.0)])).await;
    let result = resolve(&service, "60", json!(1));
    let drafts = result["drafts"].as_array().unwrap();
    assert_eq!(drafts[0]["kind"], "unsupported");
    assert!(drafts[0]["unsupported"].as_str().unwrap().contains("login"));
    assert_eq!(drafts[1]["kind"], "unsupported");
    assert!(drafts[1]["unsupported"]
        .as_str()
        .unwrap()
        .contains("script"));
    // Logical not of 1 -> 0; cycle 0..3 wraps from 3 back to 0.
    assert_eq!(drafts[2]["op"]["value"], 0.0);
    assert_eq!(drafts[3]["op"]["value"], 0.0);
}

#[tokio::test]
async fn resolve_rejects_unknown_objects_and_events() {
    let project = build_project();
    let service = make_service(&project, FakeLive::default()).await;
    let missing = service
        .resolve("Main", "9999", &json!({"event": 1}))
        .err()
        .unwrap();
    assert_eq!(missing.status, 404);
    let bad = service
        .resolve("Main", "40", &json!({"event": "right_down"}))
        .err()
        .unwrap();
    assert_eq!(bad.status, 400);
    assert!(bad.message.contains("left_down"));
    assert_eq!(
        service
            .resolve("Main", "40", &json!({}))
            .err()
            .unwrap()
            .status,
        400
    );
}
