use super::{apply_pic_op, PicOp, ShapeSpec, StyleSpec};
use snet_protocol::picture::PictureProp;
use snet_protocol::picture_edit::{
    add_child, build, build_shape, canvas_id, find_path, object_at, object_at_mut, set_events,
    set_link, EditReport, NewShape, PictureProject, PropValue,
};
use snet_protocol::picture_runtime::{Link, LinkRule, ScriptType};
use snet_protocol::project_files::{new_container, SeededRandom};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const SEED_PIC: &str = "<sfz>\n0\n</sfz>\n<O>\n1001\n<Ps>\n<P>\n7  \n3\n1\n0\n0\n26\n3\n1920\n</P>\n<P>\n7  \n4\n1\n0\n0\n26\n4\n1080\n</P>\n<P>\n7  \n191\n0\n4\n0\n10\n0\n\"Seed\"\n</P>\n<P>\n7  \n192\n0\n3\n0\n1\n0\n1000\n</P>\n</Ps>\n<Es>\n</Es>\n<O>\n101\n<Ps>\n<P>\n7  \n3\n1\n0\n0\n26\n3\n1920\n</P>\n<P>\n7  \n4\n1\n0\n0\n26\n4\n1080\n</P>\n<P>\n7  \n191\n0\n4\n0\n10\n0\n\"canvas1001\"\n</P>\n<P>\n7  \n192\n0\n3\n0\n1\n0\n1001\n</P>\n<P>\n7  \n194\n0\n3\n0\n1\n0\n1000\n</P>\n</Ps>\n<Es>\n</Es>\n</O>\n</O>\n";

const GROUPS: &str = "[Root*0]\r\nSeed=1000\u{1}0\u{1}\u{1}0\u{1}0\u{1}1920\u{1}1080\u{1}0\u{1}5\u{1}0\u{1}0\r\n[Pop*1]\r\n[<Root*0>]\r\n1=Pop\u{1}\r\n[<Pop*1>]\r\n";

const PROJECT: &str = "<prj>\n<prj_general>\n52   \n3306\n\"20080822\"\n\"OS\"\n\"\"\n\"\"\n\"Seed\"\n\"\"\n100\n500\n0\n0\n0\n0\n5000\n0\n0\n\n1\n1\n1\n1\n1\n0\n0\n6\n0\n0\n0\n0\n0\n0\n0\n0\n\"\"\n\"\"\n\"\"\n\"\"\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n123456789\n</prj_general>\n<prj_pic_order>\n1    \n\"Seed\"\n</prj_pic_order>\n<prj_pic_user>\n0    \n</prj_pic_user>\n</prj>\n";

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("snet-pic-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn src(&self) -> PathBuf {
        self.0.join("src")
    }

    fn out(&self) -> PathBuf {
        self.0.join("out")
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn container(plain: &[u8]) -> Vec<u8> {
    new_container(plain, &mut SeededRandom(42)).unwrap()
}

fn make_project(dir: &Path) {
    fs::write(dir.join("PicGroup.cfg"), container(GROUPS.as_bytes())).unwrap();
    fs::write(dir.join("PicProject.cfg"), container(PROJECT.as_bytes())).unwrap();
    fs::write(dir.join("Seed.pic"), container(SEED_PIC.as_bytes())).unwrap();
    fs::create_dir_all(dir.join("Gallery")).unwrap();
    fs::write(dir.join("Gallery").join("a.svg"), b"<svg/>").unwrap();
}

fn open_project(tag: &str) -> (TempRoot, PictureProject) {
    let root = TempRoot::new(tag);
    let src = root.src();
    fs::create_dir_all(&src).unwrap();
    make_project(&src);
    let project = PictureProject::open(&src).unwrap();
    (root, project)
}

fn inspect<T>(
    project: &mut PictureProject,
    f: impl FnOnce(&snet_protocol::picture::Picture) -> T,
) -> T {
    let slot = project.picture("Seed").unwrap();
    f(&slot.doc.picture)
}

fn number(project: &mut PictureProject, id: u32, prop: u32) -> Option<f64> {
    inspect(project, |picture| {
        let path = find_path(picture, id)?;
        object_at(picture, &path)?.number(prop)
    })
}

fn text(project: &mut PictureProject, id: u32, prop: u32) -> Option<String> {
    inspect(project, |picture| {
        let path = find_path(picture, id)?;
        object_at(picture, &path)?.value(prop).map(str::to_owned)
    })
}

fn kind(project: &mut PictureProject, id: u32) -> u32 {
    inspect(project, |picture| {
        let path = find_path(picture, id).unwrap();
        object_at(picture, &path).unwrap().kind
    })
}

fn path_len(project: &mut PictureProject, id: u32) -> usize {
    inspect(project, |picture| find_path(picture, id).unwrap().len())
}

fn setup_rect(project: &mut PictureProject, id: u32, x: f64, y: f64, width: f64, height: f64) {
    project
        .edit("Seed", |doc, _dtx, _alloc| {
            let canvas = canvas_id(&doc.picture).unwrap();
            let shape = build_shape(
                &NewShape::Rect {
                    fill: 0,
                    line_color: 0,
                },
                x,
                y,
                width,
                height,
                id,
                canvas,
            );
            add_child(doc, canvas, shape)?;
            Ok(EditReport::default())
        })
        .unwrap();
}

fn setup_composite(project: &mut PictureProject, parent_id: u32, child_id: u32) {
    project
        .edit("Seed", |doc, _dtx, _alloc| {
            let canvas = canvas_id(&doc.picture).unwrap();
            let mut parent = build_shape(
                &NewShape::Rect {
                    fill: 0,
                    line_color: 0,
                },
                10.0,
                20.0,
                100.0,
                80.0,
                parent_id,
                canvas,
            );
            parent.kind = 100;
            add_child(doc, canvas, parent)?;
            let child = build_shape(
                &NewShape::Rect {
                    fill: 0,
                    line_color: 0,
                },
                20.0,
                30.0,
                10.0,
                10.0,
                child_id,
                parent_id,
            );
            add_child(doc, parent_id, child)?;
            Ok(EditReport::default())
        })
        .unwrap();
}

fn attach_link_and_events(project: &mut PictureProject, id: u32) {
    project
        .edit("Seed", |doc, _dtx, _alloc| {
            set_link(
                doc,
                id,
                120,
                &Link {
                    expression: "T.AV".into(),
                    rule: LinkRule::Direct,
                    source_type: 0,
                    script_type: ScriptType::SinglePoint,
                },
                Some(PropValue::Int(1)),
            )?;
            let events = vec![build::left_down(vec![build::open_picture("Seed")])];
            set_events(doc, id, &events)?;
            Ok(EditReport::default())
        })
        .unwrap();
}

fn links_and_events(
    project: &mut PictureProject,
    id: u32,
    prop: u32,
) -> (Option<String>, Vec<String>) {
    inspect(project, |picture| {
        let path = find_path(picture, id).unwrap();
        let object = object_at(picture, &path).unwrap();
        (
            object.link_target(prop).map(str::to_owned),
            object.events.clone(),
        )
    })
}

fn added_id(result: &str) -> u32 {
    result
        .split_whitespace()
        .nth(2)
        .unwrap()
        .parse::<u32>()
        .unwrap()
}

fn valid_rect() -> ShapeSpec {
    ShapeSpec::Rect {
        x: 1.0,
        y: 2.0,
        width: 3.0,
        height: 4.0,
        fill: 0,
        line_color: 0,
    }
}

#[test]
fn replace_appearance_preserves_target_and_rejects_dynamic_bodies() {
    let (root, mut project) = open_project("body");
    setup_composite(&mut project, 2000, 2001);
    setup_rect(&mut project, 3000, 0., 0., 10., 10.);
    setup_rect(&mut project, 4000, 100., 200., 20., 20.);
    project
        .edit("Seed", |doc, _, _| {
            for id in [2000, 4000] {
                let path = find_path(&doc.picture, id).unwrap();
                object_at_mut(&mut doc.picture, &path).unwrap().kind = 103;
                set_link(
                    doc,
                    id,
                    193,
                    &Link {
                        expression: format!("T{id}.AV"),
                        rule: LinkRule::Direct,
                        source_type: 0,
                        script_type: ScriptType::SinglePoint,
                    },
                    Some(PropValue::Text(format!("Tip{id}"))),
                )?;
            }
            set_events(
                doc,
                4000,
                &[build::left_down(vec![build::open_picture("Seed")])],
            )?;
            Ok(EditReport::default())
        })
        .unwrap();
    let op: PicOp = serde_json::from_str(
        r#"{"op":"replace_appearance","picture":"Seed","object":4000,"from_id":2000,"dx":5,"behind":3000}"#
    ).unwrap();
    let old = project.picture("Seed").unwrap().doc.picture.clone();
    apply_pic_op(&mut project, &op).unwrap();
    project.save_to(&root.out(), true).unwrap();
    let mut copy = PictureProject::open(root.out()).unwrap();
    inspect(&mut copy, |pic| {
        let children = &pic.roots[0].children[0].children;
        let before = &old.roots[0].children[0].children;
        assert_eq!(children[0], before[0]);
        assert_eq!(children[2], before[1]);
        let body = &children[1];
        assert_eq!(body.instance_id(), Some(4000));
        assert_eq!(body.events, before[2].events);
        assert_eq!(body.prop(193), before[2].prop(193));
        assert_eq!(body.number(3), Some(100.));
        assert_eq!(body.children[0].number(1), Some(115.));
        assert_eq!(body.children[0].number(2), Some(210.));
        assert_eq!(body.children[0].number(194), Some(4000.));
        assert!(body.children[0].instance_id().unwrap() > 4000);
    });
    attach_link_and_events(&mut project, 2001);
    let snapshot = project.picture("Seed").unwrap().doc.clone();
    assert!(apply_pic_op(&mut project, &op).is_err());
    assert_eq!(project.picture("Seed").unwrap().doc, snapshot);
}

#[test]
fn delete_object_removes_only_its_widget_record() {
    use snet_protocol::picture_edit::DtxRecord;
    let (root, mut project) = open_project("delete-widget");
    for id in [2000, 3000] {
        setup_rect(&mut project, id, 10., 10., 20., 20.);
        project
            .edit("Seed", |doc, dtx, _| {
                let path = find_path(&doc.picture, id).unwrap();
                object_at_mut(&mut doc.picture, &path).unwrap().kind = 104;
                dtx.records.push(DtxRecord {
                    id,
                    body: vec![0; 20],
                });
                Ok(EditReport::default())
            })
            .unwrap();
    }
    let op =
        serde_json::from_str(r#"{"op":"delete_object","picture":"Seed","object":2000}"#).unwrap();
    assert!(apply_pic_op(&mut project, &op)
        .unwrap()
        .0
        .contains("1 .dtx"));
    project.save_to(&root.out(), true).unwrap();
    let mut copy = PictureProject::open(root.out()).unwrap();
    let slot = copy.picture("Seed").unwrap();
    assert!(find_path(&slot.doc.picture, 2000).is_none());
    assert!(slot.dtx.get(2000).is_none());
    assert_eq!(slot.dtx.get(3000).unwrap().body, vec![0; 20]);
}

#[test]
fn move_object_moves_geometry_and_keeps_links_events() {
    let (_root, mut project) = open_project("move_one");
    setup_rect(&mut project, 2000, 10.0, 20.0, 30.0, 40.0);
    attach_link_and_events(&mut project, 2000);
    let before = links_and_events(&mut project, 2000, 120);
    let (result, warnings) = apply_pic_op(
        &mut project,
        &PicOp::MoveObject {
            picture: "Seed".into(),
            object: 2000,
            dx: 5.0,
            dy: -2.5,
        },
    )
    .unwrap();
    assert!(result.contains("2000"));
    assert!(warnings.is_empty());
    assert_eq!(number(&mut project, 2000, 1), Some(15.0));
    assert_eq!(number(&mut project, 2000, 2), Some(17.5));
    assert_eq!(number(&mut project, 2000, 3), Some(30.0));
    assert_eq!(number(&mut project, 2000, 4), Some(40.0));
    assert_eq!(links_and_events(&mut project, 2000, 120), before);
}

#[test]
fn move_objects_moves_disjoint_objects_and_keeps_links_events() {
    let (_root, mut project) = open_project("move_many");
    setup_rect(&mut project, 2000, 10.0, 20.0, 30.0, 40.0);
    setup_rect(&mut project, 2001, 100.0, 200.0, 30.0, 40.0);
    attach_link_and_events(&mut project, 2000);
    let before = links_and_events(&mut project, 2000, 120);
    let (result, warnings) = apply_pic_op(
        &mut project,
        &PicOp::MoveObjects {
            picture: "Seed".into(),
            objects: vec![2000, 2001],
            dx: 3.0,
            dy: 4.0,
        },
    )
    .unwrap();
    assert!(result.contains("2 object"));
    assert!(warnings.is_empty());
    assert_eq!(number(&mut project, 2000, 1), Some(13.0));
    assert_eq!(number(&mut project, 2000, 2), Some(24.0));
    assert_eq!(number(&mut project, 2001, 1), Some(103.0));
    assert_eq!(number(&mut project, 2001, 2), Some(204.0));
    assert_eq!(links_and_events(&mut project, 2000, 120), before);
}

#[test]
fn move_rejects_root_canvas_duplicates_and_ancestor_descendant_pairs() {
    let (_root, mut project) = open_project("move_reject");
    setup_rect(&mut project, 2000, 10.0, 20.0, 30.0, 40.0);
    setup_composite(&mut project, 3000, 3001);
    let bad = vec![
        PicOp::MoveObject {
            picture: "Seed".into(),
            object: 1000,
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObject {
            picture: "Seed".into(),
            object: 1001,
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObject {
            picture: "Seed".into(),
            object: 9999,
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObjects {
            picture: "Seed".into(),
            objects: vec![],
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObjects {
            picture: "Seed".into(),
            objects: vec![2000, 2000],
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObjects {
            picture: "Seed".into(),
            objects: vec![2000, 1001],
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObjects {
            picture: "Seed".into(),
            objects: vec![3000, 3001],
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObjects {
            picture: "Seed".into(),
            objects: vec![3001, 3000],
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObject {
            picture: "Seed".into(),
            object: 2000,
            dx: f64::NAN,
            dy: 2.0,
        },
        PicOp::MoveObject {
            picture: "Seed".into(),
            object: 2000,
            dx: 1.0,
            dy: f64::INFINITY,
        },
    ];
    for op in bad {
        assert!(
            apply_pic_op(&mut project, &op).is_err(),
            "should reject {op:?}"
        );
    }
    assert_eq!(number(&mut project, 2000, 1), Some(10.0));
    assert_eq!(number(&mut project, 2000, 2), Some(20.0));
    assert_eq!(number(&mut project, 3000, 1), Some(10.0));
    assert_eq!(number(&mut project, 3001, 1), Some(20.0));
    assert_eq!(number(&mut project, 3001, 2), Some(30.0));

    // Moving the composite alone still moves its child once (and only once).
    apply_pic_op(
        &mut project,
        &PicOp::MoveObject {
            picture: "Seed".into(),
            object: 3000,
            dx: 1.0,
            dy: 2.0,
        },
    )
    .unwrap();
    assert_eq!(number(&mut project, 3000, 1), Some(11.0));
    assert_eq!(number(&mut project, 3000, 2), Some(22.0));
    assert_eq!(number(&mut project, 3001, 1), Some(21.0));
    assert_eq!(number(&mut project, 3001, 2), Some(32.0));
}

#[test]
fn duplicate_instance_ids_in_the_picture_are_rejected() {
    let (_root, mut project) = open_project("dup_id");
    setup_rect(&mut project, 2000, 10.0, 20.0, 30.0, 40.0);
    project
        .edit("Seed", |doc, _dtx, _alloc| {
            let canvas = canvas_id(&doc.picture).unwrap();
            let path = find_path(&doc.picture, 2000).unwrap();
            let copy = object_at(&doc.picture, &path).unwrap().clone();
            add_child(doc, canvas, copy)?;
            Ok(EditReport::default())
        })
        .unwrap();
    let operations = vec![
        PicOp::MoveObject {
            picture: "Seed".into(),
            object: 2000,
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::MoveObjects {
            picture: "Seed".into(),
            objects: vec![2000],
            dx: 1.0,
            dy: 2.0,
        },
        PicOp::Restyle {
            picture: "Seed".into(),
            object: 2000,
            style: StyleSpec {
                fill: Some(1),
                ..StyleSpec::default()
            },
        },
        PicOp::AddShape {
            picture: "Seed".into(),
            parent: Some(2000),
            shape: valid_rect(),
        },
    ];
    for op in operations {
        assert!(
            apply_pic_op(&mut project, &op).is_err(),
            "should reject {op:?}"
        );
    }
    assert_eq!(number(&mut project, 2000, 1), Some(10.0));
}

#[test]
fn unsupported_or_partial_vertex_layouts_are_rejected_without_partial_moves() {
    let (_root, mut project) = open_project("vertex");
    setup_rect(&mut project, 2000, 10.0, 20.0, 30.0, 40.0);
    setup_rect(&mut project, 2001, 50.0, 60.0, 30.0, 40.0);
    setup_rect(&mut project, 2002, 70.0, 80.0, 30.0, 40.0);
    project
        .edit("Seed", |doc, _dtx, _alloc| {
            let path = find_path(&doc.picture, 2000).unwrap();
            let object = object_at_mut(&mut doc.picture, &path).unwrap();
            object.kind = 2;
            object.props.push(PictureProp {
                class: 7,
                id: 1000,
                fields: ["17", "0", "0", "25", "7", "12"]
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect(),
                links: Vec::new(),
            });

            let path = find_path(&doc.picture, 2001).unwrap();
            let object = object_at_mut(&mut doc.picture, &path).unwrap();
            object.kind = 5;
            for (id, value) in [(1000, "2"), (1001, "55"), (1256, "65")] {
                object.props.push(PictureProp {
                    class: 7,
                    id,
                    fields: ["17", "0", "0", "25", "7", value]
                        .iter()
                        .map(|field| (*field).to_owned())
                        .collect(),
                    links: Vec::new(),
                });
            }

            let path = find_path(&doc.picture, 2002).unwrap();
            let object = object_at_mut(&mut doc.picture, &path).unwrap();
            object.kind = 1;
            object.props.push(PictureProp {
                class: 7,
                id: 1004,
                fields: ["17", "0", "0", "25", "7", "5"]
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect(),
                links: Vec::new(),
            });
            Ok(EditReport::default())
        })
        .unwrap();

    for id in [2000, 2001, 2002] {
        assert!(
            apply_pic_op(
                &mut project,
                &PicOp::MoveObject {
                    picture: "Seed".into(),
                    object: id,
                    dx: 1.0,
                    dy: 2.0,
                }
            )
            .is_err(),
            "object {id} should be refused"
        );
    }
    assert_eq!(number(&mut project, 2000, 1), Some(10.0));
    assert_eq!(number(&mut project, 2000, 1000), Some(12.0));
    assert_eq!(number(&mut project, 2001, 1), Some(50.0));
    assert_eq!(number(&mut project, 2001, 1000), Some(2.0));
    assert_eq!(number(&mut project, 2002, 1), Some(70.0));

    assert!(apply_pic_op(
        &mut project,
        &PicOp::MoveObjects {
            picture: "Seed".into(),
            objects: vec![2000, 2001],
            dx: 1.0,
            dy: 2.0,
        }
    )
    .is_err());
    assert_eq!(number(&mut project, 2000, 1), Some(10.0));
    assert_eq!(number(&mut project, 2001, 1), Some(50.0));
}

#[test]
fn add_shape_builds_all_four_shapes_and_rejects_invalid_inputs() {
    let (_root, mut project) = open_project("add_shape");
    let (result, warnings) = apply_pic_op(
        &mut project,
        &PicOp::AddShape {
            picture: "Seed".into(),
            parent: None,
            shape: ShapeSpec::Rect {
                x: 10.0,
                y: 20.0,
                width: 30.0,
                height: 40.0,
                fill: 0x11_22_33,
                line_color: 0x44_55_66,
            },
        },
    )
    .unwrap();
    assert!(warnings.is_empty());
    assert!(result.starts_with("added rect "));
    let rect = added_id(&result);
    assert_eq!(kind(&mut project, rect), 11);
    assert_eq!(path_len(&mut project, rect), 3);
    assert_eq!(number(&mut project, rect, 194), Some(1001.0));
    assert_eq!(number(&mut project, rect, 1), Some(10.0));
    assert_eq!(number(&mut project, rect, 2), Some(20.0));
    assert_eq!(number(&mut project, rect, 3), Some(30.0));
    assert_eq!(number(&mut project, rect, 4), Some(40.0));
    assert_eq!(number(&mut project, rect, 28), Some(0x11_22_33 as f64));
    assert_eq!(number(&mut project, rect, 84), Some(0x44_55_66 as f64));
    assert_eq!(text(&mut project, rect, 191), Some(format!("rect{rect}")));

    let (result, _) = apply_pic_op(
        &mut project,
        &PicOp::AddShape {
            picture: "Seed".into(),
            parent: None,
            shape: ShapeSpec::Ellipse {
                x: 1.0,
                y: 2.0,
                width: 3.0,
                height: 4.0,
                fill: 0x00FF_FFFF,
                line_color: 0,
            },
        },
    )
    .unwrap();
    let ellipse = added_id(&result);
    assert_eq!(kind(&mut project, ellipse), 13);
    assert_eq!(number(&mut project, ellipse, 194), Some(1001.0));
    assert_eq!(number(&mut project, ellipse, 28), Some(0x00FF_FFFF as f64));

    let (result, _) = apply_pic_op(
        &mut project,
        &PicOp::AddShape {
            picture: "Seed".into(),
            parent: None,
            shape: ShapeSpec::Line {
                x1: 5.0,
                y1: 6.0,
                x2: 15.0,
                y2: 26.0,
                color: 0x01_02_03,
                width: 2.5,
            },
        },
    )
    .unwrap();
    let line = added_id(&result);
    assert_eq!(kind(&mut project, line), 1);
    assert_eq!(number(&mut project, line, 1), Some(5.0));
    assert_eq!(number(&mut project, line, 2), Some(6.0));
    assert_eq!(number(&mut project, line, 3), Some(10.0));
    assert_eq!(number(&mut project, line, 4), Some(20.0));
    assert_eq!(number(&mut project, line, 1000), Some(5.0));
    assert_eq!(number(&mut project, line, 1001), Some(6.0));
    assert_eq!(number(&mut project, line, 1002), Some(15.0));
    assert_eq!(number(&mut project, line, 1003), Some(26.0));
    let length = number(&mut project, line, 1009).unwrap();
    assert!((length - 500.0f64.sqrt()).abs() < 1e-3);
    assert_eq!(number(&mut project, line, 84), Some(0x01_02_03 as f64));
    assert_eq!(number(&mut project, line, 81), Some(2.5));

    let (result, _) = apply_pic_op(
        &mut project,
        &PicOp::AddShape {
            picture: "Seed".into(),
            parent: None,
            shape: ShapeSpec::Text {
                x: 50.0,
                y: 60.0,
                width: 120.0,
                height: 30.0,
                text: "HELLO".into(),
                font: "Arial".into(),
                size_pt: 12.5,
                color: 0x0A_0B_0C,
                align: 4,
            },
        },
    )
    .unwrap();
    let text_id = added_id(&result);
    assert_eq!(kind(&mut project, text_id), 31);
    assert_eq!(path_len(&mut project, text_id), 3);
    assert_eq!(number(&mut project, text_id, 1), Some(50.0));
    assert_eq!(number(&mut project, text_id, 2), Some(60.0));
    assert_eq!(number(&mut project, text_id, 3), Some(120.0));
    assert_eq!(number(&mut project, text_id, 4), Some(30.0));
    assert_eq!(text(&mut project, text_id, 100), Some("HELLO".into()));
    assert_eq!(text(&mut project, text_id, 101), Some("Arial".into()));
    assert_eq!(number(&mut project, text_id, 103), Some(12.5));
    assert_eq!(number(&mut project, text_id, 107), Some(0x0A_0B_0C as f64));
    assert_eq!(number(&mut project, text_id, 117), Some(4.0));

    let (result, _) = apply_pic_op(
        &mut project,
        &PicOp::AddShape {
            picture: "Seed".into(),
            parent: Some(1000),
            shape: valid_rect(),
        },
    )
    .unwrap();
    let root_child = added_id(&result);
    assert_eq!(path_len(&mut project, root_child), 2);
    assert_eq!(number(&mut project, root_child, 194), Some(1000.0));

    let ids: HashSet<u32> = [rect, ellipse, line, text_id, root_child]
        .into_iter()
        .collect();
    assert_eq!(ids.len(), 5);

    let before_alloc = project.id_alloc().last();
    let invalid = vec![
        ShapeSpec::Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 10.0,
            fill: 0,
            line_color: 0,
        },
        ShapeSpec::Rect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: -1.0,
            fill: 0,
            line_color: 0,
        },
        ShapeSpec::Rect {
            x: f64::NAN,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            fill: 0,
            line_color: 0,
        },
        ShapeSpec::Rect {
            x: 1e300,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            fill: 0,
            line_color: 0,
        },
        ShapeSpec::Rect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            fill: -1,
            line_color: 0,
        },
        ShapeSpec::Rect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            fill: 0,
            line_color: 0x0100_0000,
        },
        ShapeSpec::Line {
            x1: 0.0,
            y1: 0.0,
            x2: 0.0,
            y2: 0.0,
            color: 0,
            width: 1.0,
        },
        ShapeSpec::Line {
            x1: 0.0,
            y1: 0.0,
            x2: 10.0,
            y2: 0.0,
            color: 0,
            width: 0.0,
        },
        ShapeSpec::Text {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            text: "T".into(),
            font: "Arial".into(),
            size_pt: 0.0,
            color: 0,
            align: 0,
        },
        ShapeSpec::Text {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            text: "T".into(),
            font: String::new(),
            size_pt: 10.0,
            color: 0,
            align: 0,
        },
        ShapeSpec::Text {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            text: "a\nb".into(),
            font: "Arial".into(),
            size_pt: 10.0,
            color: 0,
            align: 0,
        },
        ShapeSpec::Text {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            text: "T".into(),
            font: "Arial".into(),
            size_pt: 10.0,
            color: 0,
            align: -1,
        },
    ];
    for shape in invalid {
        assert!(apply_pic_op(
            &mut project,
            &PicOp::AddShape {
                picture: "Seed".into(),
                parent: None,
                shape,
            },
        )
        .is_err());
    }
    assert!(apply_pic_op(
        &mut project,
        &PicOp::AddShape {
            picture: "Seed".into(),
            parent: Some(9999),
            shape: valid_rect(),
        }
    )
    .is_err());
    assert!(apply_pic_op(
        &mut project,
        &PicOp::AddShape {
            picture: "Seed".into(),
            parent: Some(rect),
            shape: valid_rect(),
        }
    )
    .is_err());
    assert_eq!(project.id_alloc().last(), before_alloc);
}

#[test]
fn restyle_sets_style_properties_and_keeps_links_events() {
    let (_root, mut project) = open_project("restyle");
    setup_rect(&mut project, 2000, 10.0, 20.0, 30.0, 40.0);
    attach_link_and_events(&mut project, 2000);
    let before = links_and_events(&mut project, 2000, 120);
    let style = StyleSpec {
        fill: Some(0x11_22_33),
        line_color: Some(0x44_55_66),
        line_width: Some(2.5),
        line_style: Some(10),
        text_color: Some(0x01_02_03),
        font_name: Some("Arial".into()),
        font_size: Some(12.5),
        bold: Some(true),
        align: Some(4),
        visible: Some(false),
    };
    let (result, warnings) = apply_pic_op(
        &mut project,
        &PicOp::Restyle {
            picture: "Seed".into(),
            object: 2000,
            style,
        },
    )
    .unwrap();
    assert!(warnings.is_empty());
    for field in [
        "fill",
        "line_color",
        "line_width",
        "line_style",
        "text_color",
        "font_name",
        "font_size",
        "bold",
        "align",
        "visible",
    ] {
        assert!(result.contains(field), "result should list {field}");
    }
    assert_eq!(number(&mut project, 2000, 28), Some(0x11_22_33 as f64));
    assert_eq!(number(&mut project, 2000, 84), Some(0x44_55_66 as f64));
    assert_eq!(number(&mut project, 2000, 81), Some(2.5));
    assert_eq!(number(&mut project, 2000, 80), Some(10.0));
    assert_eq!(number(&mut project, 2000, 107), Some(0x01_02_03 as f64));
    assert_eq!(text(&mut project, 2000, 101), Some("Arial".into()));
    assert_eq!(number(&mut project, 2000, 103), Some(12.5));
    assert_eq!(number(&mut project, 2000, 110), Some(1.0));
    assert_eq!(number(&mut project, 2000, 117), Some(4.0));
    assert_eq!(number(&mut project, 2000, 120), Some(0.0));
    assert_eq!(links_and_events(&mut project, 2000, 120), before);

    apply_pic_op(
        &mut project,
        &PicOp::Restyle {
            picture: "Seed".into(),
            object: 2000,
            style: StyleSpec {
                fill: Some(0x00FF_00),
                ..StyleSpec::default()
            },
        },
    )
    .unwrap();
    assert_eq!(number(&mut project, 2000, 28), Some(0x00FF_00 as f64));
    assert_eq!(number(&mut project, 2000, 84), Some(0x44_55_66 as f64));

    let before_fill = number(&mut project, 2000, 28);
    let invalid = vec![
        StyleSpec::default(),
        StyleSpec {
            line_width: Some(0.0),
            ..StyleSpec::default()
        },
        StyleSpec {
            font_size: Some(f64::INFINITY),
            ..StyleSpec::default()
        },
        StyleSpec {
            fill: Some(-1),
            ..StyleSpec::default()
        },
        StyleSpec {
            text_color: Some(0x0100_0000),
            ..StyleSpec::default()
        },
        StyleSpec {
            line_style: Some(-1),
            ..StyleSpec::default()
        },
        StyleSpec {
            align: Some(-1),
            ..StyleSpec::default()
        },
        StyleSpec {
            font_name: Some(String::new()),
            ..StyleSpec::default()
        },
    ];
    for style in invalid {
        assert!(apply_pic_op(
            &mut project,
            &PicOp::Restyle {
                picture: "Seed".into(),
                object: 2000,
                style,
            }
        )
        .is_err());
    }
    assert!(apply_pic_op(
        &mut project,
        &PicOp::Restyle {
            picture: "Seed".into(),
            object: 9999,
            style: StyleSpec {
                fill: Some(1),
                ..StyleSpec::default()
            },
        }
    )
    .is_err());
    assert_eq!(number(&mut project, 2000, 28), before_fill);
}

#[test]
fn pic_ops_parse_json_and_apply_shape_defaults() {
    let move_one: PicOp = serde_json::from_str(
        r#"{"op":"move_object","picture":"Seed","object":2000,"dx":1.5,"dy":-2}"#,
    )
    .unwrap();
    assert!(matches!(move_one, PicOp::MoveObject { object: 2000, .. }));
    let move_many: PicOp = serde_json::from_str(
        r#"{"op":"move_objects","picture":"Seed","objects":[2000,2001],"dx":1,"dy":2}"#,
    )
    .unwrap();
    assert!(
        matches!(move_many, PicOp::MoveObjects { ref objects, .. } if objects == &[2000, 2001])
    );

    let rect: PicOp = serde_json::from_str(
        r#"{"op":"add_shape","picture":"Seed","shape":{"kind":"rect","x":1,"y":2,"width":3,"height":4}}"#,
    )
    .unwrap();
    match rect {
        PicOp::AddShape {
            parent: None,
            shape:
                ShapeSpec::Rect {
                    x,
                    y,
                    width,
                    height,
                    fill,
                    line_color,
                },
            ..
        } => {
            assert_eq!((x, y, width, height), (1.0, 2.0, 3.0, 4.0));
            assert_eq!(fill, 0x00FF_FFFF);
            assert_eq!(line_color, 0);
        }
        other => panic!("unexpected rect op: {other:?}"),
    }

    let line: PicOp = serde_json::from_str(
        r#"{"op":"add_shape","picture":"Seed","shape":{"kind":"line","x1":0,"y1":0,"x2":10,"y2":0}}"#,
    )
    .unwrap();
    match line {
        PicOp::AddShape {
            shape: ShapeSpec::Line { color, width, .. },
            ..
        } => {
            assert_eq!(color, 0);
            assert_eq!(width, 1.0);
        }
        other => panic!("unexpected line op: {other:?}"),
    }

    let text: PicOp = serde_json::from_str(
        r#"{"op":"add_shape","picture":"Seed","shape":{"kind":"text","x":1,"y":2,"width":3,"height":4,"text":"T"}}"#,
    )
    .unwrap();
    match text {
        PicOp::AddShape {
            shape:
                ShapeSpec::Text {
                    font,
                    size_pt,
                    color,
                    align,
                    ..
                },
            ..
        } => {
            assert_eq!(font, "宋体");
            assert_eq!(size_pt, 10.0);
            assert_eq!(color, 0);
            assert_eq!(align, 0);
        }
        other => panic!("unexpected text op: {other:?}"),
    }

    let text_alias: PicOp = serde_json::from_str(
        r#"{"op":"add_shape","picture":"Seed","shape":{"kind":"text","x":1,"y":2,"width":3,"height":4,"text":"T","font_size":12}}"#,
    )
    .unwrap();
    match text_alias {
        PicOp::AddShape {
            shape: ShapeSpec::Text { size_pt, .. },
            ..
        } => assert_eq!(size_pt, 12.0),
        other => panic!("unexpected text op: {other:?}"),
    }

    let restyle: PicOp = serde_json::from_str(
        r#"{"op":"restyle","picture":"Seed","object":2000,"style":{"fill":255,"visible":true}}"#,
    )
    .unwrap();
    match &restyle {
        PicOp::Restyle {
            object: 2000,
            style,
            ..
        } => {
            assert_eq!(style.fill, Some(255));
            assert_eq!(style.visible, Some(true));
        }
        other => panic!("unexpected restyle op: {other:?}"),
    }
    let json = serde_json::to_string(&restyle).unwrap();
    assert_eq!(serde_json::from_str::<PicOp>(&json).unwrap(), restyle);

    for bad in [
        r#"{"op":"move_object","picture":"Seed","object":1,"dx":1,"dy":2,"extra":0}"#,
        r#"{"op":"add_shape","picture":"Seed","shape":{"kind":"rect","x":1,"y":2,"width":3,"height":4,"bad":1}}"#,
        r#"{"op":"add_shape","picture":"Seed","shape":{"kind":"circle","x":1,"y":2,"width":3,"height":4}}"#,
        r#"{"op":"restyle","picture":"Seed","object":1,"style":{"bad":1}}"#,
    ] {
        assert!(
            serde_json::from_str::<PicOp>(bad).is_err(),
            "should reject {bad}"
        );
    }
}

#[test]
fn edits_round_trip_through_a_separate_copy() {
    let (root, mut project) = open_project("save_copy");
    let source_pic = fs::read(root.src().join("Seed.pic")).unwrap();
    let (result, _) = apply_pic_op(
        &mut project,
        &PicOp::AddShape {
            picture: "Seed".into(),
            parent: None,
            shape: ShapeSpec::Rect {
                x: 10.0,
                y: 20.0,
                width: 30.0,
                height: 40.0,
                fill: 0,
                line_color: 0,
            },
        },
    )
    .unwrap();
    let id = added_id(&result);
    apply_pic_op(
        &mut project,
        &PicOp::Restyle {
            picture: "Seed".into(),
            object: id,
            style: StyleSpec {
                fill: Some(0x00FF_00),
                ..StyleSpec::default()
            },
        },
    )
    .unwrap();
    apply_pic_op(
        &mut project,
        &PicOp::MoveObject {
            picture: "Seed".into(),
            object: id,
            dx: 5.0,
            dy: 6.0,
        },
    )
    .unwrap();

    let out = root.out();
    let summary = project.save_to(&out, true).unwrap();
    assert!(summary
        .written
        .iter()
        .any(|path| path.file_name().and_then(|name| name.to_str()) == Some("Seed.pic")));
    assert_eq!(fs::read(root.src().join("Seed.pic")).unwrap(), source_pic);

    let mut reopened = PictureProject::open(&out).unwrap();
    assert_eq!(kind(&mut reopened, id), 11);
    assert_eq!(number(&mut reopened, id, 1), Some(15.0));
    assert_eq!(number(&mut reopened, id, 2), Some(26.0));
    assert_eq!(number(&mut reopened, id, 28), Some(0x00FF_00 as f64));
}
