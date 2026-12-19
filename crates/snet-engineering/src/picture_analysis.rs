//! Project-local picture analysis. No project conventions, inferred identities or caches
//! are shared across requests. Template equality describes geometry, not equipment identity.
use crate::{
    picture_index,
    picture_scene::{self, SceneObject},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use snet_protocol::picture::{kind_name, Picture};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

mod atlas;
mod bindings;
mod diff;
mod layout;
pub use layout::{layout, Arrangement};
mod graph;
mod profile;
mod signature;
mod topology;
pub use graph::{dot, graph, SpatialOptions};
mod clusters;
mod knowledge;
mod preview;
mod template;
pub use clusters::clusters;
pub use knowledge::{check_knowledge, knowledge_seed};
pub use preview::preview;
pub use template::{extract_template, plan_template};
pub use topology::topology;

/// Paths are decimal child indices separated by slashes, unique within a picture.
pub fn object_key(picture: &str, path: &str) -> String {
    format!("object:{picture}#{path}")
}

pub use atlas::atlas;
pub use bindings::{bindings, devices};
pub use diff::diff;
pub use profile::{conventions, profile};

// The regular renderer puts raw event/link excerpts into <title> for local
// inspection. Standalone exports only need the geometry and our own labels.
fn without_titles(mut svg: &str) -> String {
    let mut out = String::with_capacity(svg.len());
    while let Some((head, tail)) = svg.split_once("<title>") {
        out.push_str(head);
        svg = tail.split_once("</title>").map_or("", |(_, rest)| rest);
    }
    out.push_str(svg);
    out
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub key: String,
    pub picture: Picture,
    pub objects: Vec<SceneObject>,
    pub dtx: HashMap<u32, Vec<u8>>,
}

impl Snapshot {
    fn new(key: String, picture: Picture, dtx: HashMap<u32, Vec<u8>>) -> Self {
        let objects = picture_scene::extract(&picture, &dtx);
        Self {
            key,
            picture,
            objects,
            dtx,
        }
    }

    pub fn load(root: &Path, key: &str) -> Result<Self> {
        let (picture, dtx) = picture_index::load_picture(root, key)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("cannot load picture {key}"))?;
        Ok(Self::new(key.into(), picture, dtx))
    }
}

/// A single requested picture must load. A project-wide survey can still report partial
/// coverage, but never represents a completely unreadable project as an empty one.
pub fn survey(root: &Path, picture: Option<&str>) -> Result<(Vec<Snapshot>, Vec<String>)> {
    if let Some(key) = picture {
        return Ok((vec![Snapshot::load(root, key)?], Vec::new()));
    }
    let mut warnings = Vec::new();
    let mut scenes = Vec::new();
    for (key, file) in picture_index::picture_files(root, &mut warnings) {
        match picture_index::load_file(&file) {
            Ok((pic, dtx)) => scenes.push(Snapshot::new(key, pic, dtx)),
            Err(error) => warnings.push(format!("{key}: {error}")),
        }
    }
    ensure!(
        !scenes.is_empty(),
        "no readable DataNN/pic pictures in {}: {}",
        root.display(),
        warnings.join("; ")
    );
    Ok((scenes, warnings))
}

/// Contiguous preorder slice in one snapshot, including the root.
#[derive(Debug, Clone, Copy)]
pub struct Instance {
    pub scene: usize,
    pub start: usize,
    pub end: usize,
}

impl Instance {
    pub fn describe(self, scenes: &[Snapshot]) -> Value {
        let scene = &scenes[self.scene];
        let o = &scene.objects[self.start];
        json!({"picture":scene.key,"path":o.path,"id":o.id,"name":o.name,"kind":o.kind,
            "type":kind_name(o.kind),"bounds":o.bounds,"objects":self.end-self.start})
    }
}

#[derive(Debug)]
pub struct Pattern {
    pub id: String,
    pub instances: Vec<Instance>,
}

impl Pattern {
    pub fn describe(&self, scenes: &[Snapshot], limit: usize) -> Value {
        let examples: Vec<_> = self
            .instances
            .iter()
            .take(limit)
            .map(|i| i.describe(scenes))
            .collect();
        json!({"pattern":self.id,"count":self.instances.len(),"examples":examples,
            "omitted":self.instances.len()-examples.len()})
    }
}

/// By default, compare whole top-level groups and independent shapes. Never turn
/// proximity into a group. For `similar`, allow looking up a child in its own right.
pub fn patterns(
    scenes: &[Snapshot],
    include_parts: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<Pattern>> {
    let mut buckets: BTreeMap<String, Vec<Instance>> = BTreeMap::new();
    for (scene, snapshot) in scenes.iter().enumerate() {
        let objects = &snapshot.objects;
        let mut start = 0;
        let mut skipped = 0;
        while start < objects.len() {
            let root = &objects[start];
            if matches!(root.kind, 101 | 1001) {
                start += 1;
                continue;
            }
            let prefix = format!("{}/", root.path);
            let end = start
                + 1
                + objects[start + 1..]
                    .iter()
                    .take_while(|o| o.path.starts_with(&prefix))
                    .count();
            if let Some(key) = signature::signature(&objects[start..end]) {
                buckets
                    .entry(key)
                    .or_default()
                    .push(Instance { scene, start, end });
            } else {
                skipped += 1;
            }
            start = if include_parts { start + 1 } else { end };
        }
        if skipped > 0 {
            warnings.push(format!(
                "{}: {skipped} candidate(s) without usable geometry",
                snapshot.key
            ));
        }
    }
    let mut templates = Vec::with_capacity(buckets.len());
    let mut ids = HashSet::new();
    for (key, instances) in buckets {
        // The compact display ID is never the grouping key. Reject ambiguity rather
        // than letting one pattern refer to another when the survey scope changes.
        let id = format!("T{:08X}", snet_protocol::crc32::ieee(key.as_bytes()));
        ensure!(ids.insert(id.clone()), "ambiguous template label {id}");
        templates.push(Pattern { id, instances });
    }
    templates.sort_by(|a, b| {
        b.instances
            .len()
            .cmp(&a.instances.len())
            .then(a.id.cmp(&b.id))
    });
    Ok(templates)
}
