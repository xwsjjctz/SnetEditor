//! Assemble separately labelled geometry, project records, and optional human evidence.
//! Neighborhood traversal is undirected; edge direction and provenance are never rewritten.
use super::{clusters, object_key, topology, Snapshot};
use crate::index::{drawing_graph, ProjectIndex};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub struct SpatialOptions {
    pub tolerance: f64,
    pub include_plain: bool,
    pub radius: f64,
}

fn spatial_edges(
    scene: &Snapshot,
    options: &SpatialOptions,
    edges: &mut Vec<Value>,
    warnings: &mut Vec<Value>,
) -> Result<()> {
    let pipes = topology(scene, options.tolerance, options.include_plain)?;
    let groups = clusters(scene, options.radius)?;
    for (layer, source) in [("topology", &pipes), ("clusters", &groups)] {
        for warning in source["warnings"].as_array().into_iter().flatten() {
            warnings.push(json!({"picture":scene.key,"layer":layer,"warning":warning}));
        }
    }
    if pipes["truncated"]
        .as_object()
        .is_some_and(|t| t.values().any(|v| v.as_u64().unwrap_or(0) > 0))
    {
        warnings
            .push(json!({"picture":scene.key,"layer":"topology","truncated":pipes["truncated"]}));
    }
    for contact in pipes["connections"]
        .as_array()
        .context("missing connections")?
    {
        let from = contact["from_path"]
            .as_str()
            .context("missing connection source")?;
        let to = contact["to_path"]
            .as_str()
            .context("missing connection target")?;
        edges.push(
            json!({"from":object_key(&scene.key,from),"to":object_key(&scene.key,to),
            "kind":"pipe_contact","direction":"unknown","status":"candidate","evidence":contact}),
        );
    }
    for group in groups["clusters"].as_array().context("missing clusters")? {
        let anchor = group["anchor_path"]
            .as_str()
            .context("missing cluster anchor")?;
        for (i, member) in group["member_paths"]
            .as_array()
            .context("missing cluster members")?
            .iter()
            .enumerate()
        {
            let path = member.as_str().context("invalid cluster path")?;
            if anchor != path {
                edges.push(
                    json!({"from":object_key(&scene.key,anchor),"to":object_key(&scene.key,path),
                    "kind":"cluster_member","direction":"unknown","status":"candidate",
                    "evidence":{"picture":scene.key,"anchor_path":anchor,"member":group["evidence"][i]}}),
                );
            }
        }
    }
    Ok(())
}

fn unique_instance(scenes: &[Snapshot], picture: &str, id: u32) -> Result<String> {
    let scene = scenes
        .iter()
        .find(|s| s.key == picture)
        .with_context(|| format!("picture {picture} not found"))?;
    let mut objects = scene.objects.iter().filter(|o| o.id == Some(id));
    let first = objects
        .next()
        .with_context(|| format!("object {id} missing from {picture}"))?;
    ensure!(
        objects.next().is_none(),
        "ambiguous object id {id} in {picture}"
    );
    Ok(object_key(picture, &first.path))
}

fn add_confirmations(
    scenes: &[Snapshot],
    nodes: &mut [Value],
    edges: &mut Vec<Value>,
    checked: &Value,
) -> Result<()> {
    let key = |reference: &Value| -> Result<String> {
        let picture = reference["picture"]
            .as_str()
            .context("missing confirmed picture")?;
        let id = reference["object"]
            .as_u64()
            .context("missing confirmed instance")?;
        unique_instance(scenes, picture, u32::try_from(id)?)
    };
    for record in checked["valid"]
        .as_array()
        .context("missing validated annotations")?
    {
        let from = key(&record["from"])?;
        let relation = record["relation"]
            .as_str()
            .context("missing annotation relation")?;
        if relation == "device_type" {
            let node = nodes
                .iter_mut()
                .find(|n| n["key"] == from)
                .context("missing device node")?;
            node["user_device_type"] = record.clone();
        } else {
            let to = key(&record["to"])?;
            edges.push(json!({"from":from,"to":to,"kind":relation,"status":"user_confirmed",
                "direction":if relation=="connected" {"unknown"} else {"from_to"},"evidence":record}));
        }
    }
    Ok(())
}

pub fn graph(
    scenes: &[Snapshot],
    index: Option<&ProjectIndex>,
    spatial: Option<SpatialOptions>,
    knowledge: Option<(&std::path::Path, &Value)>,
    focus: Option<(&str, u32, u8)>,
) -> Result<Value> {
    let mut base = match index {
        Some(index) => index.process_graph(scenes),
        None => drawing_graph(scenes),
    };
    let mut array = |key: &str| -> Result<Vec<Value>> {
        let Value::Array(items) = base[key].take() else {
            anyhow::bail!("missing {key} in indexed graph")
        };
        Ok(items)
    };
    let mut nodes = array("nodes")?;
    let mut edges = array("edges")?;
    let mut warnings = array("warnings")?;
    if let Some(options) = &spatial {
        for scene in scenes {
            spatial_edges(scene, options, &mut edges, &mut warnings)?;
        }
    }
    let checked = knowledge
        .map(|(root, doc)| super::check_knowledge(root, scenes, doc))
        .transpose()?;
    if let Some(checked) = &checked {
        add_confirmations(scenes, &mut nodes, &mut edges, checked)?;
    }
    let mut keys = BTreeSet::new();
    for n in &nodes {
        ensure!(
            keys.insert(n["key"].as_str().context("missing graph node key")?),
            "duplicate node key"
        );
    }
    for e in &edges {
        for k in ["from", "to"] {
            ensure!(
                keys.contains(e[k].as_str().context("missing graph endpoint")?),
                "missing graph node: {}",
                e[k]
            );
        }
    }
    let totals = (nodes.len(), edges.len());
    if let Some((picture, id, depth)) = focus {
        let start = unique_instance(scenes, picture, id)?;
        ensure!(
            keys.contains(start.as_str()),
            "focus object has no graph node"
        );
        let mut keep = BTreeSet::from([start]);
        for _ in 0..depth {
            let mut more = BTreeSet::new();
            for edge in &edges {
                let a = edge["from"].as_str().unwrap();
                let b = edge["to"].as_str().unwrap();
                if keep.contains(a) {
                    more.insert(b);
                }
                if keep.contains(b) {
                    more.insert(a);
                }
            }
            let old = keep.len();
            keep.extend(more.into_iter().map(str::to_owned));
            if keep.len() == old {
                break;
            }
        }
        nodes.retain(|n| keep.contains(n["key"].as_str().unwrap()));
        edges.retain(|e| {
            keep.contains(e["from"].as_str().unwrap()) && keep.contains(e["to"].as_str().unwrap())
        });
    }
    Ok(json!({"nodes":nodes,"edges":edges,"warnings":warnings,
        "coverage":{"pictures":scenes.len(),"indexed":index.is_some(),"spatial_candidates":spatial.is_some(),
            "total_nodes":totals.0,"total_edges":totals.1,"returned_nodes":nodes.len(),"returned_edges":edges.len()},
        "knowledge_rejected":checked.as_ref().map(|v|&v["rejected"]),
        "knowledge_project":checked.as_ref().map(|v|&v["project"]),"focus":focus.map(|(picture,id,depth)|json!({"picture":picture,"object":id,"depth":depth}))}))
}

/// Use generated identifiers; project strings only appear as quoted plain labels.
pub fn dot(report: &Value) -> Result<String> {
    use std::fmt::Write;
    let quote = |s: &str| {
        s.chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    };
    let mut out = String::from("digraph evidence {\nrankdir=LR;\n");
    let mut ids = BTreeMap::new();
    for (i, node) in report["nodes"]
        .as_array()
        .context("graph nodes missing")?
        .iter()
        .enumerate()
    {
        let key = node["key"].as_str().context("missing node key")?;
        ids.insert(key, i);
        let label = node["name"]
            .as_str()
            .or_else(|| node["tag"].as_str())
            .unwrap_or("");
        writeln!(out, "n{i} [label=\"{}\\n{}\"];", quote(key), quote(label))?;
    }
    for edge in report["edges"].as_array().context("graph edges missing")? {
        let id = |k: &str| {
            ids.get(edge[k].as_str().unwrap_or_default())
                .context("unknown endpoint")
        };
        let status = edge["status"].as_str().unwrap_or("unknown");
        let style = match status {
            "candidate" | "ambiguous" => "style=dashed,color=gray",
            "user_confirmed" => "penwidth=2,color=darkgreen",
            _ => "style=solid",
        };
        let direction = if edge["direction"] == "unknown" {
            ",dir=none"
        } else {
            ""
        };
        writeln!(
            out,
            "n{} -> n{} [label=\"{} / {}\",{style}{direction}];",
            id("from")?,
            id("to")?,
            quote(edge["kind"].as_str().unwrap_or("?")),
            quote(status)
        )?;
    }
    out.push_str("}\n");
    Ok(out)
}
