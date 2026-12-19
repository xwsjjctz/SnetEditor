//! Unit tests of `lifecycle` (spec parsing and the overlay planner); the end-to-end runs are in
//! `tests/lifecycle.rs`.

use super::*;
use snet_engineering::picture_admin::actions::ObjectRef;

#[test]
fn station_specs_map_to_library_station_specs() {
    let spec: StationSpecFile = serde_json::from_str(
        r#"{"ops":[
            {"op":"add_station","id":3,"name":"CS4","snet_address":10,"controllers":1,"comment":"c"},
            {"op":"add_station","operator":true,"name":"OS"},
            {"op":"remove_station","id":3,"delete_operator_folder":true},
            {"op":"rename_station","id":0,"name":"X"},
            {"op":"rename_project","comment":"y"}
        ]}"#,
    )
    .expect("spec parses");
    let StationOp::AddStation(control) = &spec.ops[0] else {
        panic!("expected add_station");
    };
    let control = control.to_spec().expect("control station");
    assert_eq!(
        (control.id, control.station_type, control.snet_address),
        (3, 100, 10)
    );
    assert_eq!((control.controllers, control.comment.as_str()), (1, "c"));
    let StationOp::AddStation(operator) = &spec.ops[1] else {
        panic!("expected add_station");
    };
    assert_eq!(operator.to_spec().expect("operator").id, 62);
}

#[test]
fn incomplete_or_unknown_station_fields_are_refused() {
    // A control station needs its ID and SNet address spelled out.
    let missing: StationDef = serde_json::from_str(r#"{"name":"CS9","snet_address":4}"#).unwrap();
    assert!(missing.to_spec().is_err());
    let missing: StationDef = serde_json::from_str(r#"{"name":"CS9","id":9}"#).unwrap();
    assert!(missing.to_spec().is_err());
    // An operator station takes no address.
    let operator: StationDef =
        serde_json::from_str(r#"{"name":"OS","operator":true,"snet_address":4}"#).unwrap();
    assert!(operator.to_spec().is_err());
    assert!(serde_json::from_str::<StationSpecFile>(
        r#"{"ops":[{"op":"remove_station","id":1,"force":true}]}"#
    )
    .is_err());
    assert!(serde_json::from_str::<StationSpecFile>(r#"{"ops":[{"op":"nope"}]}"#).is_err());
}

#[test]
fn hardware_history_and_picture_specs_deserialize() {
    let hardware: HardwareSpecFile = serde_json::from_str(
        r#"{"ops":[
            {"op":"add_module","slot":2,"board_type":6,"terminal":17,"redundancy":"single"},
            {"op":"set_channel_signal","slot":2,"channel":0,"signal_type":4}
        ]}"#,
    )
    .expect("hardware spec");
    assert_eq!(hardware.ops.len(), 2);

    let history: HistoryConfigSpec = serde_json::from_str(
        r#"{"ops":[
            {"op":"add_period","seconds":60},
            {"op":"add_point","station":0,"packed":5,"group":1,"qs_follow":true,"precision":0.5},
            {"op":"set_file_keep","keep":null}
        ],"dl_ops":[{"op":"remove","info_id":7}]}"#,
    )
    .expect("history spec");
    assert_eq!((history.ops.len(), history.dl_ops.len()), (3, 1));
    assert!(serde_json::from_str::<HistoryConfigSpec>(r#"{"ops":[{"op":"add_period"}]}"#).is_err());

    let pictures: PicSpecFile = serde_json::from_str(
        r#"{"ops":[
            {"op":"new_picture","name":"P","group":"G","width":400,"height":300},
            {"op":"new_picture","name":"M","kind":"main","width":1920,"height":1080},
            {"op":"delete_picture","name":"P"},
            {"op":"rename_picture","from":"P","to":"Q"},
            {"op":"copy_picture","from":"Q","to":"R","group":"G"},
            {"op":"move_picture","name":"R","group":"Root"},
            {"op":"add_group","name":"G2"},
            {"op":"delete_group","name":"G2"},
            {"op":"rename_group","from":"G","to":"H"},
            {"op":"set_startup","name":"M"},
            {"op":"set_order","names":["M"]},
            {"op":"set_link","picture":"M","object":101,"prop":10256,
             "expression":"TAG_A.AV"},
            {"op":"set_value","picture":"M","object":"rect_demo","prop":100,
             "value":"切除"},
            {"op":"clone_object","picture":"M","from_id":101,"dx":10,"dy":20,
             "width":32,"height":24},
            {"op":"set_event_target","picture":"M","object":101,
             "event":"left_down","target":"TAG_RUN.AV","value":1}
        ]}"#,
    )
    .expect("picture spec");
    assert_eq!(pictures.ops.len(), 15);
    assert!(matches!(
        &pictures.ops[11],
        PicOp::SetLink {
            prop: 10256,
            object: ObjectRef::Id(101),
            expression,
            ..
        } if expression == "TAG_A.AV"
    ));
    assert!(matches!(
        &pictures.ops[12],
        PicOp::SetValue {
            object: ObjectRef::Name(name),
            prop: 100,
            ..
        } if name == "rect_demo"
    ));
    assert!(matches!(
        &pictures.ops[13],
        PicOp::CloneObject { from_id, dx, width: Some(32.0), .. } if *from_id == 101 && *dx == 10.0
    ));
    assert!(matches!(
        &pictures.ops[14],
        PicOp::SetEventTarget { event, value: Some(1.0), target, .. }
            if event == "left_down" && target == "TAG_RUN.AV"
    ));
    assert!(matches!(
        &pictures.ops[2],
        PicOp::DeletePicture {
            check_references: true,
            ..
        }
    ));
    assert!(matches!(
        &pictures.ops[6],
        PicOp::AddGroup { parent, .. } if parent == "Root"
    ));
    assert!(serde_json::from_str::<PicSpecFile>(
        r#"{"ops":[{"op":"delete_picture","name":"P","force":true}]}"#
    )
    .is_err());
}

#[test]
fn overlay_plans_one_write_per_file_and_skips_what_cancels_out() {
    let dir = std::env::temp_dir().join(format!("snet-overlay-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(dir.join("Keep")).unwrap();
    fs::create_dir_all(dir.join("Gone")).unwrap();
    fs::write(dir.join("a.cfg"), b"old").unwrap();
    fs::write(dir.join("Gone").join("x"), b"x").unwrap();
    let mut overlay = Overlay::new(dir.clone());
    let write = |rel: &str, bytes: &[u8], replaces: bool| FsOp::WriteFile {
        rel: rel.to_owned(),
        len: bytes.len(),
        bytes: bytes.to_vec(),
        replaces,
    };
    let plan = |ops| OperationPlan {
        operation: "t".into(),
        ops,
        warnings: Vec::new(),
        verified_against_vendor: false,
    };
    overlay.apply(&plan(vec![
        write("a.cfg", b"one", true),
        FsOp::MakeDir("New".into()),
        write("New/f", b"f", false),
        FsOp::RemoveDirAll("Gone".into()),
    ]));
    // The next plan sees the first one's result and rewrites a.cfg again.
    assert_eq!(overlay.read("a.cfg").unwrap().unwrap(), b"one");
    assert!(overlay.read("Gone/x").unwrap().is_none());
    assert!(!overlay.dir_exists("Gone"));
    overlay.apply(&plan(vec![
        write("a.cfg", b"two", true),
        FsOp::RemoveDirAll("New".into()),
    ]));
    let net = overlay.net_plan("net".into(), Vec::new());
    let writes: Vec<_> = net
        .ops
        .iter()
        .filter_map(|op| match op {
            FsOp::WriteFile {
                rel,
                bytes,
                replaces,
                ..
            } => Some((rel.as_str(), bytes.as_slice(), *replaces)),
            _ => None,
        })
        .collect();
    assert_eq!(writes, [("a.cfg", b"two".as_slice(), true)]);
    assert!(net.ops.contains(&FsOp::RemoveDirAll("Gone".into())));
    assert!(
        !net.ops.iter().any(|op| matches!(op, FsOp::MakeDir(_))),
        "a folder created and removed again is not in the net plan"
    );
    fs::remove_dir_all(dir).unwrap();
}
