//! The faceplate inventory: loaded once from the project (or injected by tests) and indexed by
//! popup symbol.

use crate::core::TagRegistry;
use crate::HmiConfig;
use snet_apu::analysis::{TagInfo, TagMap};
use snet_apu::faceplate::{enumerate, FaceplateInventory, FaceplateTarget, TargetKind};
use snet_apu::{inspect_project, ApuOptions};
use std::collections::HashMap;

pub struct Inventory {
    raw: FaceplateInventory,
    by_key: HashMap<String, usize>,
}

impl Inventory {
    pub fn new(raw: FaceplateInventory) -> Self {
        let mut by_key = HashMap::new();
        for (at, target) in raw.targets.iter().enumerate() {
            by_key
                .entry(target.popup_symbol().to_uppercase())
                .or_insert(at);
        }
        Self { raw, by_key }
    }

    pub fn targets(&self) -> &[FaceplateTarget] {
        &self.raw.targets
    }

    pub fn target(&self, key: &str) -> Option<&FaceplateTarget> {
        self.by_key
            .get(&key.trim().to_uppercase())
            .map(|&at| &self.raw.targets[at])
    }
}

pub fn target_kind_name(kind: TargetKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Record points by packed index, for naming pins. An index shared by two control stations
/// carries no name rather than a possibly wrong one.
pub fn tag_map(registry: &TagRegistry) -> TagMap {
    let mut counts: HashMap<u16, usize> = HashMap::new();
    for tag in registry.all() {
        *counts.entry(tag.id.index).or_default() += 1;
    }
    registry
        .all()
        .iter()
        .filter(|tag| counts.get(&tag.id.index) == Some(&1))
        .map(|tag| {
            (
                u32::from(tag.id.index),
                TagInfo {
                    tag: tag.name.clone(),
                    comment: tag.comment.clone().unwrap_or_default(),
                    engineering_low: tag.range.map(|(low, _)| low as f32),
                    engineering_high: tag.range.map(|(_, high)| high as f32),
                },
            )
        })
        .collect()
}

/// Parse the project and enumerate the faceplate targets of the control-station dataset.
/// Blocking (reads and decrypts project files); call from `spawn_blocking`.
pub fn load_project_inventory(
    config: &HmiConfig,
    registry: &TagRegistry,
) -> anyhow::Result<FaceplateInventory> {
    let Some(project) = config.project.as_ref() else {
        return Ok(FaceplateInventory::default());
    };
    let options = ApuOptions {
        system_dir: config.system_dir.clone(),
        platform: None,
    };
    let report = inspect_project(project, &options)
        .map_err(|error| anyhow::anyhow!("apu project inspection failed: {error}"))?;
    let wanted = config.data_directory.as_deref().unwrap_or("Data01");
    let prefix = format!("{}/", wanted.trim_end_matches(['/', '\\']));
    let dataset = report
        .datasets
        .iter()
        .find(|dataset| {
            let directory = dataset.directory.replace('\\', "/");
            directory.eq_ignore_ascii_case(wanted)
                || directory
                    .to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
        })
        .or_else(|| report.datasets.first());
    let Some(dataset) = dataset else {
        return Ok(FaceplateInventory::default());
    };
    Ok(enumerate(&dataset.document, Some(&tag_map(registry))))
}
