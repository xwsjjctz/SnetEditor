//! `GET /events`: the operator station's operation (`Event/*/OP_<n>.dat`) and system
//! (`Event/*/SY_<n>.dat`) event logs, read-only.

use super::params::{parse_time, rfc3339_nanos, Params};
use crate::core::{ApiError, Capability, Principal};
use crate::HmiState;
use axum::{
    extract::{Query, State},
    Json,
};
use serde::Serialize;
use serde_json::{json, Value};
use snet_protocol::events::{
    node_label, EventFile, EventNames, OpEvent, SysEvent, SysEventId, OP_RECORD, SYS_RECORD,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

/// Before this the controller clock was counting seconds since power-on (2001-09-09).
const SYNCED_SINCE: i64 = 1_000_000_000;
const LISTING_TTL: Duration = Duration::from_secs(30);
const DEFAULT_LIMIT: usize = 1000;
const MAX_LIMIT: usize = 20_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LogKind {
    Op,
    Sys,
}

impl LogKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Op => "OP_",
            Self::Sys => "SY_",
        }
    }

    fn record_size(self) -> usize {
        match self {
            Self::Op => OP_RECORD,
            Self::Sys => SYS_RECORD,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Op => "op",
            Self::Sys => "sys",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct EventRow {
    /// RFC 3339 UTC with milliseconds (a controller that was not time-synced yet shows 1970).
    pub time: String,
    pub unix: i64,
    pub millis: u32,
    pub kind: &'static str,
    /// SNet node `net.host` (operator station `3.239`, controller `0.4`).
    pub node: String,
    /// OP: `module.object.operation`; SY: `0x` event ID.
    pub code: String,
    /// Event name (needs `system_dir`; else the numeric code).
    pub event: String,
    pub user: Option<u8>,
    /// OP: point index / user number the operation targets.
    pub target: Option<i32>,
    /// OP: the logged message; SY: empty.
    pub text: String,
    /// SY: raw `+0x10` word.
    pub source: Option<String>,
    /// Time is controller uptime, not wall-clock.
    pub clock_unsynced: bool,
}

fn op_row(event: OpEvent, names: Option<&EventNames>) -> EventRow {
    EventRow {
        time: rfc3339_nanos(event.time, u32::from(event.millis) * 1_000_000, true),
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
    let millis = event.nanos / 1_000_000;
    EventRow {
        time: rfc3339_nanos(event.time, millis * 1_000_000, true),
        unix: event.time,
        millis,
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

/// One parsed log file: rows in write order, plus the raw system records the repeat filter
/// compares.
struct ParsedLog {
    rows: Vec<EventRow>,
    sys_records: Vec<SysEvent>,
}

struct CachedLog {
    len: u64,
    modified: Option<SystemTime>,
    log: Arc<ParsedLog>,
}

struct Listing {
    at: Instant,
    files: Arc<Vec<PathBuf>>,
}

pub(super) struct EventLogs {
    project: Option<PathBuf>,
    names: Option<EventNames>,
    listings: Mutex<HashMap<&'static str, Listing>>,
    parsed: Mutex<HashMap<PathBuf, CachedLog>>,
}

impl EventLogs {
    pub fn new(project: Option<PathBuf>, names: Option<EventNames>) -> Self {
        Self {
            project,
            names,
            listings: Mutex::new(HashMap::new()),
            parsed: Mutex::new(HashMap::new()),
        }
    }

    /// `Event/<dir>/OP_<n>.dat` / `SY_<n>.dat` sorted by `n`; `None` without an `Event` folder.
    fn files(&self, kind: LogKind) -> Result<Option<Arc<Vec<PathBuf>>>, String> {
        let project = self.project.as_ref().ok_or("no engineering project")?;
        if let Some(found) = self
            .listings
            .lock()
            .ok()
            .and_then(|map| map.get(kind.name()).map(|l| (l.at, l.files.clone())))
            .filter(|(at, _)| at.elapsed() < LISTING_TTL)
        {
            return Ok(Some(found.1));
        }
        let root = project.join("Event");
        if !root.is_dir() {
            return Ok(None);
        }
        let mut files = Vec::new();
        let dirs = std::fs::read_dir(&root).map_err(|e| format!("reading Event folder: {e}"))?;
        for dir in dirs.flatten().map(|d| d.path()).filter(|p| p.is_dir()) {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for path in entries.flatten().map(|e| e.path()) {
                let number = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|name| name.strip_prefix(kind.prefix()))
                    .and_then(|rest| rest.strip_suffix(".dat"))
                    .and_then(|n| n.parse::<u32>().ok());
                if let Some(number) = number {
                    files.push((number, path));
                }
            }
        }
        files.sort();
        let files = Arc::new(files.into_iter().map(|(_, p)| p).collect::<Vec<_>>());
        if let Ok(mut map) = self.listings.lock() {
            map.insert(
                kind.name(),
                Listing {
                    at: Instant::now(),
                    files: files.clone(),
                },
            );
        }
        Ok(Some(files))
    }

    /// The vendor keeps live files open with read/write sharing; std opens with full sharing.
    /// A file is re-parsed only when its size or modification time changed.
    fn parsed(&self, path: &Path, kind: LogKind) -> Result<Arc<ParsedLog>, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        let (len, modified) = (meta.len(), meta.modified().ok());
        if let Some(hit) = self
            .parsed
            .lock()
            .ok()
            .and_then(|map| map.get(path).map(|c| (c.len, c.modified, c.log.clone())))
            .filter(|(l, m, _)| *l == len && *m == modified)
        {
            return Ok(hit.2);
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let file = EventFile::parse(bytes, kind.record_size()).map_err(|e| format!("{e:#}"))?;
        let names = self.names.as_ref();
        let mut log = ParsedLog {
            rows: Vec::with_capacity(file.len()),
            sys_records: Vec::new(),
        };
        for record in file.records() {
            match kind {
                LogKind::Op => log.rows.push(op_row(
                    OpEvent::parse(record).map_err(|e| e.to_string())?,
                    names,
                )),
                LogKind::Sys => {
                    let event = SysEvent::parse(record).map_err(|e| e.to_string())?;
                    log.rows.push(sys_row(&event, names));
                    log.sys_records.push(event);
                }
            }
        }
        let log = Arc::new(log);
        if let Ok(mut map) = self.parsed.lock() {
            map.insert(
                path.to_path_buf(),
                CachedLog {
                    len,
                    modified,
                    log: log.clone(),
                },
            );
        }
        Ok(log)
    }

    pub fn has_names(&self) -> bool {
        self.names.is_some()
    }

    pub fn has_project(&self) -> bool {
        self.project.is_some()
    }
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
                row.event.to_lowercase().contains(grep)
                    || row.text.to_lowercase().contains(grep)
                    || row.code.to_lowercase().contains(grep)
            })
    }
}

struct Selection {
    rows: Vec<EventRow>,
    warnings: Vec<String>,
}

/// All matching rows of the requested kinds, oldest first.
fn select(logs: &EventLogs, kinds: &[LogKind], filter: &Filter) -> Result<Selection, ApiError> {
    let mut rows = Vec::new();
    let mut warnings = Vec::new();
    let mut repeats = 0usize;
    for &kind in kinds {
        let files = match logs.files(kind) {
            Ok(Some(files)) => files,
            Ok(None) => {
                warnings.push("the project has no Event folder".into());
                continue;
            }
            Err(message) => return Err(ApiError::not_found(message)),
        };
        // Controllers re-send their event buffer after a reconnect; the log then holds the
        // same 28 bytes again. Keep the first copy.
        let mut seen = HashSet::new();
        for path in files.iter() {
            let log = match logs.parsed(path, kind) {
                Ok(log) => log,
                Err(reason) => {
                    let name = path
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    warnings.push(format!("event file {name} skipped: {reason}"));
                    continue;
                }
            };
            for (at, row) in log.rows.iter().enumerate() {
                if kind == LogKind::Sys && !seen.insert(log.sys_records[at].clone()) {
                    repeats += 1;
                    continue;
                }
                if filter.keeps(row) {
                    rows.push(row.clone());
                }
            }
        }
    }
    rows.sort_by_key(|row| (row.unix, row.millis));
    if repeats > 0 {
        warnings.push(format!(
            "skipped {repeats} repeated system-event records (same bytes re-sent)"
        ));
    }
    if !logs.has_names() {
        warnings.push("no system_dir configured: event names are shown as codes".into());
    }
    Ok(Selection { rows, warnings })
}

pub(super) async fn events(
    State(state): State<HmiState>,
    principal: Principal,
    Query(raw): Query<Vec<(String, String)>>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let params = Params(raw);
    let kinds: &[LogKind] = match params.get("kind").map(str::to_ascii_lowercase).as_deref() {
        None | Some("all") => &[LogKind::Op, LogKind::Sys],
        Some("op") => &[LogKind::Op],
        Some("sys") => &[LogKind::Sys],
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "kind {other:?}: expected op, sys or all"
            )))
        }
    };
    let from = params
        .get("from")
        .map(|v| parse_time("from", v))
        .transpose()?;
    let to = params.get("to").map(|v| parse_time("to", v)).transpose()?;
    if let (Some(from), Some(to)) = (from, to) {
        if from > to {
            return Err(ApiError::bad_request("from is after to"));
        }
    }
    let limit = match params.get("limit") {
        None => DEFAULT_LIMIT,
        Some(text) => text
            .parse::<usize>()
            .ok()
            .filter(|limit| *limit >= 1)
            .ok_or_else(|| ApiError::bad_request("limit must be a positive number"))?
            .min(MAX_LIMIT),
    };
    let filter = Filter {
        from,
        to,
        grep: params.get("grep").map(str::to_lowercase),
    };
    let svc = state.history().clone();
    if !svc.events.has_project() {
        return Err(ApiError::not_found("no engineering project configured"));
    }
    let kinds = kinds.to_vec();
    let Selection { mut rows, warnings } = {
        let svc = svc.clone();
        tokio::task::spawn_blocking(move || select(&svc.events, &kinds, &filter))
            .await
            .map_err(|e| ApiError::internal(format!("event worker failed: {e}")))??
    };
    // Newest rows win when capped; the list stays oldest first.
    let total = rows.len();
    if total > limit {
        rows.drain(..total - limit);
    }
    Ok(Json(json!({
        "events": rows,
        "total": total,
        "limit": limit,
        "truncated": total > limit,
        "warnings": warnings,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(unix: i64, event: &str, text: &str) -> EventRow {
        EventRow {
            time: String::new(),
            unix,
            millis: 0,
            kind: "op",
            node: String::new(),
            code: "0.4.6".into(),
            event: event.into(),
            user: Some(1),
            target: Some(1),
            text: text.into(),
            source: None,
            clock_unsynced: false,
        }
    }

    #[test]
    fn filter_matches_time_and_text() {
        let row = row(100, "模块/用户/用户登录", "用户[Admin]登录");
        let filter = |from, to, grep: Option<&str>| Filter {
            from,
            to,
            grep: grep.map(str::to_lowercase),
        };
        assert!(filter(Some(100), Some(100), Some("ADMIN")).keeps(&row));
        assert!(filter(None, None, Some("登录")).keeps(&row));
        assert!(filter(None, None, Some("0.4.6")).keeps(&row));
        assert!(!filter(Some(101), None, None).keeps(&row));
        assert!(!filter(None, None, Some("画面")).keeps(&row));
    }
}
