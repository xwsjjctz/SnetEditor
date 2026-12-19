//! `snet apu`: inspect, lint, simulate, test, diff, render and offline-edit algorithm programs.

use super::*;
use crate::args::FaceplateKind;

pub(super) fn manage_apu(args: SnetApuArgs, output: OutputFormat) -> Result<()> {
    match args.command {
        SnetApuCommand::Inspect {
            directory,
            system_dir,
            platform,
            blocks,
            pou,
        } => {
            let options = ApuOptions {
                system_dir,
                platform: Some(platform),
            };
            let report = inspect_apu_project(&directory, &options)?;
            match output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Text => {
                    print_apu_report(&report, blocks, pou.as_deref());
                    Ok(())
                }
            }
        }
        SnetApuCommand::Edit {
            directory,
            data_directory,
            spec,
            to,
        } => {
            let spec: snet_apu::modify::EditSpec = crate::lifecycle::read_spec(&spec)?;
            let unverified = unverified_edit_ops(&spec);
            let report =
                snet_apu::modify::edit_program(&directory, &data_directory, &spec, to.as_deref())?;
            match output {
                OutputFormat::Json => {
                    let mut value = serde_json::to_value(&report)?;
                    if let serde_json::Value::Object(map) = &mut value {
                        map.insert("unverified_operations".into(), json!(unverified));
                        map.insert(
                            "verified_against_vendor".into(),
                            unverified.is_empty().into(),
                        );
                    }
                    print_json(&value)
                }
                OutputFormat::Text => {
                    println!(
                        "{}: POU {} (#{}) {} operation(s), {} block(s) deleted, +{} / -{} links",
                        if to.is_some() {
                            "COPY WRITTEN"
                        } else {
                            "PREVIEW ONLY"
                        },
                        report.pou,
                        report.pou_number,
                        report.changes.len(),
                        report.deleted_blocks.len(),
                        report.added_links.len(),
                        report.removed_links.len()
                    );
                    for change in &report.changes {
                        println!("  {change}");
                    }
                    for (tag, index) in &report.points {
                        println!("  point {tag} = index {index}");
                    }
                    if !unverified.is_empty() {
                        println!(
                            "  UNVERIFIED (not compared with a vendor editor save): {}",
                            unverified.join(", ")
                        );
                        println!("  {}", crate::lifecycle::UNVERIFIED_NOTE);
                    }
                    for warning in &report.warnings {
                        println!("  note: {warning}");
                    }
                    for file in &report.written_files {
                        println!("  file: {file}");
                    }
                    if let Some(path) = &report.output {
                        println!("Output: {}", plain_path(path));
                    }
                    println!("{}", report.next_steps);
                    Ok(())
                }
            }
        }
        SnetApuCommand::Structure {
            directory,
            data_directory,
            library,
            spec,
            to,
        } => {
            let location = if library {
                "Cfg".to_owned()
            } else {
                data_directory.expect("clap requires --data-directory or --library")
            };
            crate::lifecycle::apu_structure(&directory, &location, &spec, to.as_deref(), output)
        }
        SnetApuCommand::ProgramGroup {
            directory,
            data_directory,
            add,
            place,
            to,
        } => {
            let place = place
                .iter()
                .map(|item| {
                    item.split_once(':')
                        .map(|(p, g)| (p.trim().to_owned(), g.trim().to_owned()))
                        .ok_or_else(|| {
                            anyhow::anyhow!("--place expects PROGRAM:GROUP, got {item:?}")
                        })
                })
                .collect::<Result<Vec<_>>>()?;
            let report = snet_apu::edit::edit_program_groups(
                &directory,
                &data_directory,
                &add,
                &place,
                to.as_deref(),
            )?;
            match output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Text => {
                    println!(
                        "{}: +{} program groups, {} programs placed",
                        if to.is_some() {
                            "COPY WRITTEN"
                        } else {
                            "PREVIEW ONLY"
                        },
                        report.created_groups.len(),
                        report.placed.len()
                    );
                    for group in &report.created_groups {
                        println!("  group {group}");
                    }
                    for (program, group) in &report.placed {
                        println!("  {program} -> {group}");
                    }
                    for file in &report.written_files {
                        println!("  file: {file}");
                    }
                    if let Some(path) = &report.output {
                        println!("Output: {}", plain_path(path));
                    }
                    println!("{}", report.next_steps);
                    Ok(())
                }
            }
        }
        SnetApuCommand::Subprogram {
            directory,
            spec,
            system_dir,
            to,
        } => subprogram_apu(
            output,
            &directory,
            &spec,
            system_dir.as_deref(),
            to.as_deref(),
        ),
        SnetApuCommand::Activate {
            directory,
            data_directory,
            name,
            to,
        } => {
            let now = chrono::Local::now();
            let stamp = now.format("%Y-%m-%d %H:%M:%S").to_string();
            let report = snet_apu::subprogram::activate_subprogram(
                &directory,
                &data_directory,
                &name,
                (now.timestamp(), &stamp),
                to.as_deref(),
            )?;
            match output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Text => {
                    println!(
                        "{}: activate {} {} in {} — library number {}, station number {}, arith id {}, {} compiled blocks",
                        if report.output.is_some() { "COPY WRITTEN" } else { "PREVIEW ONLY" },
                        report.language.as_deref().unwrap_or("?"),
                        report.name,
                        report.data_directory,
                        report.library_number,
                        report.number,
                        report.arith_id,
                        report.blocks
                    );
                    println!(
                        "  pins: EN, {} -> {}",
                        report.inputs.join(", "),
                        report.outputs.join(", ")
                    );
                    for warning in &report.warnings {
                        println!("  warning: {warning}");
                    }
                    for file in &report.written_files {
                        println!("  file: {file}");
                    }
                    if let Some(path) = &report.output {
                        println!("Output: {}", plain_path(path));
                    }
                    println!("{}", report.next_steps);
                    Ok(())
                }
            }
        }
        SnetApuCommand::AddProgram {
            directory,
            data_directory,
            name,
            cycle,
            group,
            to,
        } => {
            let spec = snet_apu::edit::AddBlocksSpec {
                pou: name,
                new_program: Some(snet_apu::edit::NewProgram { cycle, group }),
                blocks: Vec::new(),
                labels: Vec::new(),
            };
            run_add_blocks(
                output,
                &directory,
                &data_directory,
                &spec,
                None,
                to.as_deref(),
            )
        }
        SnetApuCommand::AddBlocks {
            directory,
            data_directory,
            spec,
            system_dir,
            to,
        } => {
            let bytes = fs::read(&spec)?;
            let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
            let spec: snet_apu::edit::AddBlocksSpec = serde_json::from_slice(bytes)?;
            run_add_blocks(
                output,
                &directory,
                &data_directory,
                &spec,
                system_dir.as_deref(),
                to.as_deref(),
            )
        }
        SnetApuCommand::Lint {
            directory,
            data_directory,
            system_dir,
            platform,
            pou,
            rule,
            level,
        } => lint_apu(
            output,
            &directory,
            data_directory.as_deref(),
            system_dir.as_deref(),
            platform,
            &pou,
            &rule,
            level,
        ),
        SnetApuCommand::Sim {
            directory,
            data_directory,
            system_dir,
            platform,
            pou,
            seconds,
            every,
            sets,
            ats,
            scenario,
            watches,
            order,
            fb_order,
            dot_unit,
            delay,
            export,
        } => sim_apu(
            output,
            &directory,
            data_directory.as_deref(),
            system_dir.as_deref(),
            platform,
            &pou,
            seconds,
            &every,
            &sets,
            &ats,
            scenario.as_deref(),
            &watches,
            order,
            fb_order,
            dot_unit,
            delay,
            export.as_deref(),
        ),
        SnetApuCommand::Test {
            directory,
            spec,
            data_directory,
            system_dir,
            platform,
            only,
            export,
        } => test_apu(
            output,
            &directory,
            &spec,
            data_directory.as_deref(),
            system_dir.as_deref(),
            platform,
            only.as_deref(),
            export.as_deref(),
        ),
        SnetApuCommand::Diff {
            before,
            after,
            data_directory,
            system_dir,
            platform,
            pou,
            layout,
            no_points,
            exit_code,
        } => diff_apu(
            output,
            &before,
            &after,
            data_directory.as_deref(),
            system_dir.as_deref(),
            platform,
            &pou,
            layout,
            no_points,
            exit_code,
        ),
        SnetApuCommand::Faceplates {
            directory,
            kind,
            target,
            data_directory,
            system_dir,
            platform,
        } => faceplates_apu(
            output,
            &directory,
            kind,
            target.as_deref(),
            data_directory.as_deref(),
            system_dir.as_deref(),
            platform,
        ),
        SnetApuCommand::Xref {
            directory,
            tags,
            contains,
            data_directory,
            system_dir,
            platform,
        } => xref_apu(
            output,
            &directory,
            &tags,
            contains,
            data_directory.as_deref(),
            system_dir.as_deref(),
            platform,
        ),
        SnetApuCommand::Render {
            directory,
            pou,
            out,
            data_directory,
            system_dir,
            platform,
            scale,
            page,
            tile,
            no_tags,
            no_header,
        } => render_apu(
            output,
            &directory,
            &pou,
            &out,
            data_directory.as_deref(),
            system_dir.as_deref(),
            platform,
            scale,
            page.as_deref(),
            tile.as_deref(),
            no_tags,
            no_header,
        ),
    }
}

/// The `apu/` dataset to work on: the named station directory, else `Data01`, else the first.
fn select_apu_dataset<'a>(
    report: &'a ApuReport,
    directory: &Path,
    data_directory: Option<&str>,
) -> Result<&'a snet_apu::ApuDataset> {
    match data_directory {
        Some(name) => report.datasets.iter().find(|dataset| {
            dataset.directory == name
                || dataset.directory.starts_with(&format!("{name}/"))
                || dataset.directory.ends_with(&format!("/{name}"))
        }),
        None => report
            .datasets
            .iter()
            .find(|dataset| dataset.directory.starts_with("Data01"))
            .or_else(|| report.datasets.first()),
    }
    .ok_or_else(|| {
        anyhow::anyhow!(
            "no apu dataset in {} (parser found: {})",
            directory.display(),
            report
                .datasets
                .iter()
                .map(|dataset| dataset.directory.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// Record points by packed index, for naming pins. `None` when the point table cannot be read.
fn load_apu_tag_map(directory: &Path) -> Option<snet_apu::analysis::TagMap> {
    use snet_apu::analysis::TagInfo;
    match parse_project_directory(directory, None) {
        Ok(catalog) => Some(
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
        ),
        Err(error) => {
            eprintln!("warning: record-point names unavailable ({error}); pins show 点#index");
            None
        }
    }
}

/// `snet apu lint`: static checks over the FBD programs (read-only).
#[allow(clippy::too_many_arguments)]
fn lint_apu(
    output: OutputFormat,
    directory: &Path,
    data_directory: Option<&str>,
    system_dir: Option<&Path>,
    platform: u16,
    pou_filters: &[String],
    rules: &[String],
    level: LintLevel,
) -> Result<()> {
    use snet_apu::analysis::{lint, Severity, LINT_RULES};

    for rule in rules {
        if !LINT_RULES.iter().any(|(id, _)| id == rule) {
            anyhow::bail!(
                "unknown rule {rule:?}; available: {}",
                LINT_RULES
                    .iter()
                    .map(|(id, _)| *id)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    let options = ApuOptions {
        system_dir: system_dir.map(Path::to_path_buf),
        platform: Some(platform),
    };
    let report = inspect_apu_project(directory, &options)?;
    let dataset = select_apu_dataset(&report, directory, data_directory)?;
    let tags = load_apu_tag_map(directory);
    if system_dir.is_none() {
        eprintln!(
            "note: no --system-dir; block types are recognised only for the few library ids the rules use"
        );
    }

    let filters: Vec<String> = pou_filters.iter().map(|f| f.to_lowercase()).collect();
    let minimum = match level {
        LintLevel::Info => Severity::Info,
        LintLevel::Warn => Severity::Warn,
    };
    let mut findings: Vec<_> = lint(&dataset.document, tags.as_ref())
        .into_iter()
        .filter(|finding| finding.severity >= minimum)
        .filter(|finding| rules.is_empty() || rules.iter().any(|rule| rule == finding.rule))
        .filter(|finding| {
            filters.is_empty()
                || filters
                    .iter()
                    .any(|f| finding.pou.to_lowercase().contains(f))
        })
        .collect();
    // Warnings first, then by program and block.
    findings.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.pou.cmp(&b.pou))
            .then_with(|| a.block.cmp(&b.block))
    });
    let warnings = findings
        .iter()
        .filter(|finding| finding.severity == Severity::Warn)
        .count();

    match output {
        OutputFormat::Json => print_json(&json!({
            "dataset": dataset.directory,
            "warnings": warnings,
            "infos": findings.len() - warnings,
            "findings": findings,
        })),
        OutputFormat::Text => {
            println!("{}", dataset.directory);
            if findings.is_empty() {
                println!("no findings");
            } else {
                print_text_table(
                    &["LEVEL", "RULE", "POU", "BLOCK", "MESSAGE"],
                    findings.iter().map(|finding| {
                        vec![
                            finding.severity.label().to_owned(),
                            finding.rule.to_owned(),
                            finding.pou.clone(),
                            format!("#{} {}", finding.block, finding.block_type),
                            finding.message.clone(),
                        ]
                    }),
                );
                println!("{warnings} warn, {} info", findings.len() - warnings);
            }
            Ok(())
        }
    }
}

/// `12.5s` / `500ms` / `2m` / `40t` (base cycles) -> base cycles.
fn parse_sim_time(text: &str, base_cycle_ms: u32) -> Result<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let value: f64 = number.parse().map_err(|_| {
        anyhow::anyhow!("bad time {text:?}; use 30s, 500ms, 2m or 40t (base cycles)")
    })?;
    anyhow::ensure!(value >= 0.0, "time must not be negative: {text:?}");
    let ms = match unit.trim() {
        "t" | "tick" | "ticks" => return Ok(value.round() as u64),
        "ms" => value,
        "" | "s" => value * 1000.0,
        "m" | "min" => value * 60_000.0,
        other => anyhow::bail!("bad time unit {other:?} in {text:?}; use ms, s, m or t"),
    };
    Ok((ms / f64::from(base_cycle_ms)).round() as u64)
}

/// `TAG=VALUE`.
fn parse_sim_assignment(text: &str) -> Result<(String, f64)> {
    let (tag, value) = text
        .split_once('=')
        .ok_or_else(|| anyhow::anyhow!("expected TAG=VALUE, got {text:?}"))?;
    let value: f64 = value
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("{text:?}: the value is not a number"))?;
    Ok((tag.trim().to_owned(), value))
}

/// `snet apu subprogram`: create / edit an ST subprogram in the library (preview unless `--to`).
fn subprogram_apu(
    output: OutputFormat,
    directory: &Path,
    spec_path: &Path,
    system_dir: Option<&Path>,
    to: Option<&Path>,
) -> Result<()> {
    use anyhow::Context as _;
    use snet_apu::subprogram::{edit_subprogram, SubprogramSpec};

    let text =
        fs::read_to_string(spec_path).with_context(|| format!("read {}", spec_path.display()))?;
    let mut spec: SubprogramSpec = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| anyhow::anyhow!("{}: {error}", spec_path.display()))?;
    if let Some(file) = spec.source_file.take() {
        anyhow::ensure!(
            spec.source.is_none(),
            "give either \"source\" or \"source_file\", not both"
        );
        let path = match spec_path.parent() {
            Some(dir) if file.is_relative() => dir.join(&file),
            _ => file,
        };
        let code = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        spec.source = Some(code.trim_start_matches('\u{feff}').to_owned());
    }
    let now = chrono::Local::now();
    let stamp = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let report = edit_subprogram(directory, &spec, system_dir, (now.timestamp(), &stamp), to)?;
    match output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Text => {
            if report.comment_only {
                println!(
                    "{}: comment / layout of {} subprogram {} in {}",
                    if report.output.is_some() {
                        "COPY WRITTEN"
                    } else {
                        "PREVIEW ONLY"
                    },
                    report.language,
                    report.name,
                    report.library
                );
                for line in report.comment.as_deref().unwrap_or("").lines() {
                    println!("  | {line}");
                }
                for file in &report.written_files {
                    println!("  file: {file}");
                }
                if let Some(path) = &report.output {
                    println!("Output: {}", plain_path(path));
                }
                println!("{}", report.next_steps);
                return Ok(());
            }
            println!(
                "{}: {} {} subprogram {} (number {}) in {}",
                if report.output.is_some() {
                    "COPY WRITTEN"
                } else {
                    "PREVIEW ONLY"
                },
                if report.created { "new" } else { "edited" },
                report.language,
                report.name,
                report.number,
                report.library
            );
            for (kind, vars) in [
                ("VAR_INPUT ", &report.inputs),
                ("VAR_OUTPUT", &report.outputs),
                ("VAR_TEMP  ", &report.temps),
            ] {
                let list: Vec<String> = vars
                    .iter()
                    .map(|v| {
                        format!(
                            "{} {:?}={}{}",
                            v.name,
                            v.data_type,
                            v.initial,
                            if v.retain { " 保持" } else { "" }
                        )
                    })
                    .collect();
                println!(
                    "  {kind} {}",
                    if list.is_empty() {
                        "-".to_owned()
                    } else {
                        list.join(", ")
                    }
                );
            }
            if report.language == "FBD" {
                println!(
                    "  {} blocks, {} links (run in this order):",
                    report.blocks.len(),
                    report.links
                );
                for b in &report.blocks {
                    println!(
                        "    #{} {} ({}) at ({},{}) from {}",
                        b.index, b.type_name, b.id, b.x, b.y, b.template
                    );
                }
            } else {
                println!("  ST code: {} lines", report.source_lines);
            }
            if report.dropped_compiled_blocks > 0 {
                println!(
                    "  {} compiled blocks of the old version dropped (compile again in the editor)",
                    report.dropped_compiled_blocks
                );
            }
            if report.findings.is_empty() {
                println!("  checks: no findings");
            }
            for finding in &report.findings {
                println!("  {}: {}", finding.level, finding.message);
            }
            for file in &report.written_files {
                println!("  file: {file}");
            }
            if let Some(path) = &report.output {
                println!("Output: {}", plain_path(path));
            }
            println!("{}", report.next_steps);
            Ok(())
        }
    }
}

/// When the only `--pou` names a function block (子程序) exactly, wrap it in a test program
/// (`sim::function_block_harness`): its pins become virtual points `<FB>.<VAR>`.
fn subprogram_harness(
    document: &snet_apu::ApuDocument,
    tags: &snet_apu::analysis::TagMap,
    pou_filters: &[String],
) -> Result<Option<snet_apu::sim::FunctionBlockHarness>> {
    let is_fb = |name: &str| {
        document.pous.iter().any(|p| {
            p.kind == snet_apu::ApuPouKind::FunctionBlock && p.name.eq_ignore_ascii_case(name)
        })
    };
    let Some(fb) = pou_filters.iter().find(|f| is_fb(f)) else {
        return Ok(None);
    };
    anyhow::ensure!(
        pou_filters.len() == 1,
        "{fb} is a subprogram (function block); it is simulated on its own, give it as the only --pou"
    );
    // 10 base cycles = 500 ms, the editor's default program period.
    Ok(Some(snet_apu::sim::function_block_harness(
        document, tags, fb, 10,
    )?))
}

/// `snet apu sim`: run the programs offline against scripted point values (read-only).
#[allow(clippy::too_many_arguments)]
fn sim_apu(
    output: OutputFormat,
    directory: &Path,
    data_directory: Option<&str>,
    system_dir: Option<&Path>,
    platform: u16,
    pou_filters: &[String],
    seconds: f64,
    every: &str,
    sets: &[String],
    ats: &[String],
    scenario: Option<&Path>,
    watches: &[String],
    order: SimOrder,
    fb_order: SimFbOrder,
    dot_unit: SimDot,
    delay: SimDelay,
    export: Option<&Path>,
) -> Result<()> {
    use snet_apu::{
        analysis::TagMap,
        sim::{
            simulate, tag_index, written_points, DelayMode, DotUnit, Event, FbOrder, OrderMode,
            SimRequest, UnitOrder, Watch,
        },
    };

    anyhow::ensure!(seconds > 0.0, "--seconds must be positive");
    let options = ApuOptions {
        system_dir: system_dir.map(Path::to_path_buf),
        platform: Some(platform),
    };
    let report = inspect_apu_project(directory, &options)?;
    let dataset = select_apu_dataset(&report, directory, data_directory)?;
    let base_cycle_ms = dataset
        .document
        .configuration
        .as_ref()
        .map(|c| c.base_cycle_ms)
        .filter(|ms| *ms > 0)
        .ok_or_else(|| anyhow::anyhow!("the project has no base cycle"))?;
    let base_tags: TagMap = load_apu_tag_map(directory)
        .ok_or_else(|| anyhow::anyhow!("the point table is needed to name record points"))?;
    // `--pou <子程序>`: run the subprogram on its own in a generated one-instance program.
    let harness = subprogram_harness(&dataset.document, &base_tags, pou_filters)?;
    let (document, tags, pou_filters, defaults) = match &harness {
        Some(h) => (
            &h.document,
            &h.tags,
            vec![h.program.clone()],
            h.defaults.clone(),
        ),
        None => (
            &dataset.document,
            &base_tags,
            pou_filters.to_vec(),
            Vec::new(),
        ),
    };
    let pou_filters = pou_filters.as_slice();
    let index = tag_index(tags);
    let point = |name: &str| -> Result<u32> {
        index
            .get(&name.to_lowercase())
            .copied()
            .ok_or_else(|| anyhow::anyhow!("unknown record point {name:?}"))
    };

    // Programs to run.
    let programs: Vec<&snet_apu::ApuPou> = document
        .pous
        .iter()
        .filter(|p| p.kind == snet_apu::ApuPouKind::Program)
        .collect();
    let mut pous: Vec<String> = Vec::new();
    for filter in pou_filters {
        let needle = filter.to_lowercase();
        let hits: Vec<&&snet_apu::ApuPou> = programs
            .iter()
            .filter(|p| p.name.to_lowercase().contains(&needle))
            .collect();
        anyhow::ensure!(
            !hits.is_empty(),
            "no program matches {filter:?}; available: {}",
            programs
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        for hit in hits {
            if !pous.contains(&hit.name) {
                pous.push(hit.name.clone());
            }
        }
    }
    let resolve_pou = |text: &str| -> Result<String> {
        let wanted: Vec<&String> = if pous.is_empty() {
            programs.iter().map(|p| &p.name).collect()
        } else {
            pous.iter().collect()
        };
        if let Some(exact) = wanted.iter().find(|n| n.eq_ignore_ascii_case(text)) {
            return Ok((*exact).clone());
        }
        let needle = text.to_lowercase();
        let hits: Vec<&&String> = wanted
            .iter()
            .filter(|n| n.to_lowercase().contains(&needle))
            .collect();
        match hits.as_slice() {
            [one] => Ok((**one).clone()),
            [] => anyhow::bail!("no selected program matches {text:?}"),
            _ => anyhow::bail!("{text:?} matches several programs; be more specific"),
        }
    };

    // Scenario: --set, --at, --scenario.
    let mut initial: Vec<(u32, f64)> = defaults;
    let mut events: Vec<Event> = Vec::new();
    for item in sets {
        let (name, value) = parse_sim_assignment(item)?;
        initial.push((point(&name)?, value));
    }
    for item in ats {
        let (time, rest) = item
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("--at expects TIME:TAG=VALUE, got {item:?}"))?;
        let (name, value) = parse_sim_assignment(rest)?;
        events.push(Event {
            tick: parse_sim_time(time, base_cycle_ms)?,
            point: point(&name)?,
            value,
        });
    }
    if let Some(path) = scenario {
        let text = fs::read_to_string(path)?;
        let value: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        if let Some(map) = value.get("set").and_then(|v| v.as_object()) {
            for (name, v) in map {
                let v = v
                    .as_f64()
                    .ok_or_else(|| anyhow::anyhow!("scenario set.{name}: not a number"))?;
                initial.push((point(name)?, v));
            }
        }
        for event in value
            .get("events")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let at = event
                .get("at")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("scenario event needs \"at\": \"30s\""))?;
            let tick = parse_sim_time(at, base_cycle_ms)?;
            let map = event
                .get("set")
                .and_then(|v| v.as_object())
                .ok_or_else(|| anyhow::anyhow!("scenario event at {at} needs a \"set\" object"))?;
            for (name, v) in map {
                let v = v.as_f64().ok_or_else(|| {
                    anyhow::anyhow!("scenario event at {at}: {name} is not a number")
                })?;
                events.push(Event {
                    tick,
                    point: point(name)?,
                    value: v,
                });
            }
        }
    }

    // Watches: TAG | POU:#N.outK | POU:#N.inK (p<K> is an alias of in<K>); default = points written.
    let mut watch_list: Vec<(String, Watch)> = Vec::new();
    for spec in watches {
        if let Some((pou, rest)) = spec.split_once(":#") {
            let (block, pin) = rest.split_once('.').ok_or_else(|| {
                anyhow::anyhow!("watch {spec:?}: expected POU:#N.outK or POU:#N.inK")
            })?;
            let block: u32 = block
                .parse()
                .map_err(|_| anyhow::anyhow!("watch {spec:?}: bad block number"))?;
            let pou = resolve_pou(pou)?;
            let lower = pin.to_lowercase();
            let numbered =
                |prefix: &str| -> Option<u32> { lower.strip_prefix(prefix)?.parse().ok() };
            let watch = if let Some(out) = numbered("out") {
                Watch::BlockOut { pou, block, out }
            } else if let Some(pin) = numbered("in").or_else(|| numbered("p")) {
                Watch::BlockIn { pou, block, pin }
            } else {
                // Anything else is the name of a variable of the function-block instance.
                Watch::Variable {
                    pou,
                    block,
                    name: pin.to_owned(),
                }
            };
            watch_list.push((spec.clone(), watch));
        } else {
            let reference = point(spec)?;
            let name = tags
                .get(&reference)
                .map(|info| info.tag.clone())
                .unwrap_or_else(|| spec.clone());
            watch_list.push((name, Watch::Point(reference)));
        }
    }
    if watch_list.is_empty() {
        for reference in written_points(document, &pous) {
            let name = tags
                .get(&reference)
                .map(|info| info.tag.clone())
                .unwrap_or_else(|| format!("点#{reference}"));
            watch_list.push((name, Watch::Point(reference)));
        }
        anyhow::ensure!(
            !watch_list.is_empty(),
            "the selected programs write no record points; give --watch"
        );
    }

    // Run order from ArithID.def.
    let units = match fs::read(directory.join(&dataset.directory).join("ArithID.def")) {
        Ok(bytes) => match UnitOrder::parse(&bytes) {
            Ok(units) => Some(units),
            Err(error) => {
                eprintln!("note: run order unavailable ({error}); using block numbers");
                None
            }
        },
        Err(error) => {
            eprintln!("note: ArithID.def unreadable ({error}); using block numbers");
            None
        }
    };

    let ticks = ((seconds * 1000.0) / f64::from(base_cycle_ms)).ceil() as u64;
    let request = SimRequest {
        document,
        pous: pous.clone(),
        tags: Some(tags),
        units: units.as_ref(),
        order: match order {
            SimOrder::Unit => OrderMode::Unit,
            SimOrder::Index => OrderMode::Index,
        },
        fb_order: match fb_order {
            SimFbOrder::File => FbOrder::File,
            SimFbOrder::List => FbOrder::List,
            SimFbOrder::Number => FbOrder::Number,
            SimFbOrder::UnitAsc => FbOrder::UnitAscending,
            SimFbOrder::UnitDesc => FbOrder::UnitDescending,
        },
        dot: match dot_unit {
            SimDot::Cycles => DotUnit::Cycles,
            SimDot::Seconds => DotUnit::Seconds,
        },
        delay: match delay {
            SimDelay::Current => DelayMode::Current,
            SimDelay::Previous => DelayMode::Previous,
        },
        initial,
        events,
        plants: Vec::new(),
        watches: watch_list,
        ticks,
        every: parse_sim_time(every, base_cycle_ms)?.max(1),
    };
    let result = simulate(&request)?;

    let fmt = |value: &Option<f64>| -> String {
        match value {
            Some(v) if (v - v.round()).abs() < 1e-9 && v.abs() < 1e9 => {
                format!("{}", v.round() as i64)
            }
            Some(v) => format!("{v:.6}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned(),
            None => "?".to_owned(),
        }
    };
    if let Some(path) = export {
        let mut text = format!("time_s,tick,{}\n", result.columns.join(","));
        for row in &result.rows {
            text.push_str(&format!(
                "{},{},{}\n",
                row.time_ms as f64 / 1000.0,
                row.tick,
                row.values
                    .iter()
                    .map(|v| v.map(|v| v.to_string()).unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        fs::write(path, text)?;
    }
    match output {
        OutputFormat::Json => print_json(&result),
        OutputFormat::Text => {
            println!(
                "{} ticks of {} ms; programs in run order: {}",
                request.ticks,
                result.base_cycle_ms,
                result.programs.join(", ")
            );
            for note in &result.notes {
                println!("note: {note}");
            }
            let mut headers = vec!["TIME(s)".to_owned()];
            headers.extend(result.columns.iter().cloned());
            let header_refs: Vec<&str> = headers.iter().map(String::as_str).collect();
            print_text_table(
                &header_refs,
                result.rows.iter().map(|row| {
                    let mut cells = vec![format!("{:.2}", row.time_ms as f64 / 1000.0)];
                    cells.extend(row.values.iter().map(&fmt));
                    cells
                }),
            );
            if !result.unsupported.is_empty() {
                println!(
                    "not modelled (outputs unknown, shown as ?): {}",
                    result.unsupported.join(", ")
                );
            }
            if !result.defaulted_points.is_empty() {
                println!(
                    "read as 0 because nothing set or wrote them (use --set): {}",
                    result.defaulted_points.join(", ")
                );
            }
            if let Some(path) = export {
                println!("CSV: {}", path.display());
            }
            Ok(())
        }
    }
}

/// `snet apu test`: scripted tests of a project's algorithms (read-only).
#[allow(clippy::too_many_arguments)]
fn test_apu(
    output: OutputFormat,
    directory: &Path,
    spec: &Path,
    data_directory: Option<&str>,
    system_dir: Option<&Path>,
    platform: u16,
    only: Option<&str>,
    export: Option<&Path>,
) -> Result<()> {
    use snet_apu::{
        sim::UnitOrder,
        spec::{run_spec, SpecContext},
    };

    let options = ApuOptions {
        system_dir: system_dir.map(Path::to_path_buf),
        platform: Some(platform),
    };
    let report = inspect_apu_project(directory, &options)?;
    let dataset = select_apu_dataset(&report, directory, data_directory)?;
    let document = &dataset.document;
    let base_cycle_ms = document
        .configuration
        .as_ref()
        .map(|c| c.base_cycle_ms)
        .filter(|ms| *ms > 0)
        .ok_or_else(|| anyhow::anyhow!("the project has no base cycle"))?;
    let tags = load_apu_tag_map(directory)
        .ok_or_else(|| anyhow::anyhow!("the point table is needed to name record points"))?;
    let units = fs::read(directory.join(&dataset.directory).join("ArithID.def"))
        .ok()
        .and_then(|bytes| UnitOrder::parse(&bytes).ok());
    let text = fs::read_to_string(spec)?;
    let mut value: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| anyhow::anyhow!("{}: {error}", spec.display()))?;
    // `"pou": ["LPF"]` naming a subprogram: test it on its own through a generated program.
    let named: Vec<String> = value
        .get("pou")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let harness = subprogram_harness(document, &tags, &named)?;
    if let Some(h) = &harness {
        value["pou"] = serde_json::json!([h.program]);
    }
    let context = match &harness {
        Some(h) => SpecContext {
            document: &h.document,
            tags: &h.tags,
            units: units.as_ref(),
            base_cycle_ms,
            defaults: h.defaults.clone(),
        },
        None => SpecContext {
            document,
            tags: &tags,
            units: units.as_ref(),
            base_cycle_ms,
            defaults: Vec::new(),
        },
    };
    let outcomes = run_spec(&context, &value, only)?;
    anyhow::ensure!(!outcomes.is_empty(), "no test ran (check --only)");
    let failed = outcomes.iter().filter(|o| !o.passed).count();
    if let Some(dir) = export {
        fs::create_dir_all(dir)?;
        for (n, outcome) in outcomes.iter().enumerate() {
            let Some(trace) = &outcome.trace else {
                continue;
            };
            let mut csv = format!("time_s,{}\n", trace.columns.join(","));
            for row in &trace.rows {
                csv.push_str(&format!(
                    "{},{}\n",
                    row.time_ms as f64 / 1000.0,
                    row.values
                        .iter()
                        .map(|v| v.map(|v| v.to_string()).unwrap_or_default())
                        .collect::<Vec<_>>()
                        .join(",")
                ));
            }
            fs::write(dir.join(format!("test{:02}.csv", n + 1)), csv)?;
        }
    }
    match output {
        OutputFormat::Json => print_json(&json!({
            "spec": spec,
            "passed": outcomes.len() - failed,
            "failed": failed,
            "tests": outcomes,
        }))?,
        OutputFormat::Text => {
            for outcome in &outcomes {
                println!(
                    "{} {}  ({} checks)",
                    if outcome.passed { "PASS" } else { "FAIL" },
                    outcome.name,
                    outcome.checks
                );
                for failure in &outcome.failures {
                    println!("     {failure}");
                }
            }
            println!("{} passed, {failed} failed", outcomes.len() - failed);
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
    Ok(())
}

/// `snet apu diff`: what changed between two projects (read-only).
#[allow(clippy::too_many_arguments)]
fn diff_apu(
    output: OutputFormat,
    before: &Path,
    after: &Path,
    data_directory: Option<&str>,
    system_dir: Option<&Path>,
    platform: u16,
    pou_filters: &[String],
    layout: bool,
    no_points: bool,
    exit_code: bool,
) -> Result<()> {
    use snet_apu::diff::{diff, diff_points, DiffOptions};

    let options = ApuOptions {
        system_dir: system_dir.map(Path::to_path_buf),
        platform: Some(platform),
    };
    let report_a = inspect_apu_project(before, &options)?;
    let report_b = inspect_apu_project(after, &options)?;
    let dataset_a = select_apu_dataset(&report_a, before, data_directory)?;
    let dataset_b = select_apu_dataset(&report_b, after, data_directory)?;
    let tags_a = load_apu_tag_map(before);
    let tags_b = load_apu_tag_map(after);

    let mut apu = diff(
        &dataset_a.document,
        tags_a.as_ref(),
        &dataset_b.document,
        tags_b.as_ref(),
        DiffOptions { layout },
    );
    let filters: Vec<String> = pou_filters.iter().map(|f| f.to_lowercase()).collect();
    if !filters.is_empty() {
        let keep = |name: &str| filters.iter().any(|f| name.to_lowercase().contains(f));
        apu.pous.retain(|p| keep(&p.name));
        apu.pous_added.retain(|n| keep(n));
        apu.pous_removed.retain(|n| keep(n));
        apu.document.clear();
    }
    let points = if no_points {
        None
    } else {
        match (
            parse_project_directory(before, None),
            parse_project_directory(after, None),
        ) {
            (Ok(a), Ok(b)) => Some(diff_points(&a.points, &b.points)),
            (a, b) => {
                for error in [a.err(), b.err()].into_iter().flatten() {
                    eprintln!("warning: point tables not compared ({error})");
                }
                None
            }
        }
    };
    let differs = !apu.is_empty() || points.as_ref().is_some_and(|p| !p.is_empty());

    match output {
        OutputFormat::Json => print_json(&json!({
            "before": before,
            "after": after,
            "dataset": [dataset_a.directory, dataset_b.directory],
            "differs": differs,
            "apu": apu,
            "points": points,
        }))?,
        OutputFormat::Text => {
            println!("--- {}  ({})", before.display(), dataset_a.directory);
            println!("+++ {}  ({})", after.display(), dataset_b.directory);
            if !differs {
                println!("no differences");
            }
            for line in &apu.document {
                println!("document: {line}");
            }
            for name in &apu.pous_removed {
                println!("- POU {name}");
            }
            for name in &apu.pous_added {
                println!("+ POU {name}");
            }
            for pou in &apu.pous {
                println!("\nPOU {}", pou.name);
                for line in &pou.properties {
                    println!("  ~ {line}");
                }
                for line in &pou.blocks_removed {
                    println!("  - block {line}");
                }
                for line in &pou.blocks_added {
                    println!("  + block {line}");
                }
                for change in &pou.blocks_changed {
                    println!("  ~ block #{} {}", change.block, change.block_type);
                    for line in &change.changes {
                        println!("      {line}");
                    }
                }
                for line in &pou.labels_removed {
                    println!("  - label {line}");
                }
                for line in &pou.labels_added {
                    println!("  + label {line}");
                }
                for line in &pou.labels_changed {
                    println!("  ~ label {line}");
                }
            }
            if let Some(points) = points.as_ref().filter(|p| !p.is_empty()) {
                println!("\nrecord points");
                for line in &points.removed {
                    println!("  - {line}");
                }
                for line in &points.added {
                    println!("  + {line}");
                }
                for line in &points.changed {
                    println!("  ~ {line}");
                }
            }
            let blocks_added: usize = apu.pous.iter().map(|p| p.blocks_added.len()).sum();
            let blocks_removed: usize = apu.pous.iter().map(|p| p.blocks_removed.len()).sum();
            let blocks_changed: usize = apu.pous.iter().map(|p| p.blocks_changed.len()).sum();
            println!(
                "\n{} POU(s) changed: +{blocks_added} / -{blocks_removed} / ~{blocks_changed} blocks{}",
                apu.pous.len(),
                points
                    .as_ref()
                    .map(|p| format!(
                        "; points +{} / -{} / ~{}",
                        p.added.len(),
                        p.removed.len(),
                        p.changed.len()
                    ))
                    .unwrap_or_default()
            );
        }
    }
    if exit_code && differs {
        std::process::exit(1);
    }
    Ok(())
}

/// A record point as text: tag (or 点#index), plus the attribute when it is not the value.
fn faceplate_point_text(point: &snet_apu::faceplate::PointRef) -> String {
    let name = point
        .tag
        .clone()
        .unwrap_or_else(|| format!("点#{}", point.point));
    if point.attribute == 0 {
        name
    } else {
        format!("{name} (属性 {})", point.attribute)
    }
}

/// Where a pin's value comes from / goes to.
fn faceplate_pin_text(pin: &snet_apu::faceplate::PinInfo) -> String {
    use snet_apu::faceplate::PinBinding;
    let negated = if pin.negated { " [取反]" } else { "" };
    let text = match &pin.binding {
        PinBinding::Point(point) => faceplate_point_text(point),
        PinBinding::Constant { value } => {
            format!("常量 {}", value.map(|v| v.to_string()).unwrap_or_default())
        }
        PinBinding::Wire {
            source_block,
            source_output,
            origin,
            via,
        } => match (origin, via) {
            (Some(point), Some(via)) => format!("{} (经 {via})", faceplate_point_text(point)),
            (Some(point), None) => format!("{} (连线)", faceplate_point_text(point)),
            _ => format!("连线 ← #{source_block}.out{}", source_output + 1),
        },
        PinBinding::Local { section, name } => {
            format!("局部 {section} {}", name.clone().unwrap_or_default())
        }
        PinBinding::Open => "未接".into(),
    };
    format!("{text}{negated}")
}

fn faceplate_steps_text(operation: &snet_apu::faceplate::Operation) -> String {
    use snet_apu::faceplate::StepValue;
    operation
        .steps
        .iter()
        .map(|step| {
            let value = match &step.value {
                StepValue::Fixed(v) => v.to_string(),
                StepValue::Operand { name, min, max } => match (min, max) {
                    (Some(lo), Some(hi)) => format!("<{name} {lo}~{hi}>"),
                    _ => format!("<{name}>"),
                },
                StepValue::Relative { delta } => format!("{delta:+}"),
            };
            let delay = step
                .delay_before
                .map(|d| format!("延时 {} ms 后 ", u64::from(d.0) * 50))
                .unwrap_or_default();
            let via = step
                .via
                .as_deref()
                .map(|v| format!(" (经 {v})"))
                .unwrap_or_default();
            format!(
                "{delay}{} ← {value}{via}",
                faceplate_point_text(&step.point)
            )
        })
        .collect::<Vec<_>>()
        .join("；")
}

/// `snet apu faceplates`: operator-panel model of PID / drive blocks (read-only, sends nothing).
fn faceplates_apu(
    output: OutputFormat,
    directory: &Path,
    kind: Option<FaceplateKind>,
    target: Option<&str>,
    data_directory: Option<&str>,
    system_dir: Option<&Path>,
    platform: u16,
) -> Result<()> {
    use snet_apu::faceplate::{enumerate, TargetKind};
    let options = ApuOptions {
        system_dir: system_dir.map(Path::to_path_buf),
        platform: Some(platform),
    };
    let report = inspect_apu_project(directory, &options)?;
    let dataset = select_apu_dataset(&report, directory, data_directory)?;
    let tags = load_apu_tag_map(directory);
    let inventory = enumerate(&dataset.document, tags.as_ref());
    let wanted_kind = kind.map(|kind| match kind {
        FaceplateKind::Pid => TargetKind::Pid1,
        FaceplateKind::Mvdrv => TargetKind::Mvdrv,
        FaceplateKind::Dvdrv => TargetKind::Dvdrv,
        FaceplateKind::Motor => TargetKind::MotorBlock,
        FaceplateKind::Valve => TargetKind::ValveBlock,
    });
    let needle = target.map(str::to_lowercase);
    let targets: Vec<_> = inventory
        .targets
        .iter()
        .filter(|t| wanted_kind.is_none_or(|k| t.kind == k))
        .filter(|t| {
            needle.as_deref().is_none_or(|n| {
                [
                    t.primary_tag.clone().unwrap_or_default(),
                    t.program.clone(),
                    t.label.clone(),
                    t.popup_symbol(),
                    t.function_block.clone().unwrap_or_default(),
                ]
                .iter()
                .any(|text| text.to_lowercase().contains(n))
            })
        })
        .collect();
    if let OutputFormat::Json = output {
        return print_json(&json!({
            "dataset": dataset.directory,
            "targets": targets,
            "unclassified_instances": inventory.unclassified_instances,
        }));
    }
    let key_pins: &[&str] = &[
        "SV", "PV", "MV", "AM", "SR1", "SP1", "RF", "OP1", "CL1", "DS",
    ];
    if target.is_none() {
        print_text_details([
            ("dataset", dataset.directory.clone()),
            (
                "objects",
                format!(
                    "PID1 {} · MVDRV {} · DVDRV {} · motor-like {} · valve-like {} · unclassified FB {}",
                    inventory.count(TargetKind::Pid1),
                    inventory.count(TargetKind::Mvdrv),
                    inventory.count(TargetKind::Dvdrv),
                    inventory.count(TargetKind::MotorBlock),
                    inventory.count(TargetKind::ValveBlock),
                    inventory.unclassified_instances.len()
                ),
            ),
        ]);
        print_text_table(
            &[
                "kind",
                "program",
                "block",
                "popup",
                "tag",
                "key pins",
                "vendor panel",
                "ops",
            ],
            targets.iter().map(|t| {
                vec![
                    format!("{:?}", t.kind),
                    t.program.clone(),
                    format!("#{}", t.block),
                    t.popup_symbol(),
                    t.primary_tag.clone().unwrap_or_default(),
                    t.pins
                        .iter()
                        .filter(|p| key_pins.contains(&p.name.as_str()))
                        .map(|p| format!("{}={}", p.name, faceplate_pin_text(p)))
                        .collect::<Vec<_>>()
                        .join(" "),
                    if !t.faceplate.supported {
                        "无（弹窗）".into()
                    } else if t.faceplate.bindable {
                        "可绑".into()
                    } else {
                        "绑不上".into()
                    },
                    format!(
                        "{}/{}",
                        t.operations.iter().filter(|o| o.is_available()).count(),
                        t.operations.len()
                    ),
                ]
            }),
        );
        println!(
            "detail: --target <tag|program|S0_x_n>; ops = available/modelled. Model only: nothing is written."
        );
        return Ok(());
    }
    if targets.is_empty() {
        anyhow::bail!(
            "no faceplate object matches {:?}",
            target.unwrap_or_default()
        );
    }
    for t in &targets {
        println!(
            "{:?} {} #{} ({}) {}  {}",
            t.kind,
            t.program,
            t.block,
            t.popup_symbol(),
            t.primary_tag.clone().unwrap_or_default(),
            t.function_block.clone().unwrap_or_default()
        );
        print_text_table(
            &["pin", "dir", "binding"],
            t.pins.iter().map(|p| {
                vec![
                    p.name.clone(),
                    if p.output { "out" } else { "in" }.into(),
                    faceplate_pin_text(p),
                ]
            }),
        );
        print_text_table(
            &["operation", "origin", "writes", "blocked / notes"],
            t.operations.iter().map(|o| {
                vec![
                    o.label.clone(),
                    format!("{:?}", o.origin),
                    faceplate_steps_text(o),
                    o.blocked_by
                        .iter()
                        .chain(o.notes.iter())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("；"),
                ]
            }),
        );
        if !t.faceplate.issues.is_empty() {
            println!("vendor panel: {}", t.faceplate.issues.join("；"));
        }
    }
    Ok(())
}

/// `snet apu xref`: who reads / writes a record point (read-only).
fn xref_apu(
    output: OutputFormat,
    directory: &Path,
    queries: &[String],
    contains: bool,
    data_directory: Option<&str>,
    system_dir: Option<&Path>,
    platform: u16,
) -> Result<()> {
    use snet_apu::analysis::{xref, XrefHit, XrefMatch};

    let options = ApuOptions {
        system_dir: system_dir.map(Path::to_path_buf),
        platform: Some(platform),
    };
    let report = inspect_apu_project(directory, &options)?;
    let dataset = select_apu_dataset(&report, directory, data_directory)?;
    let tags = load_apu_tag_map(directory);
    let mode = if contains {
        XrefMatch::Contains
    } else {
        XrefMatch::Exact
    };
    let entries = xref(&dataset.document, tags.as_ref(), queries, mode);
    match output {
        OutputFormat::Json => print_json(&json!({
            "dataset": dataset.directory,
            "queries": queries,
            "points": entries,
        })),
        OutputFormat::Text => {
            if entries.is_empty() {
                println!(
                    "no algorithm pin references {} in {} (pictures and history are not searched)",
                    queries.join(", "),
                    dataset.directory
                );
                return Ok(());
            }
            let place = |hit: &XrefHit| {
                vec![
                    hit.pou.clone(),
                    format!("#{} {}", hit.block, hit.block_type),
                    if hit.pin_name.is_empty() {
                        hit.pin.clone()
                    } else {
                        format!("{} ({})", hit.pin, hit.pin_name)
                    },
                    if hit.negated { "取反" } else { "" }.to_owned(),
                ]
            };
            for entry in &entries {
                let name = entry
                    .tag
                    .clone()
                    .unwrap_or_else(|| format!("0x{:X} (不在点表)", entry.reference));
                match &entry.comment {
                    Some(comment) => println!("{name}  # {comment}"),
                    None => println!("{name}"),
                }
                for (label, hits) in [
                    ("写 (输出到该点)", &entry.writes),
                    ("读 (该点接到输入)", &entry.reads),
                ] {
                    if hits.is_empty() {
                        println!("  {label}: -");
                    } else {
                        println!("  {label}:");
                        print_text_table(&["POU", "BLOCK", "PIN", ""], hits.iter().map(place));
                    }
                }
            }
            Ok(())
        }
    }
}

/// One written SVG file, as reported by `apu render`.
#[derive(Serialize)]
struct ApuRenderEntry {
    dataset: String,
    pou: String,
    kind: String,
    blocks: usize,
    links: usize,
    labels: usize,
    /// Drawing size in canvas units (`CtrlPrjSrc.iec` coordinates).
    canvas: String,
    files: Vec<String>,
}

/// `snet apu render`: redraw FBD programs as printable SVG (read-only).
#[allow(clippy::too_many_arguments)]
fn render_apu(
    output: OutputFormat,
    directory: &Path,
    pou_filters: &[String],
    out: &Path,
    data_directory: Option<&str>,
    system_dir: Option<&Path>,
    platform: u16,
    scale: f64,
    page: Option<&str>,
    tile: Option<&str>,
    no_tags: bool,
    no_header: bool,
) -> Result<()> {
    use snet_apu::{
        pou_canvas_size, render_pou_pages, render_pou_sheet, render_pou_svg, Paper, RenderOptions,
        TagEntry,
    };
    use std::collections::HashMap;

    if !(0.2..=8.0).contains(&scale) {
        anyhow::bail!("--scale must be between 0.2 and 8.0, got {scale}");
    }
    let parse_paper = |name: &str| {
        Paper::parse(name).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown paper {name:?}; use a4, a3, a2, a1 or a0 (optionally -portrait)"
            )
        })
    };
    let sheet = page.map(parse_paper).transpose()?;
    let tiles = tile.map(parse_paper).transpose()?;

    let options = ApuOptions {
        system_dir: system_dir.map(Path::to_path_buf),
        platform: Some(platform),
    };
    let report = inspect_apu_project(directory, &options)?;
    let dataset = select_apu_dataset(&report, directory, data_directory)?;

    let filters: Vec<String> = pou_filters.iter().map(|name| name.to_lowercase()).collect();
    let selected: Vec<&snet_apu::ApuPou> = dataset
        .document
        .pous
        .iter()
        .filter(|pou| {
            filters.is_empty() || filters.iter().any(|f| pou.name.to_lowercase().contains(f))
        })
        .collect();
    if selected.is_empty() {
        anyhow::bail!(
            "no POU matches {:?} in {}; available: {}",
            pou_filters,
            dataset.directory,
            dataset
                .document
                .pous
                .iter()
                .map(|pou| pou.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let tags: Option<HashMap<u32, TagEntry>> = if no_tags {
        None
    } else {
        match parse_project_directory(directory, None) {
            Ok(catalog) => Some(
                catalog
                    .points
                    .iter()
                    .map(|point| {
                        (
                            u32::from(point.packed_index),
                            TagEntry {
                                tag: point.tag.clone(),
                                comment: point.comment.clone().unwrap_or_default(),
                            },
                        )
                    })
                    .collect(),
            ),
            Err(error) => {
                eprintln!("warning: record-point names unavailable ({error}); pins show 点#index");
                None
            }
        }
    };

    let into_directory = tiles.is_some() || selected.len() > 1;
    if into_directory && out.extension().is_some_and(|ext| ext == "svg") {
        anyhow::bail!(
            "{} program(s) / tiled output: --out must be a folder, got {}",
            selected.len(),
            out.display()
        );
    }
    let destination = if into_directory || out.is_dir() {
        fs::create_dir_all(out)?;
        Some(out.to_path_buf())
    } else {
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        None
    };

    let mut entries = Vec::new();
    for pou in &selected {
        let render = RenderOptions {
            document: Some(&dataset.document),
            tags: tags.as_ref(),
            scale,
            header: !no_header,
            title: !no_header,
        };
        let (width, height) = pou_canvas_size(pou, &render);
        let stem = file_stem(&pou.name);
        let mut files = Vec::new();
        match (tiles, sheet) {
            (Some(paper), _) => {
                for page in render_pou_pages(pou, &render, paper) {
                    let path = out.join(format!("{stem}-{}.svg", page.suffix));
                    fs::write(&path, &page.svg)?;
                    files.push(path.display().to_string());
                }
            }
            (None, Some(paper)) => {
                let svg = render_pou_sheet(pou, &render, paper);
                let path = match &destination {
                    Some(root) => root.join(format!("{stem}.svg")),
                    None => out.to_path_buf(),
                };
                fs::write(&path, svg)?;
                files.push(path.display().to_string());
            }
            (None, None) => {
                let svg = render_pou_svg(pou, &render);
                let path = match &destination {
                    Some(root) => root.join(format!("{stem}.svg")),
                    None => out.to_path_buf(),
                };
                fs::write(&path, svg)?;
                files.push(path.display().to_string());
            }
        }
        entries.push(ApuRenderEntry {
            dataset: dataset.directory.clone(),
            pou: pou.name.clone(),
            kind: pou.kind.to_string(),
            blocks: pou.blocks.len(),
            links: pou.links.len(),
            labels: pou
                .labels
                .iter()
                .filter(|label| !label.text.trim().is_empty())
                .count(),
            canvas: format!("{width:.0}×{height:.0}"),
            files,
        });
    }

    match output {
        OutputFormat::Json => print_json(&entries),
        OutputFormat::Text => {
            for entry in &entries {
                println!(
                    "{}\n  {} {} · {} 块 / {} 连线 / {} 注释 · 画布 {}",
                    entry.pou,
                    entry.dataset,
                    entry.kind,
                    entry.blocks,
                    entry.links,
                    entry.labels,
                    entry.canvas
                );
                for file in &entry.files {
                    println!("  -> {file}");
                }
            }
            println!();
            println!(
                "打印：用浏览器或 Inkscape 打开 SVG，页面缩放选“适应纸张”；\
                 一整张放不下时用 --tile a3 分页，按 r行c列 拼贴。"
            );
            Ok(())
        }
    }
}

/// POU name to file name: keep ASCII letters, digits, `-`, `_` and `.`.
fn file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect();
    if stem.is_empty() {
        "pou".to_owned()
    } else {
        stem
    }
}

fn run_add_blocks(
    output: OutputFormat,
    directory: &Path,
    data_directory: &str,
    spec: &snet_apu::edit::AddBlocksSpec,
    system_dir: Option<&Path>,
    to: Option<&Path>,
) -> Result<()> {
    let report = snet_apu::edit::add_blocks(directory, data_directory, spec, system_dir, to)?;
    match output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Text => {
            println!(
                "{}: {}POU {} (#{}) +{} blocks, +{} links, +{} labels",
                if to.is_some() {
                    "COPY WRITTEN"
                } else {
                    "PREVIEW ONLY"
                },
                if spec.new_program.is_some() {
                    "new "
                } else {
                    ""
                },
                report.pou,
                report.pou_number,
                report.blocks.len(),
                report.links.len(),
                report.labels.len()
            );
            for block in &report.blocks {
                println!(
                    "  block {} = #{} {} at ({},{}) arith {} units {:?}  [template {}]",
                    block.id,
                    block.index,
                    block.type_name,
                    block.x,
                    block.y,
                    block.arith_id,
                    block.units,
                    block.template
                );
                if let Some(fb) = &block.instance_of {
                    let units: usize = block.expansion.iter().map(|(_, u)| u.len()).sum();
                    println!(
                        "    instance of {fb}: arith ids {}+{}, expansion of {} blocks / {units} run units",
                        block.arith_id,
                        block.second_arith_id.unwrap_or(block.arith_id),
                        block.expansion.len()
                    );
                }
            }
            for link in &report.links {
                println!(
                    "  link {}: {}.out{} -> {}.in{}",
                    link.id, link.from, link.from_output, link.to, link.to_input
                );
            }
            for label in &report.labels {
                println!(
                    "  label {} at ({},{}) {}x{}: {}",
                    label.id, label.x, label.y, label.width, label.height, label.text
                );
            }
            for (tag, index) in &report.points {
                println!("  point {tag} = index {index}");
            }
            for warning in &report.warnings {
                println!("  note: {warning}");
            }
            for file in &report.written_files {
                println!("  file: {file}");
            }
            if let Some(path) = &report.output {
                println!("Output: {}", plain_path(path));
            }
            println!("{}", report.next_steps);
            Ok(())
        }
    }
}

fn print_apu_report(report: &ApuReport, blocks: bool, pou_filter: Option<&str>) {
    let mut details = vec![("PROJECT ROOT", report.project_root.display().to_string())];
    if let Some(id) = &report.project_id_hex {
        details.push(("PROJECT ID", id.clone()));
    }
    details.push(match &report.library {
        Some(library) => (
            "BLOCK LIBRARY",
            format!(
                "{} · {} types · platform {} · {} allowed ids",
                library.system_dir.display(),
                library.block_types,
                library
                    .platform
                    .map(|platform| platform.to_string())
                    .unwrap_or_else(|| "-".into()),
                library.platform_blocks.unwrap_or_default()
            ),
        ),
        None => (
            "BLOCK LIBRARY",
            "not loaded (pass --system-dir <UWin System>)".to_string(),
        ),
    });
    print_text_details(details);

    for dataset in &report.datasets {
        println!("\n{}", dataset.directory);
        let mut rows = vec![("FORMAT", dataset.document.format_version.clone())];
        if let Some(configuration) = &dataset.document.configuration {
            if let Some(saved) = &configuration.saved_at {
                rows.push(("SAVED AT", saved.clone()));
            }
            if let Some(id) = &configuration.project_id_hex {
                rows.push(("PROJECT ID", id.clone()));
            }
            rows.push(("BASE CYCLE", format!("{} ms", configuration.base_cycle_ms)));
            rows.push((
                "ARITH IDS",
                format!(
                    "{} ids / {} entries",
                    configuration.arith_id_count, configuration.arith_entry_count
                ),
            ));
        }
        rows.push((
            "POUS",
            format!(
                "{} ({} programs, {} function blocks)",
                dataset.summary.pous, dataset.summary.programs, dataset.summary.function_blocks
            ),
        ));
        rows.push((
            "GRAPH",
            format!(
                "{} blocks · {} links · {} labels · {} variables",
                dataset.summary.blocks,
                dataset.summary.links,
                dataset.summary.labels,
                dataset.summary.variables
            ),
        ));
        if let Some(structctl) = &dataset.control_structures {
            rows.push((
                "STRUCTCTL",
                format!(
                    "{} control structures × {} bytes",
                    structctl.count, structctl.record_bytes
                ),
            ));
        }
        print_text_details(rows);

        if !dataset.summary.block_types.is_empty() {
            print_text_table(
                &["ID", "NAME", "ZH", "COUNT"],
                dataset.summary.block_types.iter().map(|entry| {
                    vec![
                        entry.id.to_string(),
                        entry.name.clone().unwrap_or_else(|| "-".into()),
                        entry.name_zh.clone().unwrap_or_else(|| "-".into()),
                        entry.count.to_string(),
                    ]
                }),
            );
        }
        print_text_table(
            &["FILE", "BYTES", "ENC", "CRC32", "HASH"],
            dataset.files.iter().map(|file| {
                vec![
                    file.name.clone(),
                    file.bytes.to_string(),
                    if file.encrypted { "yes" } else { "no" }.into(),
                    format!("0x{:08X}", file.crc32),
                    match (file.crc32_ok, file.expected_crc32) {
                        (Some(true), _) => "ok".to_string(),
                        (Some(false), Some(expected)) => format!("MISMATCH (0x{expected:08X})"),
                        _ => "no sidecar".to_string(),
                    },
                ]
            }),
        );
        print_text_table(
            &["CHECK", "STATUS", "DETAIL"],
            dataset.checks.iter().map(|check| {
                vec![
                    check.name.clone(),
                    check.status.label().to_owned(),
                    check.detail.clone(),
                ]
            }),
        );
    }

    if !report.checks.is_empty() {
        println!("\nAPU checks");
        print_text_table(
            &["CHECK", "STATUS", "DETAIL"],
            report.checks.iter().map(|check| {
                vec![
                    check.name.clone(),
                    check.status.label().to_owned(),
                    check.detail.clone(),
                ]
            }),
        );
    }

    if blocks {
        print_apu_blocks(report, pou_filter);
    }
}

fn print_apu_blocks(report: &ApuReport, pou_filter: Option<&str>) {
    let filter = pou_filter.map(str::to_lowercase);
    for dataset in &report.datasets {
        for pou in &dataset.document.pous {
            if let Some(filter) = &filter {
                if !pou.name.to_lowercase().contains(filter) {
                    continue;
                }
            }
            println!(
                "\n{} · {} {} · cycle {}{}",
                dataset.directory,
                pou.kind,
                pou.name,
                pou.cycle
                    .map(|cycle| cycle.to_string())
                    .unwrap_or_else(|| "-".into()),
                if pou.description.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", pou.description.replace(['\r', '\n'], " "))
                }
            );
            if let Some(language) = &pou.language {
                println!("language {language}");
            }
            for section in &pou.variables {
                if section.variables.is_empty() {
                    continue;
                }
                let list: Vec<String> = section
                    .variables
                    .iter()
                    .map(|v| {
                        format!(
                            "{}: {}{} := {}",
                            v.name,
                            v.data_type.as_deref().unwrap_or("?"),
                            if v.retain { " RETAIN" } else { "" },
                            v.initial.as_deref().unwrap_or("-")
                        )
                    })
                    .collect();
                println!("{} {}", section.kind, list.join(", "));
            }
            if let Some(source) = &pou.st_source {
                println!("ST source:");
                for line in source.lines() {
                    println!("  | {line}");
                }
                if pou.blocks.is_empty() {
                    println!("(not compiled: no blocks yet)");
                } else {
                    println!(
                        "compiled into {} blocks; run order {}",
                        pou.blocks.len(),
                        pou.execution_order
                            .iter()
                            .map(u32::to_string)
                            .collect::<Vec<_>>()
                            .join(" ")
                    );
                }
            }
            print_text_table(
                &[
                    "IDX", "TYPE", "NAME", "ZH", "IN", "OUT", "X", "Y", "IF", "LABEL",
                ],
                pou.blocks.iter().map(|block| {
                    vec![
                        block.index.to_string(),
                        block.type_id.to_string(),
                        block.type_name.clone().unwrap_or_else(|| "-".into()),
                        block.type_name_zh.clone().unwrap_or_else(|| "-".into()),
                        block.inputs.len().to_string(),
                        block.outputs.len().to_string(),
                        block.x.to_string(),
                        block.y.to_string(),
                        block
                            .condition
                            .map_or_else(|| "-".into(), |c| format!("#{c}")),
                        if block.label.is_empty() {
                            "-".into()
                        } else {
                            block.label.clone()
                        },
                    ]
                }),
            );
            let mut pins = Vec::new();
            for block in &pou.blocks {
                for (index, pin) in block.inputs.iter().enumerate() {
                    pins.push(apu_pin_row(block.index, index + 1, pin));
                }
                for (index, pin) in block.outputs.iter().enumerate() {
                    pins.push(apu_pin_row(block.index, index + 1, pin));
                }
            }
            print_text_table(
                &[
                    "BLOCK", "DIR", "PIN", "KIND", "REF", "TYPE", "VALUE", "COMMENT",
                ],
                pins,
            );
        }
    }
}

fn apu_pin_row(block: u32, pin: usize, value: &ApuPin) -> Vec<String> {
    vec![
        block.to_string(),
        match value.direction {
            ApuPinDirection::Input => "in".to_string(),
            ApuPinDirection::Output => "out".to_string(),
        },
        pin.to_string(),
        match value.kind_code {
            0 | 3 => "unconnected".to_string(),
            1 => "constant".to_string(),
            2 => "record_point".to_string(),
            4 | 5 => "local".to_string(),
            6 => "local_alt".to_string(),
            11 => "block_output".to_string(),
            other => format!("kind_{other}"),
        },
        match (value.info_id, value.block_output()) {
            (Some(id), _) => format!("0x{id:08X} ({})", value.reference),
            (None, Some((block, out))) => format!("#{block}.out{}", out + 1),
            (None, None) => value.reference.to_string(),
        },
        format!(
            "{}{}",
            value.type_code,
            if value.negated { " !" } else { "" }
        ),
        value
            .value
            .map(|value| format!("{value}"))
            .unwrap_or_default(),
        value.comment.clone(),
    ]
}

/// Operations of an `apu edit` spec that are inferred from saved files only and have not
/// been compared with an editor save (see `snet_apu::modify` module notes).
fn unverified_edit_ops(spec: &snet_apu::modify::EditSpec) -> Vec<&'static str> {
    use snet_apu::modify::{EditOp, EditScope};
    let mut names: Vec<&'static str> = Vec::new();
    let mut add = |name: &'static str| {
        if !names.contains(&name) {
            names.push(name);
        }
    };
    for op in &spec.ops {
        match op {
            EditOp::DeleteBlock { .. } => add("delete_block"),
            EditOp::Unlink { .. } => add("unlink"),
            EditOp::DeleteLabel { .. } => add("delete_label"),
            EditOp::SetCycle { .. } => add("set_cycle"),
            EditOp::SetManualOrder { .. } => add("set_manual_order"),
            EditOp::SetBlockOrder { .. } => add("set_block_order"),
            EditOp::SetProgramTags { .. } => add("set_program_tags"),
            EditOp::SetOutput { var: Some(_), .. } => add("set_output(var)"),
            EditOp::SetInput { value, .. } if value.get("var").is_some() => add("set_input(var)"),
            _ => {}
        }
    }
    if spec.scope == EditScope::Library {
        add("scope: library");
    }
    if spec.bump_pin_edits {
        add("bump_pin_edits");
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unverified_apu_edit_ops_are_flagged() {
        let spec: snet_apu::modify::EditSpec = serde_json::from_value(json!({
            "pou": "P", "scope": "library", "bump_pin_edits": true,
            "ops": [
                {"op": "set_input", "block": 1, "pin": 2, "value": 1.0},
                {"op": "set_input", "block": 1, "pin": 3, "value": {"var": "X"}},
                {"op": "set_cycle", "cycles": 20},
                {"op": "delete_block", "block": 4},
                {"op": "set_program_tags", "run_enable": "@T", "run_time": null}
            ]
        }))
        .unwrap();
        assert_eq!(
            unverified_edit_ops(&spec),
            [
                "set_input(var)",
                "set_cycle",
                "delete_block",
                "set_program_tags",
                "scope: library",
                "bump_pin_edits"
            ]
        );
        let verified: snet_apu::modify::EditSpec = serde_json::from_value(json!({
            "pou": "P",
            "ops": [{"op": "set_input", "block": 1, "pin": 2, "value": "@T"}]
        }))
        .unwrap();
        assert!(unverified_edit_ops(&verified).is_empty());
    }

    #[test]
    fn sim_times_and_assignments_parse() {
        // Base cycle 50 ms.
        assert_eq!(parse_sim_time("30s", 50).unwrap(), 600);
        assert_eq!(parse_sim_time("30", 50).unwrap(), 600);
        assert_eq!(parse_sim_time("500ms", 50).unwrap(), 10);
        assert_eq!(parse_sim_time("2m", 50).unwrap(), 2400);
        assert_eq!(parse_sim_time("40t", 50).unwrap(), 40);
        assert_eq!(parse_sim_time("0.5s", 50).unwrap(), 10);
        assert!(parse_sim_time("10x", 50).is_err());
        assert!(parse_sim_time("abc", 50).is_err());
        assert_eq!(
            parse_sim_assignment("TAG1001_K=2.6").unwrap(),
            ("TAG1001_K".to_owned(), 2.6)
        );
        assert!(parse_sim_assignment("TAG1001_K").is_err());
        assert!(parse_sim_assignment("TAG1001_K=x").is_err());
    }
}
