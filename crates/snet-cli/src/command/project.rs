//! `snet project` (offline project parsing and rewrites) and `snet pic` (runtime pictures).

use super::*;

pub(super) async fn manage_project(args: SnetProjectArgs, output: OutputFormat) -> Result<()> {
    match args.command {
        SnetProjectCommand::Profile {
            project,
            system_dir,
        } => picture_analysis::profile(&project, system_dir, output),
        SnetProjectCommand::Verify {
            directory,
            baseline,
            system_dir,
        } => {
            for path in std::iter::once(&directory).chain(baseline.iter()) {
                anyhow::ensure!(
                    path.join("ProjectCfg.cfg").is_file(),
                    "missing ProjectCfg.cfg in {}",
                    path.display()
                );
            }
            let system =
                system_dir.or_else(snet_engineering::algorithms::model::default_system_dir);
            let report = snet_engineering::verification::verify(
                baseline.as_deref(),
                &directory,
                system.as_deref(),
            )
            .map_err(anyhow::Error::msg)?;
            let failed = report["status"] == "fail";
            diagnostics::emit(Ok(report), output)?;
            anyhow::ensure!(!failed, "project verification failed");
            Ok(())
        }
        SnetProjectCommand::Batch {
            project,
            spec,
            to,
            system_dir,
        } => {
            use snet_engineering::service::{Change, Workspace};
            let mut request: serde_json::Value = crate::lifecycle::read_spec(&spec)?;
            let object = request
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("expected batch object"))?;
            object.entry("kind").or_insert(json!("batch"));
            let plan: Change = serde_json::from_value(request)?;
            if !matches!(plan, Change::Batch { .. }) {
                anyhow::bail!("expected kind=batch")
            }
            let ws = Workspace {
                root: project,
                system: system_dir.or_else(snet_engineering::algorithms::model::default_system_dir),
            };
            let mut result = ws.change(plan, to.as_deref()).map_err(anyhow::Error::msg)?;
            result["mode"] = json!(if to.is_some() { "written" } else { "preview" });
            result["output"] = json!(to);
            diagnostics::emit(Ok(result), output)
        }
        SnetProjectCommand::Snapshot { source, points } => {
            let system = source
                .system_dir
                .or_else(snet_engineering::algorithms::model::default_system_dir);
            let index =
                snet_engineering::index::ProjectIndex::catalogs(&source.project, system.as_deref())
                    .map_err(anyhow::Error::msg)?;
            diagnostics::emit(
                index.snapshot(&source.project, &points, source.station),
                output,
            )
        }
        SnetProjectCommand::Diff {
            left,
            right,
            system_dir,
        } => {
            let system =
                system_dir.or_else(snet_engineering::algorithms::model::default_system_dir);
            diagnostics::emit(
                snet_engineering::comparison::compare(&left, &right, system.as_deref()),
                output,
            )
        }
        SnetProjectCommand::Index(source) => {
            diagnostics::emit(Ok(diagnostics::load(&source)?.summary()), output)
        }
        SnetProjectCommand::Audit { source, kind } => diagnostics::emit(
            diagnostics::load(&source)?.audit(kind.as_deref(), source.station),
            output,
        ),
        SnetProjectCommand::Current { root, project_list } => diagnostics::emit(
            snet_engineering::versions::current_with_list(&root, project_list.as_deref()),
            output,
        ),
        SnetProjectCommand::Versions { root } => {
            diagnostics::emit(snet_engineering::versions::versions(&root), output)
        }
        SnetProjectCommand::Match { root, capture } => diagnostics::emit(
            snet_engineering::versions::match_capture(&root, &capture),
            output,
        ),
        SnetProjectCommand::SetProjectId {
            directory,
            id,
            to,
            project_cfg_only,
        } => {
            let value = parse_u64(&id)?;
            let report = snet_protocol::project_station::set_project_id(
                &directory,
                value,
                to.as_deref(),
                !project_cfg_only,
            )?;
            match output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Text => {
                    println!(
                        "{}: project {} {} -> {} ({})",
                        if to.is_some() {
                            "COPY WRITTEN"
                        } else {
                            "PREVIEW ONLY"
                        },
                        report.project_name,
                        report.before,
                        report.after,
                        report.scope
                    );
                    for change in &report.changes {
                        println!(
                            "{} @0x{:X}: {} -> {}",
                            change.file, change.offset, change.before, change.after
                        );
                    }
                    if report.checksum_updates > 0 {
                        println!(
                            "CRC32 companions {}: {}",
                            if to.is_some() { "updated" } else { "to update" },
                            report.checksum_updates
                        );
                    }
                    if let Some(path) = &report.output {
                        println!("Output: {}", plain_path(path));
                    }
                    println!(
                        "{} files {}",
                        report.written_files.len(),
                        if to.is_some() { "written" } else { "to write" }
                    );
                    println!("{}", report.validation);
                    Ok(())
                }
            }
        }
        SnetProjectCommand::Config {
            directory,
            system_dir,
        } => crate::project_config::show_project_config(&directory, system_dir.as_deref(), output),
        SnetProjectCommand::Hardware {
            directory,
            data_directory,
            channels,
            system_dir,
        } => crate::hardware::show_hardware(
            &directory,
            data_directory.as_deref(),
            channels,
            system_dir.as_deref(),
            output,
        ),
        SnetProjectCommand::Alarms {
            directory,
            data_directory,
        } => crate::alarm_info::show_alarms(&directory, data_directory.as_deref(), output),
        SnetProjectCommand::IdScan { directory } => {
            let report = snet_protocol::project_station::scan_project_id(&directory)?;
            match output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Text => {
                    println!(
                        "project {} ID {}; {} files scanned",
                        report.project_name, report.project_id, report.files_scanned
                    );
                    for occurrence in &report.occurrences {
                        println!(
                            "{} @0x{:X}: {} [{}]{} {}",
                            occurrence.file,
                            occurrence.offset,
                            occurrence.id,
                            occurrence.kind,
                            if occurrence.encrypted {
                                " encrypted"
                            } else {
                                ""
                            },
                            if occurrence.matches_project {
                                "OK"
                            } else {
                                "MISMATCH"
                            }
                        );
                    }
                    println!(
                        "{} occurrences, {} mismatches, {} unclassified, {} unreadable",
                        report.occurrences.len(),
                        report.mismatches,
                        report.unclassified,
                        report.unreadable.len()
                    );
                    for item in &report.unreadable {
                        println!("unreadable: {item}");
                    }
                    Ok(())
                }
            }
        }
        SnetProjectCommand::SetSnetAddress {
            directory,
            data_directory,
            address,
            to,
        } => {
            let report = snet_protocol::project_station::set_station_snet_address(
                &directory,
                &data_directory,
                address,
                to.as_deref(),
            )?;
            match output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Text => {
                    println!(
                        "{}: station {} ({}, index {}) SNet base address {} -> {}, {} controllers",
                        if to.is_some() {
                            "COPY WRITTEN"
                        } else {
                            "PREVIEW ONLY"
                        },
                        report.station_name,
                        report.data_directory,
                        report.station_index,
                        report.before,
                        report.after,
                        report.controllers
                    );
                    for change in &report.changes {
                        println!(
                            "{} @0x{:X}: {} -> {}",
                            change.file, change.offset, change.before, change.after
                        );
                    }
                    if let Some(path) = &report.output {
                        println!("Output: {}", plain_path(path));
                    }
                    println!("{}", report.validation);
                    Ok(())
                }
            }
        }
        SnetProjectCommand::Remap {
            directory,
            data_directory,
            mapping,
            to,
        } => {
            let rows = snet_protocol::project_mapping::read_mapping_file(&mapping)?;
            let report = snet_protocol::project_mapping::remap_project(
                &directory,
                &data_directory,
                &rows,
                to.as_deref(),
            )?;
            match output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Text => {
                    println!(
                        "{}: {} points, {} changed",
                        if to.is_some() {
                            "COPY WRITTEN"
                        } else {
                            "PREVIEW ONLY"
                        },
                        report.changes.len(),
                        report.changed_points
                    );
                    for row in &report.changes {
                        println!(
                            "{}: {} -> {}{}",
                            row.tag,
                            row.before.as_deref().unwrap_or("unlinked"),
                            row.after,
                            if row.changed { "" } else { " (unchanged)" }
                        );
                    }
                    if let Some(path) = &report.output {
                        println!("Output: {}", plain_path(path));
                    }
                    println!("{}", report.validation);
                    Ok(())
                }
            }
        }
        SnetProjectCommand::EditPoints {
            directory,
            data_directory,
            spec,
            system_dir,
            to,
        } => {
            let spec: snet_protocol::project_points::PointsSpec =
                crate::lifecycle::read_spec(&spec)?;
            // `unit_0.ut` lets `point_attributes[].unit` be a symbol and checks unit ids.
            let units = match &system_dir {
                Some(dir) => {
                    let path = dir.join("unit_0.ut");
                    Some(snet_protocol::UnitCatalog::parse_ini(
                        &fs::read(&path).map_err(|error| {
                            anyhow::anyhow!(
                                "reading {} (from --system-dir): {error}",
                                path.display()
                            )
                        })?,
                    )?)
                }
                None => None,
            };
            let report = snet_protocol::project_points::edit_points_with_units(
                &directory,
                &data_directory,
                &spec,
                to.as_deref(),
                units.as_ref(),
            )?;
            match output {
                OutputFormat::Json => {
                    let verified = report.unverified_operations.is_empty();
                    let mut value = serde_json::to_value(&report)?;
                    if let serde_json::Value::Object(map) = &mut value {
                        map.insert("verified_against_vendor".into(), verified.into());
                    }
                    print_json(&value)
                }
                OutputFormat::Text => {
                    println!(
                        "{}: +{} groups, {} renamed, -{} groups, +{} points, {} changed, -{} points, {} attribute edits",
                        if to.is_some() {
                            "COPY WRITTEN"
                        } else {
                            "PREVIEW ONLY"
                        },
                        report.added_groups.len(),
                        report.renamed_groups.len(),
                        report.deleted_groups.len(),
                        report.added_points.len(),
                        report.changed_points.len(),
                        report.deleted_points.len(),
                        report.attribute_changes.len()
                    );
                    for (name, id) in &report.added_groups {
                        println!("  group {name} (id 0x{id:X})");
                    }
                    for (from, to) in &report.renamed_groups {
                        println!("  group {from} -> {to}");
                    }
                    for (tag, index) in &report.added_points {
                        println!("  point {tag} = index {index}");
                    }
                    for tag in &report.changed_points {
                        println!("  changed {tag}");
                    }
                    for (tag, index) in &report.deleted_points {
                        println!("  deleted point {tag} (frees index {index})");
                    }
                    for (name, id) in &report.deleted_groups {
                        println!("  deleted group {name} (frees id 0x{id:X})");
                    }
                    for line in &report.attribute_changes {
                        println!("  attributes {line}");
                    }
                    if !report.unverified_operations.is_empty() {
                        println!(
                            "  UNVERIFIED (not compared with a vendor save): {}",
                            report.unverified_operations.join(", ")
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
                    println!("{}", report.validation);
                    Ok(())
                }
            }
        }
        SnetProjectCommand::Station {
            directory,
            spec,
            to,
        } => crate::lifecycle::project_station(&directory, &spec, to.as_deref(), output),
        SnetProjectCommand::New { spec, template, to } => {
            crate::lifecycle::project_new(&spec, template.as_deref(), to.as_deref(), output)
        }
        SnetProjectCommand::HardwareEdit {
            directory,
            data_directory,
            spec,
            to,
        } => crate::lifecycle::project_hardware_edit(
            &directory,
            &data_directory,
            &spec,
            to.as_deref(),
            output,
        ),
        SnetProjectCommand::SetRange {
            directory,
            data_directory,
            ranges,
            to,
        } => {
            let report = snet_protocol::project_range::set_point_ranges(
                &directory,
                &data_directory,
                &ranges,
                to.as_deref(),
            )?;
            match output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Text => {
                    println!(
                        "{}: {} points, {} changed",
                        if to.is_some() {
                            "COPY WRITTEN"
                        } else {
                            "PREVIEW ONLY"
                        },
                        report.changes.len(),
                        report.changed_points
                    );
                    for row in &report.changes {
                        println!(
                            "{} (index {}): {}~{} -> {}~{}{}{}",
                            row.tag,
                            row.packed_index,
                            row.before_low,
                            row.before_high,
                            row.after_low,
                            row.after_high,
                            if row.changed { "" } else { " (unchanged)" },
                            if row.legacy_differed {
                                " [legacy dev.db had a different range]"
                            } else {
                                ""
                            }
                        );
                    }
                    for file in &report.written_files {
                        println!("  file: {file}");
                    }
                    if let Some(path) = &report.output {
                        println!("Output: {}", plain_path(path));
                    }
                    println!("{}", report.validation);
                    Ok(())
                }
            }
        }
        SnetProjectCommand::Inspect {
            directory,
            unit_catalog,
        } => {
            let catalog = parse_project_directory(&directory, unit_catalog.as_deref())?;
            print_project_catalog(&catalog, output)
        }
        SnetProjectCommand::Import {
            directory,
            unit_catalog,
        } => {
            let catalog = parse_project_directory(&directory, unit_catalog.as_deref())?;
            let source_label = directory
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("UWin project");
            let pool = database::connect().await?;
            database::migrate(&pool).await?;
            let summary = database::import_snet_project(&pool, &catalog, source_label).await?;
            pool.close().await;
            match output {
                OutputFormat::Json => print_json(&summary),
                OutputFormat::Text => {
                    print_text_details([
                        ("PROJECT", summary.project_name),
                        ("STATION", summary.station.to_string()),
                        ("POINTS", summary.points.to_string()),
                        ("FINGERPRINT", summary.fingerprint),
                        (
                            "REPLACED ACTIVE",
                            summary.replaced_active_project.to_string(),
                        ),
                    ]);
                    Ok(())
                }
            }
        }
        SnetProjectCommand::List => {
            let pool = database::connect().await?;
            database::migrate(&pool).await?;
            let projects = database::list_snet_projects(&pool).await?;
            pool.close().await;
            match output {
                OutputFormat::Json => print_json(&projects),
                OutputFormat::Text => {
                    print_text_table(
                        &[
                            "ACTIVE", "STATION", "PROJECT", "POINTS", "SOURCE", "IMPORTED",
                        ],
                        projects.into_iter().map(|project| {
                            vec![
                                project.active.to_string(),
                                project.station.to_string(),
                                project.project_name,
                                project.point_count.to_string(),
                                project.source_label,
                                project.imported_at,
                            ]
                        }),
                    );
                    Ok(())
                }
            }
        }
        SnetProjectCommand::Points {
            station,
            packed_index,
            info_id,
            tag,
            limit,
            export,
        } => {
            let query = SnetPointQuery {
                station: station.as_deref().map(parse_byte).transpose()?,
                packed_index: packed_index.as_deref().map(parse_u16).transpose()?,
                info_id: info_id.as_deref().map(parse_u32).transpose()?,
                tag,
                limit,
            };
            let pool = database::connect().await?;
            database::migrate(&pool).await?;
            let points = database::list_snet_points(&pool, &query).await?;
            pool.close().await;
            if let Some(path) = export.as_deref() {
                export_points(path, &points)?;
            }
            match output {
                OutputFormat::Json => print_json(&points),
                OutputFormat::Text => {
                    print_points(&points);
                    if let Some(path) = export {
                        println!("exported {} rows to {}", points.len(), path.display());
                    }
                    Ok(())
                }
            }
        }
    }
}

fn print_project_catalog(catalog: &ProjectCatalog, output: OutputFormat) -> Result<()> {
    match output {
        OutputFormat::Json => print_json(catalog),
        OutputFormat::Text => {
            let comments = catalog
                .points
                .iter()
                .filter(|point| point.comment.is_some())
                .count();
            let units = catalog
                .points
                .iter()
                .filter(|point| point.unit.is_some())
                .count();
            let ranges = catalog
                .points
                .iter()
                .filter(|point| point.engineering_low.is_some())
                .count();
            print_text_details([
                ("PROJECT", catalog.project_name.clone()),
                (
                    "STATION",
                    format!("{} ({})", catalog.station, catalog.station_name),
                ),
                ("DATA DIRECTORY", catalog.data_directory.clone()),
                (
                    "WIRE PROJECT ID",
                    catalog
                        .wire_project_id
                        .clone()
                        .unwrap_or_else(|| "unknown".into()),
                ),
                ("POINTS", catalog.points.len().to_string()),
                ("COMMENTS", comments.to_string()),
                ("CONFIGURED UNITS", units.to_string()),
                ("ENGINEERING RANGES", ranges.to_string()),
                ("FINGERPRINT", catalog.fingerprint.clone()),
            ]);
            print_points(
                &catalog
                    .points
                    .iter()
                    .take(20)
                    .map(project_point_entry)
                    .collect::<Vec<_>>(),
            );
            if catalog.points.len() > 20 {
                println!("showing the first 20 points; use project import + project points to query all rows");
            }
            Ok(())
        }
    }
}

fn project_point_entry(point: &snet_protocol::ProjectPoint) -> SnetPointCatalogEntry {
    SnetPointCatalogEntry {
        project_id: String::new(),
        project_name: String::new(),
        station: point.station,
        station_name: String::new(),
        packed_index: point.packed_index,
        info_id: point.info_id,
        tag: point.tag.clone(),
        comment: point.comment.clone(),
        unit_id: point.unit_id,
        unit: point.unit.clone(),
        engineering_low: point.engineering_low,
        engineering_high: point.engineering_high,
        value_type: format!("{:?}", point.value_type).to_lowercase(),
        value_type_code: point.value_type_code,
        module_address: point.module_address,
        channel: point.channel,
        mapping_confidence: point.mapping_confidence.to_owned(),
    }
}

/// `snet pic render`: read-only SVG preview of a runtime picture.
pub(super) fn manage_pic(args: SnetPicArgs, output: OutputFormat) -> Result<()> {
    use snet_protocol::picture::{
        decode_picture_text, parse_dtx, parse_picture, render_svg, summarize_picture,
    };
    match args.command {
        SnetPicCommand::ProcessViews(command) => process::picture(command, output),
        SnetPicCommand::Analysis(command) => picture_analysis::run(command, output),
        SnetPicCommand::Spatial(command) => picture_scene::run(command, output),
        SnetPicCommand::Find {
            source,
            tag,
            picture,
            out,
        } => diagnostics::find(source, tag, picture, out, output),
        SnetPicCommand::Edit {
            project,
            data,
            spec,
            to,
        } => crate::lifecycle::pic_edit(&project, data.as_deref(), &spec, to.as_deref(), output),
        SnetPicCommand::Props {
            picture,
            system_dir,
            object,
        } => crate::picture_info::pic_props(
            &picture,
            system_dir.as_deref(),
            object.as_deref(),
            output,
        ),
        SnetPicCommand::Expr {
            expression,
            script,
            instance,
            values,
        } => {
            crate::picture_info::pic_expr(&expression, script, instance.as_deref(), &values, output)
        }
        SnetPicCommand::Project {
            project,
            data,
            gallery,
        } => crate::picture_info::pic_project(&project, data.as_deref(), gallery, output),
        SnetPicCommand::Render {
            picture,
            destination,
            dtx,
            gallery,
            points,
        } => {
            if destination == picture {
                anyhow::bail!(
                    "destination {} is the picture itself",
                    destination.display()
                );
            }
            let parsed = parse_picture(&decode_picture_text(&fs::read(&picture)?)?)?;
            // An explicit --dtx must exist; the sibling default is optional.
            let dtx_path = match dtx {
                Some(path) => Some(path),
                None => Some(picture.with_extension("dtx")).filter(|path| path.is_file()),
            };
            let records = match &dtx_path {
                Some(path) => parse_dtx(&fs::read(path)?)?,
                None => Default::default(),
            };
            let gallery = gallery.or_else(|| {
                picture
                    .parent()
                    .map(|directory| directory.join("Gallery"))
                    .filter(|directory| directory.is_dir())
            });
            let gallery =
                gallery.map(|directory| fs::canonicalize(&directory).unwrap_or(directory));
            let points = points.into_iter().collect();
            let svg = render_svg(&parsed, &records, gallery.as_deref(), &points);
            fs::write(&destination, &svg)?;
            let summary = summarize_picture(&parsed, &records);
            match output {
                OutputFormat::Json => print_json(&json!({
                    "output": destination,
                    "bytes": svg.len(),
                    "dtx": dtx_path,
                    "gallery": gallery,
                    "summary": summary,
                }))?,
                OutputFormat::Text => {
                    println!(
                        "{}",
                        output_format_message(destination.as_path(), svg.len())
                    );
                    println!(
                        "{}x{}, {} objects, {} dynamic links, {} objects with events, {} special widgets ({} without a .dtx record)",
                        summary.width,
                        summary.height,
                        summary.objects,
                        summary.dynamic_links,
                        summary.objects_with_events,
                        summary.special_widgets,
                        summary.special_widgets_without_dtx_record,
                    );
                    if dtx_path.is_none() {
                        println!(
                            "no .dtx found: buttons and value boxes are drawn as placeholders"
                        );
                    }
                }
            }
            Ok(())
        }
    }
}
