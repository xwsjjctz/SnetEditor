//! Offline, read-only picture queries. Only `annotate` writes a new, separate SVG.
use super::*;
use crate::args::picture_scene::{ContextArgs, Labels, SceneCommand, SelectMode};
use anyhow::{ensure, Context};
use serde_json::Value;
use snet_engineering::{
    picture_index::load_picture,
    picture_scene::{self as scene, Mode, SceneObject},
};
use snet_protocol::picture::{kind_name, render_svg, summarize_picture};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn run(command: SceneCommand, output: OutputFormat) -> Result<()> {
    let (root, key) = match &command {
        SceneCommand::Scene { source, .. }
        | SceneCommand::Hit { source, .. }
        | SceneCommand::Select { source, .. }
        | SceneCommand::Annotate { source, .. } => (&source.project, &source.picture),
        SceneCommand::Context(args) => (&args.source.project, &args.picture),
    };
    let (picture, dtx) = load_picture(root, key)
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("cannot load picture {key}"))?;
    let objects = scene::extract(&picture, &dtx);
    let summary = summarize_picture(&picture, &dtx);
    let kinds: BTreeMap<_, _> = objects
        .iter()
        .map(|o| (o.kind, kind_name(o.kind)))
        .collect();
    let mut report =
        json!({"schema_version":1, "picture":key,"summary":summary,"kind_names":kinds});
    let region_indices = |region: Option<[f64; 4]>| match region {
        Some(rect) => scene::select(&objects, rect, Mode::Intersects),
        None => (0..objects.len()).collect(),
    };
    let indices = match &command {
        SceneCommand::Scene { region, .. } => region_indices(*region),
        SceneCommand::Hit { at, tolerance, .. } => scene::hit(&objects, *at, *tolerance),
        SceneCommand::Select { rect, mode, .. } => {
            let mode = match mode {
                SelectMode::Contained => Mode::Contained,
                SelectMode::Intersects => Mode::Intersects,
                SelectMode::Center => Mode::Center,
            };
            scene::select(&objects, *rect, mode)
        }
        SceneCommand::Annotate {
            region,
            labels,
            out,
            ..
        } => {
            ensure!(
                out.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("svg")),
                "--out requires a new SVG file"
            );
            let mut indices = region_indices(*region);
            indices.retain(|&i| {
                let o = &objects[i];
                o.bounds.is_some()
                    && !matches!(o.kind, 1001 | 101)
                    && match labels {
                        Labels::Object => true,
                        Labels::Group => matches!(o.kind, 100 | 103),
                        Labels::Event => !o.events.is_empty(),
                        Labels::Link => !o.links.is_empty() || o.widget_tag.is_some(),
                    }
            });
            let (station, _) = key.split_once('/').context("invalid picture key")?;
            let gallery = root.join(station).join("pic/Gallery").canonicalize().ok();
            let svg = render_svg(&picture, &dtx, gallery.as_deref(), &Default::default());
            let annotated = scene::annotate(&svg, &objects, &indices)?;
            fs::File::create_new(out)?.write_all(annotated.as_bytes())?;
            report["output"] = json!(out);
            indices
        }
        SceneCommand::Context(args) => context(args, &objects, &mut report)?,
    };
    report["objects"] = Value::Array(indices.iter().map(|&i| json!(&objects[i])).collect());
    diagnostics::emit(Ok(report), output)
}

fn context(args: &ContextArgs, objects: &[SceneObject], report: &mut Value) -> Result<Vec<usize>> {
    // A drawing-only export can still answer geometry queries without a point catalog.
    let index = diagnostics::load(&args.source);
    let station = args.source.station;
    let focus: Vec<usize> = if let Some(at) = args.at {
        let hits = scene::hit(objects, at, 3.0);
        report["hit_paths"] = json!(hits.iter().map(|&i| &objects[i].path).collect::<Vec<_>>());
        hits.into_iter().take(1).collect()
    } else if let Some(id) = args.object {
        let found: Vec<_> = objects
            .iter()
            .enumerate()
            .filter_map(|(i, o)| (o.id == Some(id)).then_some(i))
            .collect();
        ensure!(found.len() <= 1, "ambiguous object id {id}");
        found
    } else {
        let tag = args.tag.as_deref().context("missing focus")?;
        let refs = index
            .as_ref()
            .map_err(|e| anyhow::anyhow!("--tag requires the project index: {e}"))?
            .find(tag, station)
            .map_err(anyhow::Error::msg)?;
        let paths: BTreeSet<_> = refs
            .iter()
            .filter(|r| r.picture == args.picture)
            .map(|r| r.object_path.as_str())
            .collect();
        objects
            .iter()
            .enumerate()
            .filter_map(|(i, o)| paths.contains(o.path.as_str()).then_some(i))
            .collect()
    };
    ensure!(
        !focus.is_empty(),
        "no matching focus object in {}",
        args.picture
    );
    let focus_paths: BTreeSet<_> = focus.iter().map(|&i| objects[i].path.as_str()).collect();
    report["focus_paths"] = json!(focus_paths);
    // Tree evidence and nearby geometry stay separate. A crossing pipe or adjacent
    // label is not a reason to attribute its point or action to this object.
    let mut nearby = BTreeSet::new();
    let mut ancestors = BTreeSet::new();
    for i in focus {
        let object = &objects[i];
        ancestors.extend(parents(&object.path));
        if let Some([x, y, w, h]) = object.bounds {
            let r = args.radius;
            let rect = [x - r, y - r, w + 2.0 * r, h + 2.0 * r];
            ensure!(
                rect.iter().all(|v| v.is_finite()),
                "context radius too large"
            );
            nearby.extend(scene::select(objects, rect, Mode::Intersects));
        }
    }
    let mut paths = BTreeSet::new();
    let mut members = Vec::new();
    let mut parents_only = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        if focus_paths.contains(o.path.as_str())
            || parents(&o.path).any(|path| focus_paths.contains(path))
        {
            paths.insert(o.path.as_str());
            members.push(i);
            nearby.remove(&i);
        } else if ancestors.contains(o.path.as_str()) {
            parents_only.push(o);
            nearby.remove(&i);
        }
    }
    report["ancestors"] = json!(parents_only);
    report["nearby"] = json!(nearby.iter().map(|&i| &objects[i]).collect::<Vec<_>>());
    report["evidence"] = match index {
        Ok(index) => index.picture_evidence(&args.picture, &paths, station),
        Err(error) => json!({"available":false, "warnings":[error.to_string()]}),
    };
    Ok(members)
}

fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(pos, _)| &path[..pos])
}
