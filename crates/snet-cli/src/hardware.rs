//! `snet project hardware`: the I/O design of each control station, cross-checked against
//! the record points linked to its channels (read-only).

use crate::output::{print_json, print_text_details, print_text_table, OutputFormat};
use anyhow::{Context, Result};
use serde::Serialize;
use snet_protocol::io_design::{
    board_comments, design_files, kind_label, BoardIo, IoDesign, IoDesignModule,
};
use snet_protocol::{parse_project_directory, ProjectPoint, ProjectValueType};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::Path,
};

#[derive(Serialize)]
struct StationHardware {
    data_directory: String,
    /// Zero-based station index of the points (`DataNN` ↔ station NN-1).
    station: u8,
    design: IoDesign,
    links: Vec<ChannelLink>,
    problems: Vec<String>,
}

#[derive(Serialize)]
struct ChannelLink {
    slot: u8,
    channel: u8,
    tag: String,
    comment: Option<String>,
    value_type: ProjectValueType,
    engineering_low: Option<f32>,
    engineering_high: Option<f32>,
}

pub fn show_hardware(
    project: &Path,
    data_directory: Option<&str>,
    channels: bool,
    system_dir: Option<&Path>,
    output: OutputFormat,
) -> Result<()> {
    let stations = design_files(project, data_directory)?;
    let comments = match system_dir {
        Some(dir) => {
            let ini = dir
                .parent()
                .map(|p| p.join("Setting").join("iominfo0.ini"))
                .context("--system-dir has no parent folder")?;
            board_comments(&fs::read(&ini).with_context(|| format!("reading {}", ini.display()))?)
        }
        None => HashMap::new(),
    };
    let catalog = parse_project_directory(project, None).ok();
    if catalog.is_none() {
        eprintln!("warning: record points unavailable; showing the design without links");
    }
    let mut reports = Vec::new();
    for (name, station, path) in stations {
        let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let design = IoDesign::parse(&bytes).with_context(|| path.display().to_string())?;
        let points: Vec<&ProjectPoint> = catalog
            .iter()
            .flat_map(|c| c.points.iter())
            .filter(|p| p.station == station && p.module_address.is_some())
            .collect();
        let problems = check(&design, &points);
        let links = points
            .iter()
            .map(|p| ChannelLink {
                slot: p.module_address.unwrap_or_default(),
                channel: p.channel.unwrap_or_default(),
                tag: p.tag.clone(),
                comment: p.comment.clone(),
                value_type: p.value_type,
                engineering_low: p.engineering_low,
                engineering_high: p.engineering_high,
            })
            .collect();
        reports.push(StationHardware {
            data_directory: name,
            station,
            design,
            links,
            problems,
        });
    }
    match output {
        OutputFormat::Json => print_json(&reports),
        OutputFormat::Text => {
            for report in &reports {
                print_station(report, channels, &comments);
            }
            Ok(())
        }
    }
}

fn check(design: &IoDesign, points: &[&ProjectPoint]) -> Vec<String> {
    let by_slot: HashMap<u8, &IoDesignModule> =
        design.modules.iter().map(|m| (m.slot, m)).collect();
    let mut problems = Vec::new();
    let mut seen: BTreeMap<(u8, u8), Vec<&str>> = BTreeMap::new();
    for point in points {
        let (slot, channel) = (
            point.module_address.unwrap_or_default(),
            point.channel.unwrap_or_default(),
        );
        seen.entry((slot, channel)).or_default().push(&point.tag);
        let Some(module) = by_slot.get(&slot) else {
            problems.push(format!(
                "{} links module {slot} channel {channel}, but slot {slot} is empty",
                point.tag
            ));
            continue;
        };
        if let Some(count) = module.channel_count() {
            if channel >= count {
                problems.push(format!(
                    "{} links module {slot} channel {channel}, but {} has channels 0..{}",
                    point.tag,
                    module.board.unwrap_or("the board"),
                    count - 1
                ));
            }
        }
        let float = point.value_type == ProjectValueType::Float32;
        match module.io {
            BoardIo::Analog if !float => problems.push(format!(
                "{} is {:?} but module {slot} is analog",
                point.tag, point.value_type
            )),
            BoardIo::Digital { .. } if float => problems.push(format!(
                "{} is float32 but module {slot} is digital",
                point.tag
            )),
            _ => {}
        }
    }
    for ((slot, channel), tags) in seen {
        if tags.len() > 1 {
            problems.push(format!(
                "module {slot} channel {channel} is linked by {}",
                tags.join(", ")
            ));
        }
    }
    problems
}

fn print_station(report: &StationHardware, channels: bool, comments: &HashMap<String, String>) {
    let design = &report.design;
    print_text_details([
        (
            "station",
            format!("{} ({})", report.data_directory, design.station_name),
        ),
        ("SNet base address", design.snet_address.to_string()),
        ("controllers", design.controllers.to_string()),
        ("modules", design.modules.len().to_string()),
        ("linked points", report.links.len().to_string()),
    ]);
    let mut linked: BTreeMap<(u8, u8), Vec<&ChannelLink>> = BTreeMap::new();
    for link in &report.links {
        linked
            .entry((link.slot, link.channel))
            .or_default()
            .push(link);
    }
    let name = |code: Option<&str>, raw: u8| {
        code.map_or_else(|| format!("type 0x{raw:02X}"), str::to_owned)
    };
    print_text_table(
        &[
            "slot",
            "bus",
            "board",
            "description",
            "terminal",
            "channels",
            "linked",
            "poll",
        ],
        design.modules.iter().map(|m| {
            let board = name(m.board, m.board_type);
            let count = linked.range((m.slot, 0)..=(m.slot, u8::MAX)).count();
            vec![
                m.slot.to_string(),
                m.bus_address.to_string(),
                board.clone(),
                comments.get(&board).cloned().unwrap_or_default(),
                name(m.terminal, m.terminal_type),
                m.summary(),
                match m.channel_count() {
                    Some(total) => format!("{count}/{total}"),
                    None => count.to_string(),
                },
                m.poll_time.to_string(),
            ]
        }),
    );
    if channels {
        let mut rows = Vec::new();
        for module in &design.modules {
            let board = name(module.board, module.board_type);
            let total = module.channel_count().unwrap_or(0);
            for channel in 0..total {
                let (kind, signal) = match module.channels.get(usize::from(channel)) {
                    Some(c) => (
                        kind_label(c.kind).to_owned(),
                        c.signal
                            .map_or_else(|| format!("type {}", c.signal_type), str::to_owned),
                    ),
                    None => match module.io {
                        BoardIo::Digital { inputs, .. } if channel < inputs => {
                            ("DI".into(), String::new())
                        }
                        BoardIo::Digital { .. } => ("DO".into(), String::new()),
                        _ => (String::new(), String::new()),
                    },
                };
                let links = linked.get(&(module.slot, channel));
                let field = |f: &dyn Fn(&ChannelLink) -> String| {
                    links
                        .map(|l| l.iter().map(|x| f(x)).collect::<Vec<_>>().join(" / "))
                        .unwrap_or_default()
                };
                rows.push(vec![
                    format!("{}.{channel}", module.slot),
                    board.clone(),
                    kind,
                    signal,
                    field(&|l| l.tag.clone()),
                    field(&|l| l.comment.clone().unwrap_or_default()),
                    field(&|l| match (l.engineering_low, l.engineering_high) {
                        (Some(lo), Some(hi)) => format!("{lo}..{hi}"),
                        _ => String::new(),
                    }),
                ]);
            }
        }
        print_text_table(
            &[
                "module.ch",
                "board",
                "io",
                "signal",
                "tag",
                "comment",
                "range",
            ],
            rows,
        );
    }
    if report.problems.is_empty() {
        println!("links: every linked point matches the design");
    } else {
        println!("links: {} problem(s)", report.problems.len());
        for problem in &report.problems {
            println!("  - {problem}");
        }
    }
    println!();
}
