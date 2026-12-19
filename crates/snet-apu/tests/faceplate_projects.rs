//! Opt-in survey of the faceplate enumerator on real engineering projects.
//!
//! Nothing about the projects is committed: point `SNET_FACEPLATE_PROJECTS` at one or more
//! project directories (separated by `;`) and run
//!
//! ```text
//! SNET_FACEPLATE_PROJECTS="C:\proj\A;C:\proj\B" cargo test -p snet-apu --test faceplate_projects -- --ignored --nocapture
//! ```
//!
//! It prints the counts per kind, how many operations are available, and every pin the mapper
//! could not place. Without the variable the test passes without doing anything.

use snet_apu::{
    analysis::{TagInfo, TagMap},
    faceplate::{enumerate, OperationKind, TargetKind},
    inspect_project, ApuOptions,
};
use snet_protocol::parse_project_directory;
use std::path::PathBuf;

fn tag_map(root: &PathBuf) -> Option<TagMap> {
    let catalog = parse_project_directory(root, None).ok()?;
    Some(
        catalog
            .points
            .iter()
            .map(|point| {
                (
                    u32::from(point.packed_index),
                    TagInfo {
                        tag: point.tag.clone(),
                        comment: point.comment.clone().unwrap_or_default(),
                        engineering_low: point.engineering_low,
                        engineering_high: point.engineering_high,
                    },
                )
            })
            .collect(),
    )
}

#[test]
#[ignore = "needs SNET_FACEPLATE_PROJECTS (local engineering projects, never committed)"]
fn survey_local_projects() {
    let Ok(list) = std::env::var("SNET_FACEPLATE_PROJECTS") else {
        eprintln!("skipping: SNET_FACEPLATE_PROJECTS is not set");
        return;
    };
    for root in list.split(';').filter(|s| !s.trim().is_empty()) {
        let root = PathBuf::from(root.trim());
        let report = match inspect_project(&root, &ApuOptions::default()) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("{}: {error}", root.display());
                continue;
            }
        };
        let tags = tag_map(&root);
        println!("== project {}", root.display());
        for dataset in &report.datasets {
            let inventory = enumerate(&dataset.document, tags.as_ref());
            println!("dataset {}", dataset.directory);
            for (label, kind) in [
                ("PID1", TargetKind::Pid1),
                ("MVDRV", TargetKind::Mvdrv),
                ("DVDRV", TargetKind::Dvdrv),
                ("motor-like FB", TargetKind::MotorBlock),
                ("valve-like FB", TargetKind::ValveBlock),
            ] {
                let targets: Vec<_> = inventory
                    .targets
                    .iter()
                    .filter(|t| t.kind == kind)
                    .collect();
                let bindable = targets.iter().filter(|t| t.faceplate.bindable).count();
                println!("  {label}: {} (vendor-bindable {bindable})", targets.len());
            }
            let ops = |kind: OperationKind| {
                inventory
                    .targets
                    .iter()
                    .filter_map(|t| t.operation(kind))
                    .filter(|op| op.is_available())
                    .count()
            };
            println!(
                "  available: SetSetpoint {}, SetAutoMode {}, SetKp {}, Start {}, Stop {}, Open {}, Close {}",
                ops(OperationKind::SetSetpoint),
                ops(OperationKind::SetAutoMode),
                ops(OperationKind::SetKp),
                ops(OperationKind::Start),
                ops(OperationKind::Stop),
                ops(OperationKind::Open),
                ops(OperationKind::Close),
            );
            // How the command pins of the PID loops are fed (kind of binding; for wires, the
            // library type id of the block on the other end).
            for pin_name in ["SV", "PV", "AM", "MV", "KP", "TI", "TD", "PS"] {
                let mut histogram: std::collections::BTreeMap<String, usize> = Default::default();
                for target in inventory
                    .targets
                    .iter()
                    .filter(|t| t.kind == TargetKind::Pid1)
                {
                    let Some(pin) = target.pin(pin_name) else {
                        continue;
                    };
                    let key = match &pin.binding {
                        snet_apu::faceplate::PinBinding::Point(_) => "point".to_owned(),
                        snet_apu::faceplate::PinBinding::Constant { .. } => "constant".to_owned(),
                        snet_apu::faceplate::PinBinding::Open => "open".to_owned(),
                        snet_apu::faceplate::PinBinding::Local { .. } => "local".to_owned(),
                        snet_apu::faceplate::PinBinding::Wire { source_block, .. } => {
                            let type_id = dataset
                                .document
                                .pous
                                .iter()
                                .find(|p| p.name == target.program)
                                .and_then(|p| p.blocks.iter().find(|b| b.index == *source_block))
                                .map(|b| format!("{}", b.type_id))
                                .unwrap_or_else(|| "?".to_owned());
                            format!("wire<-type {type_id}")
                        }
                    };
                    *histogram.entry(key).or_default() += 1;
                }
                if !histogram.is_empty() {
                    println!("  PID pin {pin_name}: {histogram:?}");
                }
            }
            let mut locations: Vec<String> = inventory
                .targets
                .iter()
                .filter(|t| t.kind == TargetKind::MotorBlock)
                .map(|t| format!("{:X}_{}", t.program_number, t.block))
                .collect();
            locations.truncate(12);
            println!("  motor-like FB locations (program number hex _ block): {locations:?}");
            let mut pid_locations: Vec<String> = inventory
                .targets
                .iter()
                .filter(|t| t.kind == TargetKind::Pid1)
                .map(|t| format!("{:X}_{}", t.program_number, t.block))
                .collect();
            pid_locations.truncate(12);
            println!("  PID1 locations (program number hex _ block): {pid_locations:?}");
            println!(
                "  unclassified function-block instances: {}",
                inventory.unclassified_instances.len()
            );
            for text in inventory.unmapped() {
                println!("  unmapped: {text}");
            }
        }
    }
}
