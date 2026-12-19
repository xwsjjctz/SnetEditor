//! Read-only layout suggestions. Move targets are explicit IDs, not template matches.
use super::Snapshot;
use crate::picture_admin::actions::{validate_moves, PicOp};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub enum Arrangement {
    Start,
    Center,
    End,
    Distribute,
}

/// Align to the first selected box or distribute by equal free space between edges.
/// Distribution preserves both outside objects. Reject negative gaps instead of overlapping.
pub fn layout(scene: &Snapshot, ids: &[u32], vertical: bool, mode: Arrangement) -> Result<Value> {
    let (station, picture) = scene.key.split_once('/').context("invalid picture key")?;
    let axis = usize::from(vertical);
    ensure!(ids.len() >= 2, "select at least two instance IDs");
    let mut boxes = Vec::new();
    ensure!(
        ids.len() <= scene.objects.len(),
        "more selected IDs than objects"
    );
    for &id in ids {
        let obj = scene
            .objects
            .iter()
            .find(|o| o.id == Some(id))
            .with_context(|| format!("missing instance {id}"))?;
        let bounds = obj
            .bounds
            .with_context(|| format!("unsupported geometry for {id}"))?;
        boxes.push((id, bounds));
    }
    let mut deltas = vec![0.0; boxes.len()];
    let mut gap = None;
    if matches!(mode, Arrangement::Distribute) {
        let last = boxes.len() - 1;
        ensure!(last >= 2, "distribution needs at least three instances");
        boxes.sort_by(|a, b| a.1[axis].total_cmp(&b.1[axis]));
        let occupied: f64 = boxes[..last].iter().map(|(_, b)| b[axis + 2]).sum();
        let space = (boxes[last].1[axis] - boxes[0].1[axis] - occupied) / last as f64;
        ensure!(
            space.is_finite() && space >= 0.,
            "insufficient room for non-overlapping distribution"
        );
        gap = Some(space);
        let mut cursor = boxes[0].1[axis];
        for i in 1..last {
            cursor += boxes[i - 1].1[axis + 2] + space;
            deltas[i] = cursor - boxes[i].1[axis];
        }
    } else {
        let factor = match mode {
            Arrangement::Start => 0.,
            Arrangement::Center => 0.5,
            Arrangement::End => 1.,
            Arrangement::Distribute => unreachable!(),
        };
        let anchor = |b: &[f64; 4]| b[axis] + factor * b[axis + 2];
        for (i, (_, bounds)) in boxes.iter().enumerate() {
            deltas[i] = anchor(&boxes[0].1) - anchor(bounds);
        }
    }
    let moves: Vec<_> = boxes
        .iter()
        .zip(deltas)
        .map(|(&(id, _), d)| if vertical { (id, 0., d) } else { (id, d, 0.) })
        .collect();
    validate_moves(&scene.picture, &moves)?;
    let mut changes = Vec::new();
    let mut ops = Vec::new();
    for ((_, before), (object, dx, dy)) in boxes.into_iter().zip(moves) {
        if dx.abs() < 1e-8 && dy.abs() < 1e-8 {
            continue;
        }
        let after = [before[0] + dx, before[1] + dy, before[2], before[3]];
        changes.push(json!({"id":object,"before":before,"after":after}));
        ops.push(PicOp::MoveObject {
            picture: picture.into(),
            object,
            dx,
            dy,
        });
    }
    Ok(
        json!({"picture":scene.key,"data":station,"gap":gap,"changes":changes,"spec":{"ops":ops},
        "preview_only":true,"verified_against_vendor":false,
        "limitations":["Static boxes only. Connections, visibility and overlap with other objects are not checked."]}),
    )
}
