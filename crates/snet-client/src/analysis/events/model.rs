//! The rules of the events page: the merged timeline of vendor events and
//! audit records, the kind filter, the text search, the cells of a row, and the CSV text.

use crate::model::{AuditRecord, EventRecord};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};

/// Rows the page asks for from each source, the choices of the limit button.
pub const LIMIT_CHOICES: [usize; 3] = [1000, 5000, 20000];
/// The audit log serves at most this many rows per request.
pub const AUDIT_LIMIT: i64 = 1000;

/// The time-range presets of the toolbar. Each one ends at "now".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Span {
    H1,
    H8,
    H24,
    D7,
    D30,
}

impl Span {
    pub const ALL: [Span; 5] = [Span::H1, Span::H8, Span::H24, Span::D7, Span::D30];

    pub fn seconds(self) -> f64 {
        match self {
            Self::H1 => 3600.0,
            Self::H8 => 8.0 * 3600.0,
            Self::H24 => 24.0 * 3600.0,
            Self::D7 => 7.0 * 86_400.0,
            Self::D30 => 30.0 * 86_400.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::H1 => "1 小时",
            Self::H8 => "8 小时",
            Self::H24 => "24 小时",
            Self::D7 => "7 天",
            Self::D30 => "30 天",
        }
    }
}

/// Which rows the timeline shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    All,
    Op,
    Sys,
    Audit,
}

impl KindFilter {
    pub const ALL: [KindFilter; 4] = [
        KindFilter::All,
        KindFilter::Op,
        KindFilter::Sys,
        KindFilter::Audit,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Op => "厂商操作",
            Self::Sys => "厂商系统",
            Self::Audit => "审计",
        }
    }

    pub fn matches(self, entry: &Entry) -> bool {
        match (self, entry) {
            (Self::All, _) => true,
            (Self::Op, Entry::Vendor(record)) => record.kind == "op",
            (Self::Sys, Entry::Vendor(record)) => record.kind == "sys",
            (Self::Audit, Entry::Audit(_)) => true,
            _ => false,
        }
    }
}

/// One row of the timeline: a vendor event or an audit record.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Vendor(EventRecord),
    Audit(AuditRecord),
}

/// The text of a row's cells, in the order the table shows them.
#[derive(Debug, Clone, PartialEq)]
pub struct Cells {
    pub time: String,
    pub kind: &'static str,
    pub source: String,
    pub event: String,
    pub user: String,
    pub content: String,
}

impl Entry {
    /// Milliseconds since the Unix epoch, for sorting. The controller clock of an unsynced
    /// record is its uptime, so such a row sorts by it as the record says.
    pub fn at_ms(&self) -> i64 {
        match self {
            Self::Vendor(record) => record.unix * 1000 + i64::from(record.millis),
            Self::Audit(record) => record.at.timestamp_millis(),
        }
    }

    pub fn is_audit(&self) -> bool {
        matches!(self, Self::Audit(_))
    }

    pub fn clock_unsynced(&self) -> bool {
        matches!(self, Self::Vendor(record) if record.clock_unsynced)
    }

    pub fn cells(&self) -> Cells {
        match self {
            Self::Vendor(record) => {
                let kind = if record.kind == "op" {
                    "操作"
                } else {
                    "系统"
                };
                let event = if record.event.trim().is_empty() {
                    record.code.clone()
                } else {
                    record.event.clone()
                };
                let content = if record.kind == "op" {
                    let target = record
                        .target
                        .map(|target| format!("对象 {target}　"))
                        .unwrap_or_default();
                    format!("{target}{}", record.text)
                } else {
                    format!("代码 {}", record.code)
                };
                Cells {
                    time: format_millis(self.at_ms()),
                    kind,
                    source: record.node.clone(),
                    event,
                    user: record
                        .user
                        .map(|user| format!("用户 {user}"))
                        .unwrap_or_default(),
                    content,
                }
            }
            Self::Audit(record) => {
                let mut content = record.target.clone().unwrap_or_default();
                if !record.result.is_empty() {
                    if !content.is_empty() {
                        content.push('　');
                    }
                    content.push_str(&record.result);
                }
                Cells {
                    time: format_millis(self.at_ms()),
                    kind: "审计",
                    source: "本系统".to_owned(),
                    event: record.action.clone(),
                    user: record.user.clone(),
                    content,
                }
            }
        }
    }

    /// Lower-case text the search looks at. Vendor rows are searched by the server.
    pub fn haystack(&self) -> String {
        match self {
            Self::Vendor(record) => format!("{} {} {}", record.event, record.code, record.text),
            Self::Audit(record) => format!(
                "{} {} {} {} {}",
                record.action,
                record.user,
                record.target.clone().unwrap_or_default(),
                record.result,
                record.detail
            ),
        }
        .to_lowercase()
    }
}

/// Both sources in one timeline, newest first.
pub fn merge(vendor: Vec<EventRecord>, audit: Vec<AuditRecord>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = vendor
        .into_iter()
        .map(Entry::Vendor)
        .chain(audit.into_iter().map(Entry::Audit))
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at_ms()));
    entries
}

/// Whether an audit row matches the search (already lower-case). Vendor rows always pass: the
/// server applied the same search to them.
pub fn matches_search(entry: &Entry, needle: &str) -> bool {
    needle.is_empty() || !entry.is_audit() || entry.haystack().contains(needle)
}

/// Local wall-clock text with milliseconds.
pub fn format_millis(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|utc| {
            utc.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S%.3f")
                .to_string()
        })
        .unwrap_or_else(|| "——".to_owned())
}

/// Parse a local time typed by the operator: `2026-01-15 08:00` or with seconds.
pub fn parse_local(text: &str) -> Result<f64, String> {
    let text = text.trim();
    for format in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|local| local.timestamp() as f64)
                .ok_or_else(|| format!("{text} does not exist in local time"));
        }
    }
    Err("时间格式应为 2026-01-15 08:00（可加 :ss）".to_owned())
}

/// CSV text of the given rows (UTF-8 with a byte-order mark, so Excel reads the Chinese header).
pub fn to_csv(rows: &[&Entry]) -> String {
    let mut out = String::from("\u{feff}时间,类别,来源,事件,用户,内容,原始时间\r\n");
    for entry in rows {
        let cells = entry.cells();
        let raw_time = match entry {
            Entry::Vendor(record) => record.time.clone(),
            Entry::Audit(record) => record.at.to_rfc3339(),
        };
        let fields = [
            cells.time,
            cells.kind.to_owned(),
            cells.source,
            cells.event,
            cells.user,
            cells.content,
            raw_time,
        ];
        let line: Vec<String> = fields.iter().map(|field| csv_field(field)).collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

/// Quote a CSV field when it holds a separator, a quote or a line break.
pub fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vendor(kind: &str, unix: i64, millis: u32, text: &str) -> EventRecord {
        EventRecord {
            time: String::from("2026-01-15T00:00:00.000Z"),
            unix,
            millis,
            kind: kind.to_owned(),
            node: "OS01".to_owned(),
            code: "0x1001".to_owned(),
            event: String::new(),
            user: Some(3),
            target: Some(12),
            text: text.to_owned(),
            source: None,
            clock_unsynced: false,
        }
    }

    fn audit(seconds: i64, action: &str, user: &str, result: &str) -> AuditRecord {
        AuditRecord {
            id: seconds,
            at: DateTime::<Utc>::from_timestamp(seconds, 0).expect("valid time"),
            user: user.to_owned(),
            action: action.to_owned(),
            target: Some("TI0101".to_owned()),
            detail: json!({"old": 1, "new": 2}),
            result: result.to_owned(),
        }
    }

    #[test]
    fn timeline_is_newest_first_across_both_sources() {
        let entries = merge(
            vec![vendor("op", 100, 500, "a"), vendor("sys", 300, 0, "b")],
            vec![audit(200, "alarm.ack", "operator1", "ok")],
        );
        let times: Vec<i64> = entries.iter().map(Entry::at_ms).collect();
        assert_eq!(times, vec![300_000, 200_000, 100_500]);
        assert!(entries[1].is_audit());
    }

    #[test]
    fn the_kind_filter_picks_one_source() {
        let entries = merge(
            vec![vendor("op", 100, 0, "a"), vendor("sys", 200, 0, "b")],
            vec![audit(300, "ops.commit", "engineer1", "ok")],
        );
        let count = |kind: KindFilter| entries.iter().filter(|e| kind.matches(e)).count();
        assert_eq!(count(KindFilter::All), 3);
        assert_eq!(count(KindFilter::Op), 1);
        assert_eq!(count(KindFilter::Sys), 1);
        assert_eq!(count(KindFilter::Audit), 1);
    }

    #[test]
    fn audit_rows_are_searched_on_the_client_and_vendor_rows_are_not() {
        let entries = merge(
            vec![vendor("op", 100, 0, "setpoint changed")],
            vec![audit(200, "alarm.ack", "operator1", "ok")],
        );
        let needle = "operator";
        let visible: Vec<&Entry> = entries
            .iter()
            .filter(|entry| matches_search(entry, needle))
            .collect();
        // The vendor row always passes (the server searched it); the audit row matches by user.
        assert_eq!(visible.len(), 2);
        let none: Vec<&Entry> = entries
            .iter()
            .filter(|entry| matches_search(entry, "zzz-no-match"))
            .collect();
        assert_eq!(
            none.len(),
            1,
            "only the vendor row survives a client search"
        );
    }

    #[test]
    fn cells_name_the_source_and_fall_back_to_the_code() {
        let op = Entry::Vendor(vendor("op", 100, 0, "changed"));
        let cells = op.cells();
        assert_eq!(cells.kind, "操作");
        assert_eq!(cells.event, "0x1001", "no event name: the code is shown");
        assert_eq!(cells.user, "用户 3");
        assert!(cells.content.contains("对象 12"));
        assert!(cells.content.ends_with("changed"));
        let audit_cells = Entry::Audit(audit(100, "alarm.ack", "operator1", "ok")).cells();
        assert_eq!(audit_cells.kind, "审计");
        assert_eq!(audit_cells.user, "operator1");
        assert!(audit_cells.content.contains("ok"));
    }

    #[test]
    fn csv_escapes_fields_and_keeps_the_header_first() {
        let entry = Entry::Vendor(vendor("op", 100, 0, "a, \"quoted\" text"));
        let text = to_csv(&[&entry]);
        assert!(text.starts_with('\u{feff}'));
        assert!(text.contains("a, \"\"quoted\"\" text\""), "{text}");
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn local_input_round_trips() {
        let t = parse_local("2026-01-15 08:30").expect("valid");
        assert_eq!(format_millis((t as i64) * 1000).len(), 23);
        assert!(parse_local("12/11").is_err());
    }
}
