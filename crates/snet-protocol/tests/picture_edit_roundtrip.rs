//! Byte-identity round trip of the picture writers over real local projects.
//!
//! `#[ignore]`: needs `SNET_PICTURE_PROJECTS` (a path list, `;` on Windows) of UWin project
//! folders. Run with
//! `SNET_PICTURE_PROJECTS=<dir1>;<dir2> cargo test -p snet-protocol --test picture_edit_roundtrip -- --ignored --nocapture`.
//! Projects are only read; everything is compared in memory.

use std::{fs, path::Path};

use snet_protocol::blackbox::{decode_project_file, reencode_project_file_resized};
use snet_protocol::picture::{decode_picture_text, PictureObject};
use snet_protocol::picture_edit::{
    events_to_lines, link_lines, recount_prop, DtxFile, IniFile, PicDocument, PicGroupFile,
    PicProjectFile,
};
use snet_protocol::picture_runtime::Link;

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn count_mismatches(object: &PictureObject, bad: &mut usize) {
    for prop in &object.props {
        let mut copy = prop.clone();
        recount_prop(&mut copy);
        if copy.class != prop.class {
            *bad += 1;
        }
    }
    for child in &object.children {
        count_mismatches(child, bad);
    }
}

/// Physical lines of a record (a multi-line text may be one element of the typed output).
fn physical(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .flat_map(|l| l.split('\n').map(str::to_owned).collect::<Vec<_>>())
        .collect()
}

/// A hand-edited file can carry a count line that no longer matches (the vendor reader
/// ignores it). Compare modulo digit-only lines that directly follow a record tag.
fn same_modulo_counts(a: &[String], b: &[String]) -> bool {
    let (a, b) = (physical(a), physical(b));
    if a.len() != b.len() {
        return false;
    }
    let mut after_tag = true;
    for (x, y) in a.iter().zip(&b) {
        let counts =
            after_tag && x.trim().parse::<u32>().is_ok() && y.trim().parse::<u32>().is_ok();
        if x != y && !counts {
            return false;
        }
        after_tag = matches!(x.as_str(), "<L>" | "<r_l>" | "<r_st>" | "<r_f>" | "<r_dt>");
    }
    true
}

/// (events differing, links differing, objects with events)
fn typed_mismatches(object: &PictureObject, bad: &mut (usize, usize, usize)) {
    if !object.events.is_empty() {
        bad.2 += 1;
        let typed = object.typed_events();
        let rewritten = events_to_lines(&typed);
        if !same_modulo_counts(&rewritten, &object.events) {
            bad.0 += 1;
        }
    }
    for prop in &object.props {
        for link in &prop.links {
            let typed = Link::parse(link);
            let rewritten = link_lines(&typed);
            if Link::parse(&rewritten) != typed || !same_modulo_counts(&rewritten, link) {
                bad.1 += 1;
            }
        }
    }
    for child in &object.children {
        typed_mismatches(child, bad);
    }
}

fn is_container(bytes: &[u8]) -> bool {
    bytes.starts_with(b"CRPTUWN1") || (bytes.len() >= 2 && bytes[0] == 0x43 && bytes[1] == 2)
}

#[test]
#[ignore = "needs SNET_PICTURE_PROJECTS pointing at real UWin projects"]
fn local_projects_round_trip_byte_for_byte() {
    let Some(list) = std::env::var_os("SNET_PICTURE_PROJECTS") else {
        println!("skipping: SNET_PICTURE_PROJECTS not set");
        return;
    };
    let mut failures = Vec::new();
    let mut counts = std::collections::BTreeMap::<&str, (usize, usize)>::new();
    let mut note = |kind: &'static str, ok: bool, what: String| {
        let entry = counts.entry(kind).or_default();
        entry.0 += 1;
        if ok {
            entry.1 += 1;
        } else {
            failures.push(format!("{kind}: {what}"));
        }
    };
    for project in std::env::split_paths(&list) {
        let mut files = Vec::new();
        walk(&project, &mut files);
        for file in files {
            let Some(parent) = file.parent().and_then(|p| p.file_name()) else {
                continue;
            };
            if !file.components().any(|c| c.as_os_str() == "pic") {
                continue;
            }
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            let ext = file
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let label = format!("{}/{}", parent.to_string_lossy(), name);
            let Ok(bytes) = fs::read(&file) else { continue };
            match (ext.as_str(), name.as_str()) {
                ("pic" | "glr", _) => {
                    let plain = if is_container(&bytes) {
                        decode_project_file(&bytes).unwrap()
                    } else {
                        bytes.clone()
                    };
                    let text = decode_picture_text(&bytes).unwrap();
                    let doc = PicDocument::parse(&text).unwrap();
                    let out = doc.to_bytes().unwrap();
                    if out != plain {
                        let at = out
                            .iter()
                            .zip(&plain)
                            .position(|(a, b)| a != b)
                            .unwrap_or(out.len().min(plain.len()));
                        let show = |bytes: &[u8]| {
                            let from = at.saturating_sub(40);
                            let to = (at + 40).min(bytes.len());
                            format!("{:?}", String::from_utf8_lossy(&bytes[from..to]))
                        };
                        println!(
                            "DIFF {label} at {at} (len {} vs {}):\n  ours {}\n  orig {}",
                            out.len(),
                            plain.len(),
                            show(&out),
                            show(&plain)
                        );
                    }
                    note("pic/glr plaintext", out == plain, label.clone());
                    let mut bad = 0;
                    let mut typed = (0, 0, 0);
                    for root in &doc.picture.roots {
                        count_mismatches(root, &mut bad);
                        typed_mismatches(root, &mut typed);
                    }
                    note("prop count lines recomputed", bad == 0, label.clone());
                    if typed.0 + typed.1 > 0 {
                        println!(
                            "TYPED {label}: {} events, {} links differ",
                            typed.0, typed.1
                        );
                    }
                    note(
                        "typed events/links re-written",
                        typed.0 + typed.1 == 0,
                        label.clone(),
                    );
                    if is_container(&bytes) {
                        let packed = reencode_project_file_resized(&bytes, &out).unwrap();
                        note("pic/glr container", packed == bytes, label);
                    }
                }
                ("dtx", _) => {
                    let dtx = DtxFile::parse(&bytes).unwrap();
                    note("dtx", dtx.to_bytes() == bytes, label);
                }
                ("cfg", "PicGroup.cfg") => {
                    let plain = decode_project_file(&bytes).unwrap();
                    let groups = PicGroupFile::parse(&plain).unwrap();
                    note(
                        "PicGroup.cfg plaintext",
                        groups.to_bytes() == plain,
                        label.clone(),
                    );
                    let packed = reencode_project_file_resized(&bytes, &groups.to_bytes()).unwrap();
                    note("PicGroup.cfg container", packed == bytes, label);
                }
                ("cfg", "PicProject.cfg") => {
                    let plain = decode_project_file(&bytes).unwrap();
                    let project = PicProjectFile::parse(&plain).unwrap();
                    note(
                        "PicProject.cfg plaintext",
                        project.to_bytes() == plain,
                        label.clone(),
                    );
                    let packed =
                        reencode_project_file_resized(&bytes, &project.to_bytes()).unwrap();
                    note("PicProject.cfg container", packed == bytes, label);
                }
                (
                    "cfg",
                    "keyboard.cfg" | "AutoRunPrg.cfg" | "MakerSetting.cfg" | "PicScript.cfg",
                ) => {
                    let ini = IniFile::parse(&bytes);
                    note("small .cfg", ini.to_bytes().unwrap() == bytes, label);
                }
                _ => {}
            }
        }
    }
    for (kind, (total, ok)) in &counts {
        println!("{kind}: {ok}/{total} identical");
    }
    for failure in failures.iter().take(40) {
        println!("MISMATCH {failure}");
    }
    assert!(failures.is_empty(), "{} mismatches", failures.len());
}

/// Edit flow on the real projects: everything happens in memory and in a scratch directory.
#[test]
#[ignore = "needs SNET_PICTURE_PROJECTS pointing at real UWin projects"]
fn local_projects_edit_flow_into_scratch_copy() {
    use snet_protocol::picture_edit::{
        add_child, build_shape, canvas_id, colorref, NewPicture, NewShape, PictureProject,
    };
    let Some(list) = std::env::var_os("SNET_PICTURE_PROJECTS") else {
        println!("skipping: SNET_PICTURE_PROJECTS not set");
        return;
    };
    for (n, project_dir) in std::env::split_paths(&list).enumerate() {
        let Some(pic_dir) = ["Data63", "Data64", "Data62"]
            .iter()
            .map(|d| project_dir.join(d).join("pic"))
            .find(|p| p.join("PicGroup.cfg").exists())
        else {
            continue;
        };
        let mut project = PictureProject::open(&pic_dir).unwrap();
        assert!(
            project.groups().is_dfs_ordered(),
            "group file order is depth first"
        );
        let first_popup = project
            .groups()
            .pictures()
            .find(|(_, i)| i.kind() == Some(1))
            .map(|(s, i)| (s.name.clone(), i.name.clone()));
        let (group, existing) = first_popup.expect("a popup group");
        // No-op edit of one picture: the saved .pic is the same file.
        project
            .edit(&existing, |_, _, _| Ok(Default::default()))
            .unwrap();
        // A new popup with a rectangle in it, then a rename.
        let name = "ZZ_NEW";
        project
            .new_picture(&NewPicture::popup(name, &group, 200.0, 100.0))
            .unwrap();
        project
            .edit(name, |doc, _, alloc| {
                let canvas = canvas_id(&doc.picture).unwrap();
                let id = alloc.alloc();
                add_child(
                    doc,
                    canvas,
                    build_shape(
                        &NewShape::Rect {
                            fill: colorref(1, 2, 3),
                            line_color: 0,
                        },
                        1.0,
                        2.0,
                        3.0,
                        4.0,
                        id,
                        canvas,
                    ),
                )
            })
            .unwrap();
        project.rename_picture(name, "ZZ_NEW2", true).unwrap();
        let out = std::env::temp_dir().join(format!("snet_pic_edit_real_{n}"));
        let _ = fs::remove_dir_all(&out);
        let summary = project.save_to(&out.join("pic"), true).unwrap();
        println!(
            "project {n}: wrote {} files, copied {} unchanged",
            summary.written.len(),
            summary.copied_unchanged
        );
        // The unchanged picture is byte identical to the source file.
        assert_eq!(
            fs::read(out.join("pic").join(format!("{existing}.pic"))).unwrap(),
            fs::read(pic_dir.join(format!("{existing}.pic"))).unwrap()
        );
        // The result opens again and holds the new picture.
        let mut again = PictureProject::open(out.join("pic")).unwrap();
        assert!(again.picture("ZZ_NEW2").is_ok());
        assert_eq!(again.picture_names().len(), project.picture_names().len());
        let _ = fs::remove_dir_all(&out);
    }
}
