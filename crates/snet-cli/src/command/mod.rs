//! Offline SNet commands: capture inspection, project tooling, replay.

use crate::args::{
    LintLevel, SimDelay, SimDot, SimFbOrder, SimOrder, SnetApuArgs, SnetApuCommand, SnetArgs,
    SnetCommand, SnetPicArgs, SnetPicCommand, SnetProjectArgs, SnetProjectCommand, SnetWebArgs,
};
use crate::output::{print_json, print_text_details, print_text_table, OutputFormat};
use anyhow::Result;
use serde::Serialize;
use serde_json::json;
use snet_apu::{
    inspect_project as inspect_apu_project, ApuOptions, ApuPin, ApuPinDirection, ApuReport,
};
use snet_commissioning::run_snet_power_on_check;
use snet_protocol::{
    build_rdb_datagram, decode_large, decode_project_file, encode_large_with_metadata,
    frame::RDB_TYPE, inspect_project_file, parse_data_frame, parse_io_frame,
    parse_project_directory, parse_rdb_frame, parse_rdb_payload, read_capture, recover_large,
    reencode_project_file, reencode_project_file_resized, write_capture, CaptureRecord,
    DatagramDeduplicator, Error as SnetError, ProjectCatalog, PureRustBlackBox, RdbBlock,
    SnetDataBlock, SnetFrame, SnetHeader,
};
use snet_store as database;
use snet_store::{SnetPointCatalogEntry, SnetPointQuery, SnetPointSnapshot, SnetSnapshotQuery};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

mod apu;
pub(crate) mod diagnostics;
mod picture_analysis;
mod picture_scene;
mod process;
mod project;
mod verify;
mod web;

use apu::manage_apu;
use project::{manage_pic, manage_project};
use web::run_web_console;

pub async fn manage_snet(args: SnetArgs, output: OutputFormat) -> Result<()> {
    let check = verify::CopyCheck::for_command(&args.command);
    dispatch(args, output).await?;
    if let Some(check) = check {
        check.run(output)?;
    }
    Ok(())
}

async fn dispatch(args: SnetArgs, output: OutputFormat) -> Result<()> {
    match args.command {
        SnetCommand::Process(cmd) => process::run(cmd, output),
        SnetCommand::Version { json } => diagnostics::version(json, output),
        SnetCommand::Pid(crate::args::PidCommand::Analyze { window, tag }) => {
            let opts = diagnostics::window(&window)?;
            diagnostics::emit(
                diagnostics::load(&window.source)?.pid(&window.source.project, &tag, &opts),
                output,
            )
        }
        SnetCommand::Motor(crate::args::MotorCommand::Diagnose {
            window,
            tag,
            capture,
        }) => {
            let opts = diagnostics::window(&window)?;
            diagnostics::emit(
                diagnostics::load(&window.source)?.motor(
                    &window.source.project,
                    &tag,
                    &opts,
                    capture.as_deref(),
                ),
                output,
            )
        }
        SnetCommand::Capture(crate::args::CaptureCommand::Summary { file }) => {
            diagnostics::emit(snet_engineering::observations::summary(&file), output)
        }
        SnetCommand::Trace { source, tag } => diagnostics::emit(
            diagnostics::load(&source)?.trace(&tag, source.station),
            output,
        ),
        SnetCommand::Web(args) => run_web_console(args).await,
        SnetCommand::CheckChannel(args) => {
            let options = crate::check_channel::CheckChannelOptions {
                module: args.module.unwrap_or(0),
                channel: args.channel.unwrap_or(0),
                point: args.point,
                range_low: args.range_low,
                range_high: args.range_high,
                from_capture: args.from_capture.clone(),
                interface_address: args.interface_address,
                bind_address: args.bind_address,
                duration_seconds: args.duration_seconds,
                capture_out: args.capture.clone(),
                tolerance_percent: args.tolerance_percent,
                invert: args.invert,
                project: args.project.clone(),
                range_source: String::new(),
                point_tag: None,
                raw_passthrough: false,
                module_filter: args.module,
            };
            if options.from_capture.is_none() {
                eprintln!(
                    "receiving SNet datagrams for {} seconds …",
                    args.duration_seconds
                );
            }
            if args.all {
                let reports = crate::check_channel::check_all(&options)?;
                match output {
                    OutputFormat::Json => print_json(&reports)?,
                    OutputFormat::Text => {
                        print!("{}", crate::check_channel::render_table(&reports))
                    }
                }
                return Ok(());
            }
            let report = crate::check_channel::check_channel(&options)?;
            match output {
                OutputFormat::Json => print_json(&report)?,
                OutputFormat::Text => print!("{}", crate::check_channel::render(&report)),
            }
            Ok(())
        }
        SnetCommand::Check { check, json } => {
            let live = check.input.is_none();
            if live {
                eprintln!(
                    "receiving SNet datagrams for {} seconds; no project database will be opened",
                    check.duration_seconds
                );
            }
            let report = run_snet_power_on_check(&check).await?;
            let passed = report.verdict.passed();
            let output = if json { OutputFormat::Json } else { output };
            match output {
                OutputFormat::Json => print_json(&report)?,
                OutputFormat::Text => {
                    print!("{}", snet_protocol::render_commissioning_report(&report));
                }
            }
            if !passed {
                anyhow::bail!(
                    "SNet power-on verification failed; preserve the report and capture for review"
                );
            }
            Ok(())
        }
        SnetCommand::Inspect { file } => inspect(&fs::read(&file)?, output),
        SnetCommand::Scan {
            interfaces,
            groups,
            bind,
            duration_seconds,
            interval_millis,
        } => scan_ports(interfaces, groups, bind, duration_seconds, interval_millis).await,
        SnetCommand::Doctor(args) => crate::doctor::run(args).await,
        SnetCommand::Rdb { file } => {
            let bytes = fs::read(&file)?;
            let frame = SnetFrame::parse(&bytes)?;
            let block = parse_rdb_frame(&frame, Some(&PureRustBlackBox))?;
            print_rdb(&block, output)
        }
        SnetCommand::Io { file } => {
            let bytes = fs::read(file)?;
            let frame = SnetFrame::parse(&bytes)?;
            let block = parse_io_frame(&frame, Some(&PureRustBlackBox))?
                .ok_or_else(|| anyhow::anyhow!("not a supported physical I/O scan envelope"))?;
            print_json(&block)
        }
        SnetCommand::IoSnapshot {
            connector_id,
            station,
            module_index,
            channel,
            fresh_only,
            modules,
            limit,
            export,
        } => {
            let pool = database::connect().await?;
            database::migrate(&pool).await?;
            let query = database::SnetIoQuery {
                connector_id,
                station,
                module_index,
                channel,
                fresh_only,
                limit,
            };
            let rows = if modules {
                serde_json::to_value(database::list_snet_io_modules(&pool, &query).await?)?
            } else {
                serde_json::to_value(database::list_snet_io_snapshots(&pool, &query).await?)?
            };
            if let Some(path) = export {
                fs::write(path, serde_json::to_vec_pretty(&rows)?)?;
            }
            pool.close().await;
            print_json(&rows)
        }
        SnetCommand::RdbPayload {
            station,
            subtype1,
            subtype2,
            file,
        } => {
            let payload = fs::read(&file)?;
            let header = synthetic_rdb_header(
                parse_byte(&station)?,
                parse_byte(&subtype1)?,
                parse_byte(&subtype2)?,
                payload.len(),
            );
            print_rdb(&parse_rdb_payload(&header, &payload)?, output)
        }
        SnetCommand::BlackboxDecode {
            input,
            destination: output_path,
        } => {
            let plaintext = decode_large(&fs::read(&input)?)?;
            fs::write(&output_path, &plaintext)?;
            match output {
                OutputFormat::Json => print_json(&json!({
                    "output": output_path,
                    "bytes": plaintext.len(),
                }))?,
                OutputFormat::Text => println!(
                    "{}",
                    output_format_message(output_path.as_path(), plaintext.len())
                ),
            }
            Ok(())
        }
        SnetCommand::BlackboxInfo { file } => {
            let recovered = recover_large(&fs::read(&file)?)?;
            let value = json!({
                "algorithm": format!("{:?}", recovered.algorithm),
                "metadata_offset": recovered.metadata_offset,
                "ciphertext_bytes": recovered.ciphertext.len(),
                "metadata_hex": recovered.metadata.iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(" "),
            });
            match output {
                OutputFormat::Json => print_json(&value),
                OutputFormat::Text => {
                    print_text_details([
                        ("ALGORITHM", value["algorithm"].as_str().unwrap().to_owned()),
                        ("METADATA OFFSET", recovered.metadata_offset.to_string()),
                        ("CIPHERTEXT BYTES", recovered.ciphertext.len().to_string()),
                        (
                            "METADATA",
                            value["metadata_hex"].as_str().unwrap().to_owned(),
                        ),
                    ]);
                    Ok(())
                }
            }
        }
        SnetCommand::BlackboxReencode {
            plaintext,
            vendor_wrapped,
            destination: output_path,
        } => {
            let recovered = recover_large(&fs::read(&vendor_wrapped)?)?;
            let encoded = encode_large_with_metadata(
                &fs::read(&plaintext)?,
                recovered.algorithm,
                recovered.metadata,
            )?;
            fs::write(&output_path, &encoded)?;
            match output {
                OutputFormat::Json => print_json(&json!({
                    "output": output_path,
                    "bytes": encoded.len(),
                })),
                OutputFormat::Text => {
                    println!("{}", output_format_message(&output_path, encoded.len()));
                    Ok(())
                }
            }
        }
        SnetCommand::ProjectFileDecode {
            input,
            destination: output_path,
        } => {
            let plaintext = decode_project_file(&fs::read(&input)?)?;
            fs::write(&output_path, &plaintext)?;
            match output {
                OutputFormat::Json => print_json(&json!({
                    "output": output_path,
                    "bytes": plaintext.len(),
                }))?,
                OutputFormat::Text => println!(
                    "{}",
                    output_format_message(output_path.as_path(), plaintext.len())
                ),
            }
            Ok(())
        }
        SnetCommand::ProjectFileEncode {
            template,
            plaintext,
            destination,
            allow_resize,
        } => {
            // Never silently overwrite the vendor file the template came from.
            if destination == template {
                anyhow::bail!(
                    "destination {} would overwrite the template; write the re-encoded file somewhere else",
                    destination.display()
                );
            }
            let template_bytes = fs::read(&template)?;
            let plaintext_bytes = fs::read(&plaintext)?;
            let encoded = if allow_resize {
                reencode_project_file_resized(&template_bytes, &plaintext_bytes)?
            } else {
                reencode_project_file(&template_bytes, &plaintext_bytes)?
            };
            fs::write(&destination, &encoded)?;
            let info = inspect_project_file(&encoded)?;
            let crc = snet_protocol::crc32::ieee(&encoded);
            match output {
                OutputFormat::Json => print_json(&json!({
                    "output": destination,
                    "bytes": encoded.len(),
                    "plaintext_bytes": info.plaintext_bytes,
                    "crc32": crc,
                }))?,
                OutputFormat::Text => {
                    println!(
                        "{}",
                        output_format_message(destination.as_path(), encoded.len())
                    );
                    println!("plaintext {} bytes, crc32 {crc:08X} (write this to <file>.hash as little-endian)", info.plaintext_bytes);
                }
            }
            Ok(())
        }
        SnetCommand::ProjectFileInfo { file } => {
            let info = inspect_project_file(&fs::read(&file)?)?;
            let header_random_hex = info
                .header_random
                .map(|random| {
                    random
                        .iter()
                        .map(|byte| format!("{byte:02X}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_else(|| "not present in v1".to_owned());
            let value = json!({
                "version": info.version,
                "header_bytes": info.header_bytes,
                "full_blocks": info.full_blocks,
                "tail_wrapped_bytes": info.tail_wrapped_bytes,
                "wrapped_bytes": info.wrapped_bytes,
                "plaintext_bytes": info.plaintext_bytes,
                "header_random_hex": header_random_hex,
            });
            match output {
                OutputFormat::Json => print_json(&value),
                OutputFormat::Text => {
                    print_text_details([
                        ("VERSION", info.version.to_string()),
                        ("HEADER BYTES", info.header_bytes.to_string()),
                        ("FULL BLOCKS", info.full_blocks.to_string()),
                        ("TAIL WRAPPED BYTES", info.tail_wrapped_bytes.to_string()),
                        ("WRAPPED BYTES", info.wrapped_bytes.to_string()),
                        ("PLAINTEXT BYTES", info.plaintext_bytes.to_string()),
                        (
                            "HEADER RANDOM",
                            value["header_random_hex"].as_str().unwrap().to_owned(),
                        ),
                    ]);
                    Ok(())
                }
            }
        }
        SnetCommand::Project(args) => manage_project(args, output).await,
        SnetCommand::Apu(args) => manage_apu(args, output),
        SnetCommand::Pic(args) => manage_pic(args, output),
        SnetCommand::History(args) => crate::history::manage_history(args, output),
        SnetCommand::Events(args) => crate::events::manage_events(args, output),
        SnetCommand::Snapshot {
            connector_id,
            station,
            packed_index,
            tag,
            fresh_only,
            limit,
            export,
        } => {
            let query = SnetSnapshotQuery {
                connector_id,
                station: station.as_deref().map(parse_byte).transpose()?,
                packed_index: packed_index.as_deref().map(parse_u16).transpose()?,
                tag,
                fresh_only,
                limit,
            };
            let pool = database::connect().await?;
            database::migrate(&pool).await?;
            let snapshots = database::list_snet_snapshots(&pool, &query).await?;
            pool.close().await;
            if let Some(path) = export.as_deref() {
                export_serializable(path, &snapshots)?;
            }
            match output {
                OutputFormat::Json => print_json(&snapshots),
                OutputFormat::Text => {
                    print_snapshots(&snapshots);
                    if let Some(path) = export {
                        println!("exported {} rows to {}", snapshots.len(), path.display());
                    }
                    Ok(())
                }
            }
        }
        SnetCommand::Simulate {
            destination: output_path,
            station,
            packed_index,
            value,
            raw_value,
            alarm,
            quality,
            duplicate_ab,
        } => {
            let raw_value = match (value, raw_value.as_deref()) {
                (Some(value), None) => value.to_bits(),
                (None, Some(raw)) => parse_u32(raw)?,
                _ => anyhow::bail!("exactly one of value or raw-value is required"),
            };
            simulate_capture(SimulateCaptureOptions {
                path: &output_path,
                station: parse_byte(&station)?,
                packed_index: parse_u16(&packed_index)?,
                raw_value,
                alarm: parse_u16(&alarm)?,
                quality: parse_u16(&quality)?,
                duplicate_ab,
                output,
            })
        }
        SnetCommand::Replay {
            input,
            connector_id,
            persist,
            ab_dedup_window_milliseconds,
            stale_after_seconds,
            history_interval_seconds,
        } => {
            replay_capture(
                &input,
                &connector_id,
                persist,
                ab_dedup_window_milliseconds,
                stale_after_seconds,
                history_interval_seconds,
                output,
            )
            .await
        }
    }
}

struct SimulateCaptureOptions<'a> {
    path: &'a Path,
    station: u8,
    packed_index: u16,
    raw_value: u32,
    alarm: u16,
    quality: u16,
    duplicate_ab: bool,
    output: OutputFormat,
}

fn simulate_capture(options: SimulateCaptureOptions<'_>) -> Result<()> {
    let SimulateCaptureOptions {
        path,
        station,
        packed_index,
        raw_value,
        alarm,
        quality,
        duplicate_ab,
        output,
    } = options;
    let mut current_payload = vec![0u8; snet_protocol::rdb::RDB_BLOCK_LEN];
    let current_offset = usize::from(packed_index & 0x00FF) * 4;
    current_payload[current_offset..current_offset + 4].copy_from_slice(&raw_value.to_le_bytes());
    let current = build_rdb_datagram(
        RDB_TYPE,
        snet_protocol::rdb::SUBTYPE_CURRENT_VALUE,
        (packed_index >> 8) as u8,
        station,
        &current_payload,
    );

    let status_datagram = |subtype: u8, raw: u16| {
        let mut payload = vec![0u8; snet_protocol::rdb::RDB_BLOCK_LEN];
        let offset = usize::from(packed_index & 0x01FF) * 2;
        payload[offset..offset + 2].copy_from_slice(&raw.to_le_bytes());
        build_rdb_datagram(
            RDB_TYPE,
            subtype,
            (packed_index >> 9) as u8,
            station,
            &payload,
        )
    };
    let frames = [
        current,
        status_datagram(snet_protocol::rdb::SUBTYPE_ALARM_STATUS, alarm),
        status_datagram(snet_protocol::rdb::SUBTYPE_QUALITY_STATUS, quality),
    ];
    let start = chrono::Utc::now().timestamp_millis();
    let primary: std::net::SocketAddrV4 = "192.0.2.10:46286".parse()?;
    let secondary: std::net::SocketAddrV4 = "192.0.2.11:46286".parse()?;
    let mut records = Vec::with_capacity(if duplicate_ab { 6 } else { 3 });
    for (index, datagram) in frames.into_iter().enumerate() {
        let observed_millis = start + (index as i64 * 100);
        records.push(CaptureRecord {
            observed_millis,
            sender: primary,
            datagram: datagram.clone(),
        });
        if duplicate_ab {
            records.push(CaptureRecord {
                observed_millis: observed_millis + 10,
                sender: secondary,
                datagram,
            });
        }
    }
    write_capture(path, &records)?;
    match output {
        OutputFormat::Json => print_json(&json!({
            "output": path,
            "records": records.len(),
            "station": station,
            "packed_index": packed_index,
            "raw_value": raw_value,
            "alarm_raw": alarm,
            "quality_raw": quality,
            "duplicate_ab": duplicate_ab,
            "network_transmission": false,
        })),
        OutputFormat::Text => {
            print_text_details([
                ("OUTPUT", path.display().to_string()),
                ("RECORDS", records.len().to_string()),
                ("POINT", format!("station {station}, 0x{packed_index:04X}")),
                ("NETWORK TRANSMISSION", "false (offline file only)".into()),
            ]);
            Ok(())
        }
    }
}

#[derive(Serialize)]
struct ReplaySummary {
    records: usize,
    accepted: usize,
    duplicates: usize,
    invalid: usize,
    current_blocks: usize,
    status_blocks: usize,
    io_blocks: usize,
    io_channel_observations: usize,
    controller_blocks: usize,
    io_comm_blocks: usize,
    ignored: usize,
    persisted: bool,
}

async fn replay_capture(
    path: &Path,
    connector_id: &str,
    persist: bool,
    ab_dedup_window_milliseconds: u64,
    stale_after_seconds: u32,
    history_interval_seconds: u32,
    output: OutputFormat,
) -> Result<()> {
    if stale_after_seconds == 0 || history_interval_seconds == 0 {
        anyhow::bail!("stale and history intervals must be positive");
    }
    let records = read_capture(path)?;
    let first_millis = records
        .first()
        .map(|record| record.observed_millis)
        .unwrap_or(0);
    let mut dedup = DatagramDeduplicator::new(Duration::from_millis(ab_dedup_window_milliseconds));
    let pool = if persist {
        let pool = database::connect().await?;
        database::migrate(&pool).await?;
        Some(pool)
    } else {
        None
    };
    let mut summary = ReplaySummary {
        records: records.len(),
        accepted: 0,
        duplicates: 0,
        invalid: 0,
        current_blocks: 0,
        status_blocks: 0,
        io_blocks: 0,
        io_channel_observations: 0,
        controller_blocks: 0,
        io_comm_blocks: 0,
        ignored: 0,
        persisted: persist,
    };
    let mut comm = database::SnetIoCommRecorder::default();
    for record in records {
        let relative_millis =
            u64::try_from(record.observed_millis.saturating_sub(first_millis)).unwrap_or_default();
        if !dedup.accept(&record.datagram, relative_millis) {
            summary.duplicates += 1;
            continue;
        }
        let block = match SnetFrame::parse(&record.datagram)
            .and_then(|frame| parse_data_frame(&frame, Some(&PureRustBlackBox)))
        {
            Ok(Some(block)) => block,
            Ok(None) => {
                summary.ignored += 1;
                continue;
            }
            Err(_) => {
                summary.invalid += 1;
                continue;
            }
        };
        summary.accepted += 1;
        match &block {
            SnetDataBlock::Rdb(RdbBlock::Current(_)) => summary.current_blocks += 1,
            SnetDataBlock::Rdb(RdbBlock::Status(_)) => summary.status_blocks += 1,
            SnetDataBlock::Io(io) => {
                summary.io_blocks += 1;
                summary.io_channel_observations +=
                    io.modules.iter().map(|m| m.samples.len()).sum::<usize>();
            }
            SnetDataBlock::Controller(_) => summary.controller_blocks += 1,
            SnetDataBlock::IoComm(_) => summary.io_comm_blocks += 1,
        }
        if let Some(pool) = &pool {
            let received_at =
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(record.observed_millis)
                    .ok_or_else(|| anyhow::anyhow!("capture timestamp is out of range"))?;
            match &block {
                SnetDataBlock::Rdb(block) => {
                    database::persist_snet_block(
                        pool,
                        connector_id,
                        &record.sender.to_string(),
                        received_at,
                        stale_after_seconds,
                        history_interval_seconds,
                        block,
                    )
                    .await?
                }
                SnetDataBlock::Io(block) => {
                    database::persist_snet_io_block(
                        pool,
                        connector_id,
                        &record.sender.to_string(),
                        received_at,
                        stale_after_seconds,
                        history_interval_seconds,
                        block,
                    )
                    .await?
                }
                SnetDataBlock::Controller(status) => {
                    database::persist_snet_controller_status(
                        pool,
                        connector_id,
                        &record.sender.to_string(),
                        received_at,
                        stale_after_seconds,
                        status,
                    )
                    .await?
                }
                SnetDataBlock::IoComm(block) => {
                    let baseline = comm.baseline(connector_id, received_at, block);
                    database::persist_snet_io_comm(
                        pool,
                        connector_id,
                        &record.sender.to_string(),
                        received_at,
                        stale_after_seconds,
                        block,
                        baseline.as_ref(),
                    )
                    .await?
                }
            }
        }
    }
    if let Some(pool) = pool {
        pool.close().await;
    }
    match output {
        OutputFormat::Json => print_json(&summary),
        OutputFormat::Text => {
            print_text_details([
                ("RECORDS", summary.records.to_string()),
                ("ACCEPTED", summary.accepted.to_string()),
                ("A/B DUPLICATES", summary.duplicates.to_string()),
                ("INVALID", summary.invalid.to_string()),
                ("CURRENT BLOCKS", summary.current_blocks.to_string()),
                ("STATUS BLOCKS", summary.status_blocks.to_string()),
                ("I/O SCAN BLOCKS", summary.io_blocks.to_string()),
                (
                    "I/O CHANNEL OBSERVATIONS",
                    summary.io_channel_observations.to_string(),
                ),
                ("CONTROLLER BLOCKS", summary.controller_blocks.to_string()),
                ("I/O COMM BLOCKS", summary.io_comm_blocks.to_string()),
                ("IGNORED", summary.ignored.to_string()),
                ("PERSISTED", summary.persisted.to_string()),
            ]);
            Ok(())
        }
    }
}

fn print_points(points: &[SnetPointCatalogEntry]) {
    print_text_table(
        &[
            "ST", "INDEX", "INFO ID", "TAG", "COMMENT", "UNIT", "RANGE", "TYPE", "I/O",
        ],
        points.iter().map(|point| {
            vec![
                point.station.to_string(),
                format!("0x{:04X}", point.packed_index),
                format!("0x{:08X}", point.info_id),
                point.tag.clone(),
                point.comment.clone().unwrap_or_default(),
                point.unit.clone().unwrap_or_else(|| "-".into()),
                match (point.engineering_low, point.engineering_high) {
                    (Some(low), Some(high)) => format!("{low}..{high}"),
                    _ => "-".into(),
                },
                point.value_type.clone(),
                match (point.module_address, point.channel) {
                    (Some(module), Some(channel)) => format!("{module}/{channel}"),
                    _ => "-".into(),
                },
            ]
        }),
    );
}

fn print_snapshots(snapshots: &[SnetPointSnapshot]) {
    print_text_table(
        &[
            "SOURCE", "ST", "INDEX", "TAG", "VALUE", "AS", "QS", "FRESH", "UPDATED",
        ],
        snapshots.iter().map(|point| {
            vec![
                point.connector_id.clone(),
                point.station.to_string(),
                format!("0x{:04X}", point.packed_index),
                point.tag.clone().unwrap_or_else(|| "-".into()),
                point
                    .value
                    .map(|value| match point.unit.as_deref() {
                        Some(unit) => format!("{value} {unit}"),
                        None => value.to_string(),
                    })
                    .unwrap_or_else(|| {
                        point
                            .raw_value
                            .map(|raw| format!("raw 0x{raw:08X}"))
                            .unwrap_or_else(|| "-".into())
                    }),
                point
                    .alarm_raw
                    .map(|raw| format!("0x{raw:04X}"))
                    .unwrap_or_else(|| "-".into()),
                point
                    .quality_raw
                    .map(|raw| format!("0x{raw:04X}"))
                    .unwrap_or_else(|| "-".into()),
                point.fresh.to_string(),
                point
                    .value_updated_at
                    .clone()
                    .unwrap_or_else(|| point.last_received_at.clone()),
            ]
        }),
    );
}

fn export_points(path: &Path, points: &[SnetPointCatalogEntry]) -> Result<()> {
    export_serializable(path, points)
}

pub(crate) fn export_serializable<T: Serialize>(path: &Path, rows: &[T]) -> Result<()> {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("json") => fs::write(path, serde_json::to_vec_pretty(rows)?)?,
        Some("csv") => {
            let mut file = fs::File::create(path)?;
            // Keep Windows Excel/PowerShell from interpreting Chinese text as
            // the active ANSI code page while retaining standard UTF-8 CSV.
            file.write_all(b"\xEF\xBB\xBF")?;
            let mut writer = csv::Writer::from_writer(file);
            for row in rows {
                writer.serialize(row)?;
            }
            writer.flush()?;
        }
        _ => anyhow::bail!("export path must end in .csv or .json"),
    }
    Ok(())
}

fn inspect(bytes: &[u8], output: OutputFormat) -> Result<()> {
    let frame = SnetFrame::parse(bytes)?;
    let header = frame.header;
    let rdb = if header.message_type() == RDB_TYPE {
        parse_rdb_frame(&frame, Some(&PureRustBlackBox)).ok()
    } else {
        None
    };
    match output {
        OutputFormat::Json => print_json(&json!({
            "valid": true,
            "version": header.version,
            "station": header.station,
            "message_type": header.message_type(),
            "raw_type": header.raw_type,
            "subtype1": header.subtype1,
            "subtype2": header.subtype2,
            "payload_bytes": frame.payload.len(),
            "blackbox_wrapped": header.is_blackbox_wrapped(),
            "crc32": format!("0x{:08X}", frame.crc32),
            "special_project_marker": frame.uses_special_project_marker,
            "project_id": frame.project_id().map(|id| format!("0x{id:016X}")),
            "rdb": rdb.as_ref().map(rdb_json),
        })),
        OutputFormat::Text => {
            print_text_details([
                ("FRAME", "valid".into()),
                ("VERSION", header.version.to_string()),
                ("STATION", header.station.to_string()),
                (
                    "TYPE",
                    format!("{} (raw 0x{:02X})", header.message_type(), header.raw_type),
                ),
                ("SUBTYPE 1", header.subtype1.to_string()),
                (
                    "SUBTYPE 2",
                    format!("{} (0x{:02X})", header.subtype2, header.subtype2),
                ),
                ("PAYLOAD BYTES", frame.payload.len().to_string()),
                ("BLACKBOX", header.is_blackbox_wrapped().to_string()),
                ("CRC32", format!("0x{:08X}", frame.crc32)),
                (
                    "PROJECT",
                    frame
                        .project_id()
                        .map(|id| format!("0x{id:016X}"))
                        .unwrap_or_else(|| "UWin/Tech special marker".into()),
                ),
            ]);
            if let Some(block) = rdb {
                print_rdb(&block, OutputFormat::Text)?;
            }
            Ok(())
        }
    }
}

fn print_rdb(block: &RdbBlock, output: OutputFormat) -> Result<()> {
    match output {
        OutputFormat::Json => print_json(&rdb_json(block)),
        OutputFormat::Text => {
            match block {
                RdbBlock::Current(block) => {
                    print_text_details([
                        ("RDB KIND", "current".into()),
                        ("STATION", block.station.to_string()),
                        ("GROUP", block.group.to_string()),
                        ("CHUNK", block.chunk.to_string()),
                        ("SAMPLES", block.samples.len().to_string()),
                    ]);
                    for sample in block.samples.iter().take(8) {
                        println!(
                            "  index=0x{:04X} raw=0x{:08X} f32={} i32={}",
                            sample.address.packed_index,
                            sample.raw,
                            sample.as_f32(),
                            sample.as_i32()
                        );
                    }
                }
                RdbBlock::Status(block) => {
                    print_text_details([
                        ("RDB KIND", format!("{:?}", block.kind)),
                        ("STATION", block.station.to_string()),
                        ("GROUP", block.group.to_string()),
                        ("CHUNK", block.chunk.to_string()),
                        ("SAMPLES", block.samples.len().to_string()),
                    ]);
                    for sample in block.samples.iter().take(8) {
                        println!(
                            "  index=0x{:04X} raw=0x{:04X}",
                            sample.address.packed_index, sample.raw
                        );
                    }
                }
            }
            Ok(())
        }
    }
}

fn rdb_json(block: &RdbBlock) -> serde_json::Value {
    match block {
        RdbBlock::Current(block) => json!({
            "kind": "current",
            "station": block.station,
            "group": block.group,
            "chunk": block.chunk,
            "sample_count": block.samples.len(),
            "first_samples": block.samples.iter().take(8).map(|sample| json!({
                "packed_index": sample.address.packed_index,
                "raw": sample.raw,
                "f32": sample.as_f32(),
                "i32": sample.as_i32(),
            })).collect::<Vec<_>>(),
        }),
        RdbBlock::Status(block) => json!({
            "kind": format!("{:?}", block.kind).to_lowercase(),
            "station": block.station,
            "group": block.group,
            "chunk": block.chunk,
            "sample_count": block.samples.len(),
            "first_samples": block.samples.iter().take(8).map(|sample| json!({
                "packed_index": sample.address.packed_index,
                "raw": sample.raw,
            })).collect::<Vec<_>>(),
        }),
    }
}

fn synthetic_rdb_header(station: u8, subtype1: u8, subtype2: u8, len: usize) -> SnetHeader {
    SnetHeader {
        project_id_low: 0,
        reserved_04: 0,
        payload_len: len as u32,
        raw_type: RDB_TYPE,
        subtype1,
        subtype2,
        reserved_0f: 0,
        station,
        field_11: 0,
        reserved_15: 0,
        version: 3,
    }
}

fn parse_byte(value: &str) -> Result<u8> {
    let parsed = parse_integer(value, u8::from_str_radix, str::parse);
    parsed.map_err(|_| SnetError::InvalidArgument(format!("{value:?} is not a byte")).into())
}

fn parse_u16(value: &str) -> Result<u16> {
    parse_integer(value, u16::from_str_radix, str::parse)
        .map_err(|_| SnetError::InvalidArgument(format!("{value:?} is not a u16")).into())
}

fn parse_u32(value: &str) -> Result<u32> {
    parse_integer(value, u32::from_str_radix, str::parse)
        .map_err(|_| SnetError::InvalidArgument(format!("{value:?} is not a u32")).into())
}

fn parse_u64(value: &str) -> Result<u64> {
    parse_integer(value, u64::from_str_radix, str::parse)
        .map_err(|_| SnetError::InvalidArgument(format!("{value:?} is not a u64")).into())
}

fn parse_integer<T, E>(
    value: &str,
    from_radix: impl FnOnce(&str, u32) -> std::result::Result<T, E>,
    from_decimal: impl FnOnce(&str) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        from_radix(hex, 16)
    } else {
        from_decimal(value)
    }
}

/// Display a canonicalized Windows path without the `\\?\` verbatim prefix.
fn plain_path(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or(text)
}

fn output_format_message(path: &Path, bytes: usize) -> String {
    format!("wrote {bytes} bytes to {}", path.display())
}

/// `snet scan`: receive-only live view of what the SNet multicast port carries.
///
/// It binds the SNet UDP port, joins the requested groups and prints one line
/// per `(sender, station, type/subtype)` with counters. Nothing is ever sent.
async fn scan_ports(
    interfaces: Vec<std::net::Ipv4Addr>,
    groups: Vec<std::net::Ipv4Addr>,
    bind: String,
    duration_seconds: u64,
    interval_millis: u64,
) -> Result<()> {
    use std::collections::BTreeMap;
    use std::io::IsTerminal;

    const DEFAULT_GROUPS: [&str; 4] = ["225.10.10.0", "225.10.10.1", "225.10.11.0", "225.10.11.1"];
    let groups: Vec<std::net::Ipv4Addr> = if groups.is_empty() {
        DEFAULT_GROUPS
            .iter()
            .map(|group| group.parse().expect("literal multicast group"))
            .collect()
    } else {
        groups
    };
    let interfaces = if interfaces.is_empty() {
        vec![std::net::Ipv4Addr::UNSPECIFIED]
    } else {
        interfaces
    };

    let socket = tokio::net::UdpSocket::bind(&bind).await.map_err(|error| {
        anyhow::anyhow!("cannot bind {bind}: {error}（可能已有 snet web / snet check 占用该端口）")
    })?;
    if interfaces.contains(&std::net::Ipv4Addr::UNSPECIFIED) {
        eprintln!(
            "scan: 未指定 --interface，由系统选择默认接口；多网卡时请显式给出 DCS 网段地址，\n\
             例如 --interface 203.0.113.240"
        );
    }
    for interface in &interfaces {
        for group in &groups {
            socket
                .join_multicast_v4(*group, *interface)
                .map_err(|error| anyhow::anyhow!("cannot join {group} on {interface}: {error}"))?;
        }
    }
    eprintln!(
        "scan: bind {bind}, groups {:?}, interfaces {:?}; 只接收，不发送",
        groups
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
        interfaces
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
    );

    #[derive(Default)]
    struct Row {
        total: u64,
        changes: u64,
        last_len: usize,
        last_payload_crc: u32,
        head: String,
        project: String,
    }

    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    let mut invalid: BTreeMap<String, u64> = BTreeMap::new();
    let mut window_total = 0u64;
    let mut window_invalid = 0u64;
    let started = tokio::time::Instant::now();
    let deadline = (duration_seconds > 0).then(|| started + Duration::from_secs(duration_seconds));
    let interval = Duration::from_millis(interval_millis.max(100));
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await; // consume the immediate first tick
    let clear = std::io::stdout().is_terminal();
    let mut buf = vec![0u8; 70_000];

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if clear {
                    print!("\x1b[2J\x1b[H");
                }
                println!(
                    "== {:>5.1}s  Δ包 {:<5} Δ无效 {:<3}  累计 {:<7} 窗口 {} ms ==",
                    started.elapsed().as_secs_f64(),
                    window_total,
                    window_invalid,
                    rows.values().map(|row| row.total).sum::<u64>(),
                    interval.as_millis()
                );
                println!(
                    "发送方                   (站 T s1 s2)        计数   变化    长度  工程 ID            头 8 字节"
                );
                for (key, row) in &rows {
                    let (sender, rest) = key.split_once('|').unwrap_or((key.as_str(), ""));
                    println!(
                        "{:<22} {:<18} {:>7} {:>5} {:>6}  {:<18} {}",
                        sender, rest, row.total, row.changes, row.last_len, row.project, row.head
                    );
                }
                if !invalid.is_empty() {
                    println!("-- 无法解析的报文 --");
                    for (reason, count) in &invalid {
                        println!("  {count:>5}  {reason}");
                    }
                }
                window_total = 0;
                window_invalid = 0;
                if deadline.map(|deadline| tokio::time::Instant::now() >= deadline).unwrap_or(false) {
                    break;
                }
            }
            received = socket.recv_from(&mut buf) => {
                let (length, from) = received?;
                window_total += 1;
                match SnetFrame::parse(&buf[..length]) {
                    Ok(frame) => {
                        let header = frame.header;
                        let key = format!(
                            "{}|st={} T{} s1={} s2={:02X}",
                            from,
                            header.station,
                            header.message_type(),
                            header.subtype1,
                            header.subtype2
                        );
                        let payload_crc = snet_protocol::crc32::ieee(frame.payload);
                        let head: String = buf[..length.min(8)]
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect();
                        let project = match frame.project_id() {
                            Some(id) => format!("0x{id:016X}"),
                            None => "UWin/Tech".to_string(),
                        };
                        let row = rows.entry(key).or_default();
                        if row.total > 0 && row.last_len == length && row.last_payload_crc != payload_crc {
                            row.changes += 1;
                        }
                        row.total += 1;
                        row.last_len = length;
                        row.last_payload_crc = payload_crc;
                        row.head = head;
                        row.project = project;
                    }
                    Err(error) => {
                        window_invalid += 1;
                        *invalid.entry(error.to_string()).or_default() += 1;
                    }
                }
            }
        }
    }

    println!();
    println!(
        "结束：运行 {:.1}s，共 {} 个合法报文，{} 个无法解析，{} 种 (发送方,站,类型)",
        started.elapsed().as_secs_f64(),
        rows.values().map(|row| row.total).sum::<u64>(),
        invalid.values().sum::<u64>(),
        rows.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn csv_export_has_utf8_bom_and_preserves_chinese_text() {
        let path = std::env::temp_dir().join(format!("snet-points-{}.csv", Uuid::new_v4()));
        let point = SnetPointCatalogEntry {
            project_id: "project".into(),
            project_name: "示例工程".into(),
            station: 2,
            station_name: "CS2".into(),
            packed_index: 7,
            info_id: 0x0120_0007,
            tag: "TAG0303".into(),
            comment: Some("示例回流罐液位".into()),
            unit_id: None,
            unit: None,
            engineering_low: Some(0.0),
            engineering_high: Some(100.0),
            value_type: "float32".into(),
            value_type_code: 0,
            module_address: Some(0),
            channel: Some(7),
            mapping_confidence: "binary_verified".into(),
        };

        export_points(&path, &[point]).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"\xEF\xBB\xBF"));
        assert!(String::from_utf8(bytes).unwrap().contains("示例回流罐液位"));
        fs::remove_file(path).unwrap();
    }
}
