//! `snet events`: offline, read-only access to the operator-station event logs.

use crate::args::{EventKind, SnetEventsArgs, SnetEventsCommand};
use crate::command::export_serializable;
use crate::history::{local, parse_time};
use crate::output::{print_json, print_text_table, OutputFormat};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::json;
use snet_protocol::events::{
    node_label, EventFile, EventNames, OpEvent, SysEvent, SysEventId, OP_RECORD, SYS_RECORD,
};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

/// Before this the controller clock was counting seconds since power-on (2001-09-09).
const SYNCED_SINCE: i64 = 1_000_000_000;

pub fn manage_events(args: SnetEventsArgs, output: OutputFormat) -> Result<()> {
    match args.command {
        SnetEventsCommand::Info { project } => info(&project, output),
        SnetEventsCommand::Query {
            project,
            kind,
            from,
            to,
            grep,
            system_dir,
            export,
            limit,
        } => {
            let from = from.as_deref().map(parse_time).transpose()?;
            let to = to.as_deref().map(parse_time).transpose()?;
            if let (Some(from), Some(to)) = (from, to) {
                if from > to {
                    bail!("--from is after --to");
                }
            }
            let names = system_dir
                .as_deref()
                .map(EventNames::load)
                .transpose()
                .context("loading event names from --system-dir")?;
            let filter = Filter {
                from,
                to,
                grep: grep.map(|g| g.to_lowercase()),
            };
            query(
                &project,
                kind,
                &filter,
                names.as_ref(),
                export.as_deref(),
                limit,
                output,
            )
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogKind {
    Op,
    Sys,
}

impl LogKind {
    fn prefix(self) -> &'static str {
        match self {
            LogKind::Op => "OP_",
            LogKind::Sys => "SY_",
        }
    }

    fn record_size(self) -> usize {
        match self {
            LogKind::Op => OP_RECORD,
            LogKind::Sys => SYS_RECORD,
        }
    }

    fn name(self) -> &'static str {
        match self {
            LogKind::Op => "op",
            LogKind::Sys => "sys",
        }
    }
}

/// `Event/<dir>/OP_<n>.dat` / `SY_<n>.dat`, sorted by file number.
fn locate(project: &Path, kind: LogKind) -> Result<Vec<PathBuf>> {
    let root = project.join("Event");
    if !root.is_dir() {
        bail!("{} has no Event folder", project.display());
    }
    let mut files = Vec::new();
    for dir in fs::read_dir(&root).with_context(|| format!("reading {}", root.display()))? {
        let dir = dir?.path();
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let number = name
                .strip_prefix(kind.prefix())
                .and_then(|rest| rest.strip_suffix(".dat"))
                .and_then(|n| n.parse::<u32>().ok());
            if let Some(number) = number {
                files.push((number, path));
            }
        }
    }
    files.sort();
    Ok(files.into_iter().map(|(_, path)| path).collect())
}

/// The vendor keeps the live files open with read/write sharing; std opens with full sharing.
fn read(path: &Path, kind: LogKind) -> Result<EventFile> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    EventFile::parse(bytes, kind.record_size()).with_context(|| path.display().to_string())
}

#[derive(Serialize)]
struct FileSummary {
    kind: &'static str,
    path: PathBuf,
    version: u32,
    records: usize,
    duplicates: usize,
    blocks: usize,
    first: String,
    last: String,
    first_unix: i64,
    last_unix: i64,
    unsynced_records: usize,
}

fn info(project: &Path, output: OutputFormat) -> Result<()> {
    let mut files = Vec::new();
    for kind in [LogKind::Op, LogKind::Sys] {
        for path in locate(project, kind)? {
            let file = read(&path, kind)?;
            let (mut duplicates, mut unsynced) = (0, 0);
            if kind == LogKind::Sys {
                let mut seen = HashSet::new();
                for record in file.records() {
                    let event = SysEvent::parse(record)?;
                    unsynced += usize::from(event.time < SYNCED_SINCE);
                    duplicates += usize::from(!seen.insert(event));
                }
            } else {
                for record in file.records() {
                    unsynced += usize::from(OpEvent::parse(record)?.time < SYNCED_SINCE);
                }
            }
            files.push(FileSummary {
                kind: kind.name(),
                path: path.strip_prefix(project).unwrap_or(&path).to_path_buf(),
                version: file.version,
                records: file.len(),
                duplicates,
                blocks: file.blocks.len(),
                first: local(file.first),
                last: local(file.last),
                first_unix: file.first,
                last_unix: file.last,
                unsynced_records: unsynced,
            });
        }
    }
    match output {
        OutputFormat::Json => print_json(&files)?,
        OutputFormat::Text => {
            print_text_table(
                &["kind", "file", "records", "from", "to", "notes"],
                files.iter().map(|f| {
                    let mut notes = Vec::new();
                    if f.duplicates > 0 {
                        notes.push(format!("{} exact repeats", f.duplicates));
                    }
                    if f.unsynced_records > 0 {
                        notes.push(format!("{} with unsynced clock (1970)", f.unsynced_records));
                    }
                    vec![
                        f.kind.to_owned(),
                        f.path.display().to_string(),
                        f.records.to_string(),
                        f.first.clone(),
                        f.last.clone(),
                        notes.join("; "),
                    ]
                }),
            );
        }
    }
    Ok(())
}

struct Filter {
    from: Option<i64>,
    to: Option<i64>,
    grep: Option<String>,
}

impl Filter {
    fn keeps(&self, row: &EventRow) -> bool {
        self.from.is_none_or(|from| row.unix >= from)
            && self.to.is_none_or(|to| row.unix <= to)
            && self.grep.as_ref().is_none_or(|grep| {
                row.event.to_lowercase().contains(grep) || row.text.to_lowercase().contains(grep)
            })
    }
}

#[derive(Serialize)]
struct EventRow {
    /// Local time with milliseconds.
    time: String,
    unix: i64,
    millis: u32,
    kind: &'static str,
    /// SNet node `net.host` (operator station `3.239`, controller `0.4`).
    node: String,
    /// OP: `module.object.operation`; SY: event ID.
    code: String,
    /// OP: 模块/对象/操作; SY: the controller event text (both need `--system-dir`).
    event: String,
    user: Option<u8>,
    /// OP: point index / user number the operation targets.
    target: Option<i32>,
    /// OP: the logged message; SY: empty.
    text: String,
    /// SY `+0x10` (raw).
    source: Option<String>,
    /// Time is controller uptime, not wall-clock (controller not time-synced yet).
    clock_unsynced: bool,
}

fn op_row(event: OpEvent, names: Option<&EventNames>) -> EventRow {
    EventRow {
        time: format!("{}.{:03}", local(event.time), event.millis),
        unix: event.time,
        millis: u32::from(event.millis),
        kind: "op",
        node: event
            .node
            .map(|(net, host)| node_label(net, host))
            .unwrap_or_default(),
        code: format!("{}.{}.{}", event.module, event.object, event.operation),
        event: names
            .map(|n| n.operation(&event))
            .unwrap_or_else(|| format!("{}/{}/{}", event.module, event.object, event.operation)),
        user: Some(event.user),
        target: (event.target != -1).then_some(event.target),
        clock_unsynced: event.time < SYNCED_SINCE,
        text: event.text,
        source: None,
    }
}

fn sys_row(event: &SysEvent, names: Option<&EventNames>) -> EventRow {
    let id = SysEventId::decode(event.id);
    let name = id.and_then(|id| names.and_then(|n| n.system(&id)));
    EventRow {
        time: format!("{}.{:03}", local(event.time), event.nanos / 1_000_000),
        unix: event.time,
        millis: event.nanos / 1_000_000,
        kind: "sys",
        node: format!("{}.{}", event.net, event.host),
        code: format!("0x{:08X}", event.id),
        event: name
            .or_else(|| id.map(|id| id.codes()))
            .unwrap_or_else(|| "(unknown id)".into()),
        user: None,
        target: None,
        text: String::new(),
        source: Some(format!("0x{:08X}", event.source)),
        clock_unsynced: event.time < SYNCED_SINCE,
    }
}

fn query(
    project: &Path,
    kind: EventKind,
    filter: &Filter,
    names: Option<&EventNames>,
    export: Option<&Path>,
    limit: usize,
    output: OutputFormat,
) -> Result<()> {
    let mut rows = Vec::new();
    let mut repeats = 0;
    if matches!(kind, EventKind::Op | EventKind::All) {
        for path in locate(project, LogKind::Op)? {
            let file = read(&path, LogKind::Op)?;
            for record in file.records() {
                rows.push(op_row(OpEvent::parse(record)?, names));
            }
        }
    }
    if matches!(kind, EventKind::Sys | EventKind::All) {
        // Controllers re-send their event buffer after a reconnect; the log then holds the
        // same 28 bytes again. Keep the first copy.
        let mut seen = HashSet::new();
        for path in locate(project, LogKind::Sys)? {
            let file = read(&path, LogKind::Sys)?;
            for record in file.records() {
                let event = SysEvent::parse(record)?;
                if seen.contains(&event) {
                    repeats += 1;
                    continue;
                }
                rows.push(sys_row(&event, names));
                seen.insert(event);
            }
        }
    }
    rows.retain(|row| filter.keeps(row));
    rows.sort_by_key(|row| (row.unix, row.millis));
    if repeats > 0 {
        eprintln!("note: skipped {repeats} repeated system-event records (same bytes re-sent)");
    }
    if names.is_none() {
        eprintln!("note: no --system-dir, event names shown as codes");
    }
    if let Some(path) = export {
        export_serializable(path, &rows)?;
        match output {
            OutputFormat::Json => print_json(&json!({"exported": rows.len(), "path": path}))?,
            OutputFormat::Text => println!("exported {} rows to {}", rows.len(), path.display()),
        }
        return Ok(());
    }
    match output {
        OutputFormat::Json => print_json(&rows)?,
        OutputFormat::Text => {
            let skip = rows.len().saturating_sub(limit);
            print_text_table(
                &["time", "kind", "node", "event", "user", "text"],
                rows.iter().skip(skip).map(|r| {
                    vec![
                        if r.clock_unsynced {
                            format!("{} (uptime)", r.time)
                        } else {
                            r.time.clone()
                        },
                        r.kind.to_owned(),
                        r.node.clone(),
                        r.event.clone(),
                        r.user.map(|u| u.to_string()).unwrap_or_default(),
                        r.text.clone(),
                    ]
                }),
            );
            if skip > 0 {
                println!(
                    "showing the last {limit} of {} rows; raise --limit, narrow --from/--to or use --export",
                    rows.len()
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_matches_time_and_text() {
        let row = EventRow {
            time: String::new(),
            unix: 100,
            millis: 0,
            kind: "op",
            node: String::new(),
            code: String::new(),
            event: "工程管理器/用户/用户登录".into(),
            user: Some(1),
            target: Some(1),
            text: "用户[Administrator]登录".into(),
            source: None,
            clock_unsynced: true,
        };
        let filter = |from, to, grep: Option<&str>| Filter {
            from,
            to,
            grep: grep.map(str::to_lowercase),
        };
        assert!(filter(Some(100), Some(100), Some("ADMIN")).keeps(&row));
        assert!(filter(None, None, Some("登录")).keeps(&row));
        assert!(!filter(Some(101), None, None).keeps(&row));
        assert!(!filter(None, None, Some("画面")).keeps(&row));
    }
}
