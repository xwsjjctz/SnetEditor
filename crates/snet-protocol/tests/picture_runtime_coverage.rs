//! Coverage check of the picture runtime decoder over real local projects.
//!
//! Set `SNET_PICTURE_PROJECTS` to a path list (`;` on Windows, `:` elsewhere) of UWin
//! project folders. Every `Data*/pic/*.pic` (and gallery `.glr`) is decoded and the
//! number of events, actions and links plus any variant the decoder could not name is
//! printed (`--nocapture`). Without the variable the test prints `skipping` and passes,
//! like the other tests that depend on local material.

use std::{fs, path::Path};

use snet_protocol::picture::{decode_picture_text, parse_picture};
use snet_protocol::picture_runtime::RuntimeCoverage;

fn collect(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("pic" | "glr")
        ) {
            out.push(path);
        }
    }
}

#[test]
fn local_pictures_decode_without_unknown_variants() {
    let Some(list) = std::env::var_os("SNET_PICTURE_PROJECTS") else {
        println!("skipping: SNET_PICTURE_PROJECTS not set");
        return;
    };
    let mut files = Vec::new();
    for project in std::env::split_paths(&list) {
        collect(&project, &mut files);
    }
    let mut total = RuntimeCoverage::default();
    let mut pictures = 0;
    let mut unparsed = 0;
    for file in &files {
        let Ok(bytes) = fs::read(file) else { continue };
        let Ok(text) = decode_picture_text(&bytes) else {
            unparsed += 1;
            continue;
        };
        let Ok(picture) = parse_picture(&text) else {
            unparsed += 1;
            continue;
        };
        pictures += 1;
        total.add_picture(&picture);
    }
    println!(
        "pictures {pictures} (not decodable {unparsed}); events {} actions {} links {}",
        total.events, total.actions, total.links
    );
    for (name, ids) in [
        (
            "unknown event ids",
            total
                .unknown_event_ids
                .iter()
                .map(|v| *v as i64)
                .collect::<Vec<_>>(),
        ),
        (
            "unknown action codes",
            total
                .unknown_action_codes
                .iter()
                .map(|v| *v as i64)
                .collect(),
        ),
        ("unknown link rules", total.unknown_link_rules.clone()),
        ("unknown param types", total.unknown_param_types.clone()),
        ("unknown script types", total.unknown_script_types.clone()),
    ] {
        let mut ids = ids;
        ids.sort_unstable();
        ids.dedup();
        println!("{name}: {ids:?}");
    }
    assert!(total.unknown_event_ids.is_empty());
    assert!(total.unknown_action_codes.is_empty());
    assert!(total.unknown_link_rules.is_empty());
    assert!(total.unknown_param_types.is_empty());
    assert!(total.unknown_script_types.is_empty());
}
