//! Models every picture of a real local project and reports how many dynamic links and event
//! actions the backend can handle. Ignored by default; nothing from the project is stored.
//!
//! ```powershell
//! $env:SNET_PICTURE_PROJECT = "C:\path\to\Project"
//! cargo test -p snet-hmi --test pictures_local -- --ignored --nocapture
//! ```

#[path = "pictures_support.rs"]
mod support;

use serde_json::Value;
use snet_hmi::{
    core::{Tag, TagId, TagRegistry, ValueKind},
    pictures::PictureService,
    HmiConfig,
};
use snet_protocol::project::{parse_project_directory, ProjectValueType};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use support::*;

fn registry(project: &std::path::Path) -> TagRegistry {
    let catalog = parse_project_directory(project, None).expect("project points");
    TagRegistry::new(
        catalog
            .points
            .iter()
            .map(|point| Tag {
                id: TagId {
                    station: point.station,
                    index: point.packed_index,
                },
                name: point.tag.clone(),
                comment: point.comment.clone(),
                unit: point.unit.clone(),
                kind: match point.value_type {
                    ProjectValueType::Float32 => ValueKind::Float,
                    ProjectValueType::Int32 => ValueKind::Int,
                    ProjectValueType::Unknown => ValueKind::Other,
                },
                range: match (point.engineering_low, point.engineering_high) {
                    (Some(low), Some(high)) => Some((f64::from(low), f64::from(high))),
                    _ => None,
                },
                io: None,
                group: None,
                info_id: point.info_id,
                alarm: None,
            })
            .collect(),
    )
}

/// Coarse bucket of an `unsupported` / `unavailable` reason, so the report stays short.
fn bucket(reason: &str) -> String {
    for (needle, name) in [
        (
            "script outside the supported expression subset",
            "script outside the supported subset",
        ),
        ("expression not parsed", "expression not parsed"),
        (
            "not a record-point attribute",
            "template pin / unknown attribute",
        ),
        ("unknown record point", "unknown record point"),
        ("unknown pin", "unknown block pin (no resolver in this run)"),
        ("unknown item", "unknown item"),
        (
            "no gallery-instance binding",
            "relative item without instance binding",
        ),
        ("time-format", "time-format rule"),
        ("not mapped", "attribute not mapped (AS/FC)"),
        ("no live value", "no live value"),
        ("empty expression", "empty expression"),
        ("link rule", "other link rule"),
        (
            "relative to a gallery instance",
            "relative target without instance",
        ),
        ("neither a record point", "target not in registry"),
        ("text", "text value on numeric path"),
    ] {
        if reason.contains(needle) {
            return name.to_owned();
        }
    }
    reason.chars().take(60).collect()
}

fn walk<'a>(node: &'a Value, visit: &mut dyn FnMut(&'a Value)) {
    visit(node);
    for child in node["children"].as_array().into_iter().flatten() {
        walk(child, visit);
    }
}

#[tokio::test]
#[ignore = "needs a local project: set SNET_PICTURE_PROJECT"]
async fn model_every_picture_of_a_local_project() {
    let Some(project) = std::env::var_os("SNET_PICTURE_PROJECT").map(PathBuf::from) else {
        eprintln!("SNET_PICTURE_PROJECT not set; skipping");
        return;
    };
    let registry = registry(&project);
    let tags = registry.len();
    // Every point reads 1.0, so "unavailable" only shows points missing from the registry.
    let live: Vec<(u16, f64)> = registry.all().iter().map(|t| (t.id.index, 1.0)).collect();
    let config = HmiConfig {
        project: Some(project),
        ..HmiConfig::default()
    };
    let service = PictureService::start(
        &config,
        Arc::new(registry),
        Arc::new(FakeLive::with(&live)),
        Arc::new(NoSymbols),
    )
    .await
    .unwrap();
    let list = service.list().unwrap();
    let names: Vec<String> = list["pictures"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["file"] == true)
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(!names.is_empty(), "no pictures found in the project");

    let mut link_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut link_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut examples: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut draft_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut draft_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let (mut objects, mut body_bytes, mut widgets_bound, mut widgets_total) = (0, 0, 0, 0);
    let mut duplicate_ids = 0;

    for name in &names {
        let cached = service.picture(name).expect("picture");
        body_bytes += cached.body.len();
        let model: Value = serde_json::from_slice(&cached.body).unwrap();
        let mut ids = std::collections::HashSet::new();
        let mut with_events: Vec<(String, Vec<String>)> = Vec::new();
        for root in model["objects"].as_array().unwrap() {
            walk(root, &mut |node| {
                objects += 1;
                if !ids.insert(node["id"].as_str().unwrap().to_owned()) {
                    duplicate_ids += 1;
                }
                if let Some(widget) = node.get("widget") {
                    if widget["type"] == "value_box" || widget["type"] == "bar" {
                        widgets_total += 1;
                        widgets_bound += usize::from(!widget["bound_tag"].is_null());
                    }
                }
                let events = node["events"].as_array().unwrap();
                if !events.is_empty() {
                    with_events.push((
                        node["id"].as_str().unwrap().to_owned(),
                        events
                            .iter()
                            .map(|e| e["kind"].as_str().unwrap().to_owned())
                            .collect(),
                    ));
                }
            });
        }

        let state = service.state(name, &Default::default()).unwrap();
        for (key, value) in state["values"].as_object().unwrap() {
            let (kind, reason) = if let Some(reason) = value.get("unsupported") {
                ("unsupported", reason.as_str())
            } else if let Some(reason) = value.get("unavailable") {
                ("unavailable", reason.as_str())
            } else {
                ("supported", None)
            };
            *link_counts.entry(kind).or_default() += 1;
            if let Some(reason) = reason {
                let bucket = bucket(reason);
                *link_reasons.entry(bucket.clone()).or_default() += 1;
                let samples = examples.entry(bucket).or_default();
                if samples.len() < 4 {
                    samples.push(format!("{name} {key}: {reason}"));
                }
            }
        }

        for (object, kinds) in with_events {
            for kind in kinds {
                let result = service
                    .resolve(name, &object, &serde_json::json!({"event": kind}))
                    .expect("resolve");
                for draft in result["drafts"].as_array().unwrap() {
                    let kind = draft["kind"].as_str().unwrap();
                    let label = match kind {
                        "op" => format!(
                            "op/{}{}",
                            draft["op"]["operation"].as_str().unwrap(),
                            if draft["dialog"].is_null() {
                                ""
                            } else {
                                "+dialog"
                            }
                        ),
                        other => other.to_owned(),
                    };
                    *draft_counts.entry(label).or_default() += 1;
                    if let Some(reason) = draft["unsupported"].as_str() {
                        *draft_reasons.entry(bucket(reason)).or_default() += 1;
                    }
                }
            }
        }
    }

    println!("registry tags: {tags}");
    println!(
        "pictures modelled: {} ({} KiB of JSON)",
        names.len(),
        body_bytes / 1024
    );
    println!("objects: {objects}, duplicate object ids: {duplicate_ids}");
    println!("value widgets bound to a registry point: {widgets_bound}/{widgets_total}");
    println!("dynamic links: {link_counts:?}");
    for (reason, count) in &link_reasons {
        println!("  link {count:>6}  {reason}");
    }
    if std::env::var_os("SNET_PICTURE_EXAMPLES").is_some() {
        for (bucket, samples) in &examples {
            println!("examples for {bucket}:");
            for sample in samples {
                println!("    {sample}");
            }
        }
    }
    println!("event drafts: {draft_counts:?}");
    for (reason, count) in &draft_reasons {
        println!("  draft {count:>5}  {reason}");
    }
    assert_eq!(duplicate_ids, 0, "object ids must be unique per picture");
}
