//! Project-level picture editing on a synthetic project (no vendor data): create, edit,
//! rename, group and delete pictures, write to a separate directory, read it back.

use std::fs;
use std::path::{Path, PathBuf};

use snet_protocol::blackbox::decode_project_file;
use snet_protocol::picture::decode_picture_text;
use snet_protocol::picture_edit::build;
use snet_protocol::picture_edit::{
    build_shape, canvas_id, colorref, events_to_lines, find_path, move_object, restyle, set_events,
    set_link, NewPicture, NewShape, PicDocument, PicGroupFile, PictureKind, PictureProject,
    PropValue, Style,
};
use snet_protocol::picture_runtime::{ActionOp, Link, LinkRule, ScriptType};

use snet_protocol::project_files::{new_container, SeededRandom};

fn container(plain: &[u8]) -> Vec<u8> {
    new_container(plain, &mut SeededRandom(42)).unwrap()
}

const SEED_PIC: &str = "<sfz>\n0\n</sfz>\n<O>\n1001\n<Ps>\n<P>\n7  \n3\n1\n0\n0\n26\n3\n1920\n</P>\n<P>\n7  \n4\n1\n0\n0\n26\n4\n1080\n</P>\n<P>\n7  \n191\n0\n4\n0\n10\n0\n\"Seed\"\n</P>\n<P>\n7  \n192\n0\n3\n0\n1\n0\n1000\n</P>\n</Ps>\n<Es>\n</Es>\n<O>\n101\n<Ps>\n<P>\n7  \n3\n1\n0\n0\n26\n3\n1920\n</P>\n<P>\n7  \n4\n1\n0\n0\n26\n4\n1080\n</P>\n<P>\n7  \n191\n0\n4\n0\n10\n0\n\"canvas1001\"\n</P>\n<P>\n7  \n192\n0\n3\n0\n1\n0\n1001\n</P>\n<P>\n7  \n194\n0\n3\n0\n1\n0\n1000\n</P>\n</Ps>\n<Es>\n</Es>\n</O>\n</O>\n";

const GROUPS: &str = "[Root*0]\r\nSeed=1000\u{1}0\u{1}\u{1}0\u{1}0\u{1}1920\u{1}1080\u{1}0\u{1}5\u{1}0\u{1}0\r\n[Pop*1]\r\n[<Root*0>]\r\n1=Pop\u{1}\r\n[<Pop*1>]\r\n";

const PROJECT: &str = "<prj>\n<prj_general>\n52   \n3306\n\"20080822\"\n\"OS\"\n\"\"\n\"\"\n\"Seed\"\n\"\"\n100\n500\n0\n0\n0\n0\n5000\n0\n0\n\n1\n1\n1\n1\n1\n0\n0\n6\n0\n0\n0\n0\n0\n0\n0\n0\n\"\"\n\"\"\n\"\"\n\"\"\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n0\n123456789\n</prj_general>\n<prj_pic_order>\n1    \n\"Seed\"\n</prj_pic_order>\n<prj_pic_user>\n0    \n</prj_pic_user>\n</prj>\n";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("snet_pic_edit_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_project(dir: &Path) {
    fs::write(dir.join("PicGroup.cfg"), container(GROUPS.as_bytes())).unwrap();
    fs::write(dir.join("PicProject.cfg"), container(PROJECT.as_bytes())).unwrap();
    fs::write(dir.join("Seed.pic"), container(SEED_PIC.as_bytes())).unwrap();
    fs::write(dir.join("Seed.wtx"), b"pro1.07a\0\0\0\0\0\0\0\0").unwrap();
    fs::create_dir_all(dir.join("Gallery")).unwrap();
    fs::write(dir.join("Gallery").join("a.svg"), b"<svg/>").unwrap();
}

fn read_doc(path: &Path) -> PicDocument {
    let bytes = fs::read(path).unwrap();
    PicDocument::parse(&decode_picture_text(&bytes).unwrap()).unwrap()
}

#[test]
fn create_edit_rename_group_delete_round_trip() {
    let src = scratch("src");
    make_project(&src);
    let before = fs::read(src.join("PicGroup.cfg")).unwrap();
    let mut project = PictureProject::open(&src).unwrap();
    assert_eq!(project.picture_names(), vec!["Seed"]);

    // New popup in the existing group.
    let (id, report) = project
        .new_picture(&NewPicture::popup("Pop1", "Pop", 320.0, 200.0))
        .unwrap();
    assert_eq!(
        id, 1001,
        "root id = next after the largest PicGroup id (1000)"
    );
    assert!(!report.verified);

    // Invalid and duplicate names are refused.
    assert!(project
        .new_picture(&NewPicture::popup("a/b", "Pop", 1.0, 1.0))
        .is_err());
    assert!(project
        .new_picture(&NewPicture::popup("Pop1", "Pop", 1.0, 1.0))
        .is_err());
    assert!(project
        .new_picture(&NewPicture::popup("X", "Nope", 1.0, 1.0))
        .is_err());

    // Edit it: a rectangle, a restyle, a move, a link and a button event that opens Seed.
    let rect_id = {
        let mut rect = 0;
        project
            .edit("Pop1", |doc, _dtx, alloc| {
                let canvas = canvas_id(&doc.picture).unwrap();
                rect = alloc.alloc();
                let shape = build_shape(
                    &NewShape::Rect {
                        fill: colorref(255, 0, 0),
                        line_color: 0,
                    },
                    10.0,
                    10.0,
                    50.0,
                    20.0,
                    rect,
                    canvas,
                );
                snet_protocol::picture_edit::add_child(doc, canvas, shape)?;
                move_object(doc, rect, 5.0, 5.0)?;
                restyle(
                    doc,
                    rect,
                    &Style {
                        fill: Some(colorref(0, 255, 0)),
                        ..Style::default()
                    },
                )?;
                set_link(
                    doc,
                    rect,
                    120,
                    &Link {
                        expression: "T.AV".into(),
                        rule: LinkRule::Direct,
                        source_type: 0,
                        script_type: ScriptType::SinglePoint,
                    },
                    Some(PropValue::Int(1)),
                )?;
                let events = vec![build::left_down(vec![
                    build::open_picture("Seed"),
                    build::assign_preset("T.AV", 1.0, false, 0),
                ])];
                assert!(!events_to_lines(&events).is_empty());
                set_events(doc, rect, &events)
            })
            .unwrap();
        rect
    };

    // Rename Seed: the reference inside Pop1 and PicProject.cfg follow.
    let report = project.rename_picture("Seed", "Main1", true).unwrap();
    assert!(report.warnings.iter().any(|w| w.contains("renamed")));
    assert!(project.rename_picture("Main1", "Pop1", true).is_err());

    // Groups.
    let (gid, _) = project.add_group("Root", "Extra").unwrap();
    assert_eq!(gid, 2);
    project.move_picture("Pop1", "Extra").unwrap();
    assert!(project.delete_group("Root").is_err());

    // A throw-away picture that is deleted again.
    project
        .new_picture(&NewPicture::main("Temp", 800.0, 600.0))
        .unwrap();
    project.delete_picture("Temp", false).unwrap();

    // Never in place.
    assert!(project.save_to(&src, false).is_err());
    let out = scratch("out").join("pic");
    let summary = project.save_to(&out, true).unwrap();
    assert!(summary.deleted_files.iter().any(|f| f == "Seed.pic"));
    assert!(summary.deleted_files.iter().any(|f| f == "Seed.wtx"));
    assert!(out.join("Main1.pic").exists());
    assert!(out.join("Main1.wtx").exists());
    assert!(!out.join("Seed.pic").exists());
    assert!(!out.join("Temp.pic").exists());
    assert!(out.join("Gallery").join("a.svg").exists());
    assert!(out.join("PicProject.tmp").exists());
    // The source was not touched.
    assert_eq!(fs::read(src.join("PicGroup.cfg")).unwrap(), before);
    assert!(src.join("Seed.pic").exists());

    // Read the result back.
    let groups = PicGroupFile::parse(
        &decode_project_file(&fs::read(out.join("PicGroup.cfg")).unwrap()).unwrap(),
    )
    .unwrap();
    assert!(groups.is_dfs_ordered());
    let (section, item) = groups.find_picture("Pop1").unwrap();
    assert_eq!(section.name, "Extra");
    assert_eq!(item.kind(), Some(1));
    assert_eq!(item.fields[5], "320");
    assert_eq!(item.serial(), Some(6));
    assert!(groups.find_picture("Main1").is_some());
    assert!(groups.find_picture("Seed").is_none());
    assert!(groups.find_picture("Temp").is_none());

    let doc = read_doc(&out.join("Pop1.pic"));
    let path = find_path(&doc.picture, rect_id).unwrap();
    assert_eq!(path.len(), 3);
    let rect = &doc.picture.roots[0].children[0].children[0];
    assert_eq!(rect.number(1), Some(15.0));
    assert_eq!(rect.number(28), Some(65280.0));
    assert_eq!(rect.link_target(120), Some("T.AV"));
    let events = rect.typed_events();
    assert!(matches!(
        &events[0].actions[0].op,
        ActionOp::OpenPicture { name } if name == "Main1"
    ));
    let main = read_doc(&out.join("Main1.pic"));
    assert_eq!(main.picture.roots[0].value(191), Some("Main1"));
    assert_eq!(doc.picture.roots[0].kind, 1001);

    // PicProject.cfg follows the rename.
    let project_file = decode_project_file(&fs::read(out.join("PicProject.cfg")).unwrap()).unwrap();
    let text = String::from_utf8_lossy(&project_file);
    assert!(text.contains("\"Main1\""));
    assert!(!text.contains("\"Seed\""));

    // The popup skeleton has the vendor shape.
    let text = doc.to_text();
    assert!(text.contains("\n9  \n10003\n17\n3\n0\n11\n\"\"\n\"\"\n0\n1\n</P>"));
    let _ = PictureKind::Popup;

    // Reopen the copy, retarget just the button, then read the persisted action back.
    let mut edited = PictureProject::open(&out).unwrap();
    assert!(edited
        .set_popup_target("Pop1", rect_id, 1, "Main1", "Missing")
        .is_err());
    edited
        .new_picture(&NewPicture::popup("Pop2", "Extra", 300., 180.))
        .unwrap();
    edited
        .set_popup_target("Pop1", rect_id, 1, "Main1", "Pop2")
        .unwrap();
    let saved = out.parent().unwrap().join("retargeted");
    edited.save_to(&saved, true).unwrap();
    let updated = read_doc(&saved.join("Pop1.pic"));
    let changed = updated.picture.roots[0].children[0].children[0].typed_events();
    assert!(matches!(&changed[0].actions[0].op,ActionOp::OpenPicture{name} if name=="Pop2"));
    assert_eq!(changed[0].actions[1], events[0].actions[1]);
}

#[test]
fn delete_group_takes_its_pictures() {
    let src = scratch("grp");
    make_project(&src);
    let mut project = PictureProject::open(&src).unwrap();
    project
        .new_picture(&NewPicture::popup("P1", "Pop", 10.0, 10.0))
        .unwrap();
    let report = project.delete_group("Pop").unwrap();
    assert!(report
        .warnings
        .iter()
        .any(|w| w.contains("picture(s) went")));
    assert_eq!(project.picture_names(), vec!["Seed"]);
}
