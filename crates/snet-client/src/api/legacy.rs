//! Read-only routes of the v1 console (`/api/snet/*`) that the diagnostics page shows: controller
//! status, I/O modules and channels, the drawing labels, channel history, communication counters,
//! channel activity and the channel-to-point verification. `snet web` serves them next to
//! `/api/v2`, under the same server prefix.
//!
//! * Auth: the console checks one optional read token (`SNET_READ_TOKEN`) as
//!   `Authorization: Bearer`. Pass it as `read_token`; `None` sends no header, which is right on
//!   loopback without a read token. The `/api/v2` session token is a different credential and is
//!   never sent to these routes.
//! * Errors: v1 answers `{"error": "text"}`. They become [`ClientError::Api`] with code
//!   `unauthorized` (401) or `http_error`, so [`ClientError::is_unauthorized`] works for both APIs.
//! * Nothing here writes. There are no write routes in v1.
//!
//! The models mirror the server's JSON. Fields the diagnostics page does not show (raw module
//! bytes, raw records) are left out and ignored when decoding.

use super::query_pairs;
use crate::client::SnetClient;
use crate::error::{ClientError, ClientResult};
use reqwest::{header::ACCEPT, Url};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use std::{sync::OnceLock, time::Duration};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// One HTTP client for all v1 reads: no system proxy (the server is an explicit address), the
/// same timeouts as the `/api/v2` client.
fn http() -> &'static reqwest::Client {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("snet-client/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Reads the v1 console routes of one server. Cheap to create: it keeps the `/api/snet/` root
/// (derived from the client's `/api/v2/` root, so a proxy prefix carries over) and the token.
#[derive(Debug, Clone)]
pub struct ConsoleReader {
    root: Url,
    read_token: Option<String>,
}

impl ConsoleReader {
    /// A reader for the server of `client`. An empty token is the same as none.
    pub fn new(client: &SnetClient, read_token: Option<String>) -> Self {
        let mut root = client.api_url().clone();
        let path = root.path().trim_end_matches('/').to_owned();
        let prefix = path.strip_suffix("/api/v2").unwrap_or(&path).to_owned();
        root.set_path(&format!("{prefix}/api/snet/"));
        Self {
            root,
            read_token: read_token.filter(|token| !token.trim().is_empty()),
        }
    }

    /// Whether this reader sends a read token.
    pub fn has_read_token(&self) -> bool {
        self.read_token.is_some()
    }

    /// `GET /api/snet/controllers`: the latest controller status per station and SNet address.
    pub async fn controllers(
        &self,
        connector_id: Option<&str>,
        station: Option<u8>,
    ) -> ClientResult<Vec<ControllerSnapshot>> {
        self.get(&["controllers"], &station_pairs(connector_id, station))
            .await
    }

    /// `GET /api/snet/io/modules`: one row per I/O module (board, node address, online rule,
    /// freshness). The channel samples are not included; use [`ConsoleReader::io_snapshots`].
    pub async fn io_modules(&self, filter: &IoFilter) -> ClientResult<Vec<IoModuleSnapshot>> {
        self.get(&["io", "modules"], &filter.pairs()).await
    }

    /// `GET /api/snet/io/snapshots`: one row per channel with its electrical values and
    /// diagnostic. Filter by module to get only the rows of one module.
    pub async fn io_snapshots(&self, filter: &IoFilter) -> ClientResult<Vec<IoChannelSnapshot>> {
        self.get(&["io", "snapshots"], &filter.pairs()).await
    }

    /// `GET /api/snet/io/labels`: the drawing labels of every module (board model, signal type,
    /// tag and comment per channel). Static for the life of the server.
    pub async fn io_labels(&self) -> ClientResult<Vec<ModuleLabels>> {
        self.get(&["io", "labels"], &[]).await
    }

    /// `GET /api/snet/io/history`: one channel's recent history, oldest first.
    pub async fn io_history(&self, query: &IoHistoryQuery) -> ClientResult<Vec<IoHistoryPoint>> {
        let mut pairs = vec![
            ("connector_id", query.connector_id.clone()),
            ("station", query.station.to_string()),
            ("module_index", query.module_index.to_string()),
            ("channel", query.channel.to_string()),
        ];
        if let Some(window) = query.window_seconds {
            pairs.push(("window_seconds", window.to_string()));
        }
        if let Some(limit) = query.limit {
            pairs.push(("limit", limit.to_string()));
        }
        self.get(&["io", "history"], &pairs).await
    }

    /// `GET /api/snet/io/activity`: per channel, how often it changed in the last
    /// `window_seconds` (the server keeps one hour).
    pub async fn io_activity(
        &self,
        connector_id: Option<&str>,
        window_seconds: u32,
    ) -> ClientResult<Vec<IoChannelActivity>> {
        let mut pairs = query_pairs(vec![("connector_id", connector_id.map(str::to_owned))]);
        pairs.push(("window_seconds", window_seconds.to_string()));
        self.get(&["io", "activity"], &pairs).await
    }

    /// `GET /api/snet/io/comm`: communication counters per station and module, with the change
    /// over the last window and what it means (answered, no answer, stalled …).
    pub async fn io_comm(
        &self,
        connector_id: Option<&str>,
        station: Option<u8>,
    ) -> ClientResult<Vec<IoCommSnapshot>> {
        self.get(&["io", "comm"], &station_pairs(connector_id, station))
            .await
    }

    /// `GET /api/snet/channels/verify`: each configured channel checked three ways (current,
    /// point value, range conversion). Empty when the server has no project scales.
    pub async fn channel_verify(&self) -> ClientResult<Vec<ChannelVerify>> {
        self.get(&["channels", "verify"], &[]).await
    }

    /// `GET` one v1 route and decode its JSON answer.
    async fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> ClientResult<T> {
        let endpoint = format!("api/snet/{}", segments.join("/"));
        let mut url = self.root.clone();
        if let Ok(mut parts) = url.path_segments_mut() {
            parts.pop_if_empty();
            parts.extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(key, value)| (*key, value.as_str())));
        }
        let mut request = http().get(url).header(ACCEPT, "application/json");
        if let Some(token) = &self.read_token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        if !status.is_success() {
            return Err(api_error(status.as_u16(), &bytes));
        }
        serde_json::from_slice(&bytes).map_err(|error| ClientError::Decode {
            endpoint,
            message: error.to_string(),
        })
    }
}

/// Turn a v1 error answer into a [`ClientError::Api`].
fn api_error(status: u16, bytes: &[u8]) -> ClientError {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let body: Option<Value> = serde_json::from_str(&text).ok();
    let message = body
        .as_ref()
        .and_then(|body| body.get("error"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if text.trim().is_empty() {
                format!("HTTP {status}")
            } else {
                text
            }
        });
    ClientError::Api {
        status,
        code: if status == 401 {
            "unauthorized".to_owned()
        } else {
            "http_error".to_owned()
        },
        message,
        body,
    }
}

fn station_pairs(connector_id: Option<&str>, station: Option<u8>) -> Vec<(&'static str, String)> {
    query_pairs(vec![
        ("connector_id", connector_id.map(str::to_owned)),
        ("station", station.map(|station| station.to_string())),
    ])
}

/// Filter of the per-channel and per-module routes. Unset fields match everything.
#[derive(Debug, Clone, Default)]
pub struct IoFilter {
    pub connector_id: Option<String>,
    pub station: Option<u8>,
    pub module_index: Option<u8>,
    pub channel: Option<u8>,
    /// Only rows whose receiver is still within its stale window.
    pub fresh_only: bool,
    /// Server default 100, server maximum 10 000.
    pub limit: Option<u32>,
}

impl IoFilter {
    fn pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = query_pairs(vec![
            ("connector_id", self.connector_id.clone()),
            ("station", self.station.map(|value| value.to_string())),
            (
                "module_index",
                self.module_index.map(|value| value.to_string()),
            ),
            ("channel", self.channel.map(|value| value.to_string())),
            ("limit", self.limit.map(|value| value.to_string())),
        ]);
        if self.fresh_only {
            pairs.push(("fresh_only", "true".to_owned()));
        }
        pairs
    }
}

/// Query of `GET /api/snet/io/history` for one channel.
#[derive(Debug, Clone)]
pub struct IoHistoryQuery {
    pub connector_id: String,
    pub station: u8,
    pub module_index: u8,
    pub channel: u8,
    /// Server default: the whole retention window (one hour); the server clamps it.
    pub window_seconds: Option<u32>,
    /// Server default 20 000.
    pub limit: Option<u32>,
}

/// Diagnostic of one channel (`diagnostic` in the samples and history rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IoDiagnostic {
    Normal,
    ChannelAbnormal,
    Overflow,
    Underflow,
    Jump,
    #[serde(other)]
    Unknown,
}

/// Kind of a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IoKind {
    Ai,
    Ao,
    Di,
    Do,
    #[serde(other)]
    Unknown,
}

/// State of one module's communication counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IoCommState {
    /// No earlier observation to compare with yet.
    Pending,
    /// Every poll on both paths was answered.
    Normal,
    /// Some polls were answered, some were not.
    Partial,
    /// Polls advanced but nothing was answered.
    NoResponse,
    /// No counter moved inside the window.
    Stalled,
    /// A counter went backwards, e.g. after a controller restart.
    Reset,
    #[serde(other)]
    Unknown,
}

/// Verdict of the channel-to-point check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyVerdict {
    Ok,
    Mismatch,
    Abnormal,
    Missing,
    #[serde(other)]
    Unknown,
}

/// Status of one controller module (`status` of [`ControllerSnapshot`]).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ControllerStatus {
    pub station: u8,
    /// Equal to the sender's SNet address in field captures.
    pub snet_address: u8,
    pub hardware_code: u8,
    /// The two CNET ports.
    pub cnet_ok: [bool; 2],
    /// `0x` followed by 16 hex digits.
    pub project_id: String,
    pub rdb_version: u32,
    pub apu_version: u32,
    pub program_version: u32,
    pub io_version: u32,
    pub run_flags: u8,
    /// True for the main controller of a redundant pair.
    pub main_run: bool,
    /// The controller's own clock, in seconds.
    pub system_time_seconds: Option<u32>,
    pub cpu_usage_percent: u32,
    pub memory_total: u32,
    pub memory_free: u32,
    pub memory_usage_percent: Option<u32>,
    pub cnet_load_raw: [u32; 2],
}

/// One row of `GET /api/snet/controllers`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ControllerSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub status: ControllerStatus,
    pub sender: String,
    pub observed_at: String,
    pub observed_millis: i64,
    pub fresh: bool,
}

/// The module part of a scan (`module` of [`IoModuleSnapshot`]).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IoModuleInfo {
    pub module_index: u8,
    /// Bus address carried by the module. Not a cabinet slot.
    pub node_address: u8,
    pub board_type: u8,
    pub board_name: Option<String>,
    /// The vendor's online rule for a live station.
    pub online: bool,
}

/// One row of `GET /api/snet/io/modules`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IoModuleSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub module: IoModuleInfo,
    pub observed_at: String,
    pub sender: String,
    pub fresh: bool,
}

/// One channel's sample (`sample` of [`IoChannelSnapshot`]).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IoSample {
    pub channel: u8,
    pub kind: IoKind,
    /// Zero for digital channels.
    pub signal_type: u8,
    /// The signal name the scan carries, if any.
    pub signal_name: Option<String>,
    pub raw_value: Option<u32>,
    /// The analog status word (for digital channels a four-bit summary).
    pub status_raw: u16,
    /// Channel-local diagnostic only.
    pub diagnostic: IoDiagnostic,
    /// Conversion kept for diagnosis even when the channel is abnormal.
    pub decoded_value: Option<f64>,
    /// Usable only when the diagnostic is normal.
    pub value: Option<f64>,
    pub unit: Option<String>,
}

/// One row of `GET /api/snet/io/snapshots`: one channel of one module.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IoChannelSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub module_index: u8,
    pub node_address: u8,
    pub board_type: u8,
    pub sample: IoSample,
    pub observed_at: String,
    pub sender: String,
    pub fresh: bool,
}

/// One point of a channel's history (`GET /api/snet/io/history`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IoHistoryPoint {
    pub observed_millis: i64,
    pub raw_value: Option<u32>,
    pub status_raw: u16,
    pub diagnostic: IoDiagnostic,
    pub decoded_value: Option<f64>,
    pub value: Option<f64>,
    /// False for a channel's first observation and for keep-alive rows.
    pub changed: bool,
}

/// One channel's movement in a window (`GET /api/snet/io/activity`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IoChannelActivity {
    pub connector_id: String,
    pub station: u8,
    pub module_index: u8,
    pub channel: u8,
    pub samples: u32,
    pub changes: u32,
    pub raw_min: Option<u32>,
    pub raw_max: Option<u32>,
    pub decoded_min: Option<f64>,
    pub decoded_max: Option<f64>,
    pub last_change_millis: Option<i64>,
}

/// Counters of one module: four values per module (two polls, two replies), the change since the
/// baseline, and its state.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IoCommModule {
    pub module_index: u8,
    pub counters: [u32; 4],
    pub delta: Option<[u32; 4]>,
    pub state: IoCommState,
}

/// One row of `GET /api/snet/io/comm`: one station.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct IoCommSnapshot {
    pub connector_id: String,
    pub station: u8,
    pub sender: String,
    pub observed_at: String,
    pub observed_millis: i64,
    pub fresh: bool,
    /// Span between the baseline and the latest counters, when a baseline exists.
    pub window_millis: Option<i64>,
    pub modules: Vec<IoCommModule>,
}

/// Drawing label of one channel (`channels[n]` of [`ModuleLabels`]). Both empty means not wired.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ChannelLabel {
    #[serde(default)]
    pub tag: Option<String>,
    /// The comment (注释) of the channel.
    #[serde(default)]
    pub name: Option<String>,
}

/// Drawing label of one module (`GET /api/snet/io/labels`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ModuleLabels {
    #[serde(default)]
    pub station: u8,
    pub module: u8,
    /// Board model from the drawing.
    #[serde(default)]
    pub model: Option<String>,
    /// Signal type from the drawing, e.g. a thermocouple or 4-20 mA input.
    #[serde(default)]
    pub signal: Option<String>,
    #[serde(default)]
    pub channels: Vec<ChannelLabel>,
}

/// One row of `GET /api/snet/channels/verify`: a channel checked against its point.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChannelVerify {
    pub station: u8,
    pub module: u8,
    pub channel: u8,
    pub packed_index: u16,
    pub tag: String,
    pub low: f64,
    pub high: f64,
    pub invert: bool,
    /// Channel current in mA, when the scan carried it.
    pub milli_amps: Option<f64>,
    /// The channel diagnostic as the server spells it (lower case, no underscores).
    pub diagnostic: Option<String>,
    /// The point's value, if it has one.
    pub point_value: Option<f64>,
    /// The value the current implies through the range.
    pub expected: Option<f64>,
    pub verdict: VerifyVerdict,
    /// Valve opening in percent, after the direction is applied.
    pub opening_percent: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{OriginalUri, Query, State},
        http::{HeaderMap, StatusCode as AxumStatus},
        response::{IntoResponse, Response},
        routing::get,
        Json, Router,
    };
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    /// Records the last request of the fake console: its query and the bearer header.
    #[derive(Default)]
    struct Seen {
        last_query: Mutex<HashMap<String, String>>,
        last_auth: Mutex<Option<String>>,
        last_path: Mutex<String>,
    }

    /// A synthetic controller row and channel row, shaped like the server's JSON (the
    /// `status.raw`, `sample.raw_record` and `module.raw` fields are left out on purpose).
    fn controller_json() -> Value {
        serde_json::json!([{
            "connector_id": "rx-test",
            "station": 1,
            "status": {
                "station": 1,
                "snet_address": 40,
                "hardware_code": 130,
                "cnet_ok": [true, false],
                "project_id": "0x0123456789ABCDEF",
                "rdb_version": 80,
                "apu_version": 1583,
                "program_version": 7,
                "io_version": 3,
                "run_flags": 64,
                "main_run": true,
                "system_time_seconds": 1234,
                "cpu_usage_percent": 12,
                "memory_total": 16777216,
                "memory_free": 8388608,
                "memory_usage_percent": 50,
                "cnet_load_raw": [10, 20],
                "raw": [0, 1, 2]
            },
            "sender": "192.0.2.10:46286",
            "observed_at": "2026-11-19T00:00:00Z",
            "observed_millis": 1,
            "fresh": true
        }])
    }

    fn channel_json() -> Value {
        serde_json::json!([{
            "connector_id": "rx-test",
            "station": 1,
            "module_index": 3,
            "node_address": 40,
            "board_type": 6,
            "sample": {
                "channel": 2,
                "kind": "ai",
                "signal_type": 46,
                "signal_name": "Pt100",
                "raw_value": 9000,
                "status_raw": 0,
                "diagnostic": "normal",
                "decoded_value": 12.5,
                "value": 12.5,
                "unit": "C",
                "raw_record": [0, 1]
            },
            "observed_at": "2026-11-19T00:00:00Z",
            "sender": "192.0.2.10:46286",
            "fresh": false
        }])
    }

    async fn handler(
        State(seen): State<Arc<Seen>>,
        headers: HeaderMap,
        Query(query): Query<HashMap<String, String>>,
        uri: axum::http::Uri,
        OriginalUri(original): OriginalUri,
    ) -> Response {
        *seen.last_query.lock().unwrap() = query;
        *seen.last_auth.lock().unwrap() = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        // `uri` has the nest prefix removed; the request as sent is `original`.
        *seen.last_path.lock().unwrap() = original.path().to_owned();
        match uri.path() {
            "/api/snet/controllers" => Json(controller_json()).into_response(),
            "/api/snet/io/snapshots" => Json(channel_json()).into_response(),
            "/api/snet/io/labels" => Json(serde_json::json!([{
                "station": 1, "module": 3, "model": "UW5214", "signal": "AI Pt100",
                "channels": [{"tag": "TT0101"}, {"name": "spare comment"}]
            }]))
            .into_response(),
            "/api/snet/io/history" => Json(serde_json::json!([
                {"observed_millis": 5, "raw_value": 9000, "status_raw": 0, "diagnostic": "normal",
                 "decoded_value": 12.5, "value": 12.5, "changed": false},
                {"observed_millis": 9, "raw_value": null, "status_raw": 16, "diagnostic": "channel_abnormal",
                 "decoded_value": null, "value": null, "changed": true}
            ]))
            .into_response(),
            "/api/snet/io/comm" => Json(serde_json::json!([{
                "connector_id": "rx-test", "station": 1, "sender": "192.0.2.10:46286",
                "observed_at": "2026-11-19T00:00:00Z", "observed_millis": 1, "fresh": true,
                "window_millis": 10000,
                "modules": [{"module_index": 3, "counters": [4, 4, 4, 4],
                             "delta": [1, 1, 0, 0], "state": "no_response"}]
            }]))
            .into_response(),
            "/api/snet/channels/verify" => Json(serde_json::json!([{
                "station": 1, "module": 3, "channel": 2, "packed_index": 17,
                "tag": "TT0101", "low": 0.0, "high": 100.0, "invert": false,
                "milli_amps": 12.0, "diagnostic": "normal", "point_value": 50.0,
                "expected": 50.0, "verdict": "ok", "opening_percent": 50.0
            }]))
            .into_response(),
            "/api/snet/io/activity" => Json(serde_json::json!([{
                "connector_id": "rx-test", "station": 1, "module_index": 3, "channel": 2,
                "samples": 4, "changes": 1, "raw_min": 9000, "raw_max": 9001,
                "decoded_min": 12.5, "decoded_max": 12.6, "last_change_millis": 9
            }]))
            .into_response(),
            "/api/snet/io/modules" => (AxumStatus::UNAUTHORIZED, Json(serde_json::json!({
                "error": "missing or invalid bearer token"
            })))
            .into_response(),
            _ => (AxumStatus::NOT_FOUND, Json(serde_json::json!({"error": "not found"})))
                .into_response(),
        }
    }

    /// A fake v1 console on a loopback port, behind a proxy-like prefix so the prefix handling is
    /// exercised too.
    async fn start(prefix: &str) -> (String, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        let routes = Router::new()
            .route("/api/snet/{*rest}", get(handler))
            .with_state(seen.clone());
        let app = if prefix.is_empty() {
            routes
        } else {
            Router::new().nest(prefix, routes)
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        (format!("http://{address}{prefix}"), seen)
    }

    #[tokio::test]
    async fn reads_the_console_routes_with_their_filters() {
        let (server, seen) = start("").await;
        let client = SnetClient::new(&server).expect("client");
        let reader = ConsoleReader::new(&client, None);
        assert!(!reader.has_read_token());

        let controllers = reader.controllers(Some("rx-test"), Some(1)).await.unwrap();
        assert_eq!(controllers.len(), 1);
        let status = &controllers[0].status;
        assert_eq!(status.project_id, "0x0123456789ABCDEF");
        assert!(status.main_run);
        assert_eq!(status.cnet_ok, [true, false]);
        assert_eq!(status.memory_usage_percent, Some(50));
        assert_eq!(
            seen.last_path.lock().unwrap().as_str(),
            "/api/snet/controllers"
        );
        let query = seen.last_query.lock().unwrap().clone();
        assert_eq!(
            query.get("connector_id").map(String::as_str),
            Some("rx-test")
        );
        assert_eq!(query.get("station").map(String::as_str), Some("1"));

        let channels = reader
            .io_snapshots(&IoFilter {
                connector_id: Some("rx-test".into()),
                station: Some(1),
                module_index: Some(3),
                limit: Some(64),
                ..IoFilter::default()
            })
            .await
            .unwrap();
        let sample = &channels[0].sample;
        assert_eq!(sample.kind, IoKind::Ai);
        assert_eq!(sample.diagnostic, IoDiagnostic::Normal);
        assert_eq!(sample.value, Some(12.5));
        assert_eq!(
            seen.last_query
                .lock()
                .unwrap()
                .get("limit")
                .map(String::as_str),
            Some("64")
        );

        let labels = reader.io_labels().await.unwrap();
        assert_eq!(labels[0].model.as_deref(), Some("UW5214"));
        assert_eq!(labels[0].channels[0].tag.as_deref(), Some("TT0101"));
        assert_eq!(labels[0].channels[1].tag, None);

        let history = reader
            .io_history(&IoHistoryQuery {
                connector_id: "rx-test".into(),
                station: 1,
                module_index: 3,
                channel: 2,
                window_seconds: Some(600),
                limit: None,
            })
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].diagnostic, IoDiagnostic::ChannelAbnormal);
        assert_eq!(history[1].decoded_value, None);
        let query = seen.last_query.lock().unwrap().clone();
        assert_eq!(query.get("window_seconds").map(String::as_str), Some("600"));
        assert!(!query.contains_key("limit"));

        let comm = reader.io_comm(None, None).await.unwrap();
        assert_eq!(comm[0].modules[0].state, IoCommState::NoResponse);
        assert_eq!(comm[0].modules[0].delta, Some([1, 1, 0, 0]));

        let verify = reader.channel_verify().await.unwrap();
        assert_eq!(verify[0].verdict, VerifyVerdict::Ok);
        assert_eq!(verify[0].packed_index, 17);

        let activity = reader.io_activity(Some("rx-test"), 60).await.unwrap();
        assert_eq!(activity[0].changes, 1);
        assert_eq!(activity[0].last_change_millis, Some(9));
        let query = seen.last_query.lock().unwrap().clone();
        assert_eq!(query.get("window_seconds").map(String::as_str), Some("60"));
    }

    #[tokio::test]
    async fn the_read_token_is_sent_only_when_given_and_errors_keep_the_text() {
        let (server, seen) = start("").await;
        let client = SnetClient::new(&server).expect("client");

        // No token: no header; the fake console refuses the modules route with a 401.
        let anonymous = ConsoleReader::new(&client, None);
        let error = anonymous
            .io_modules(&IoFilter::default())
            .await
            .expect_err("401 from the fake console");
        assert!(error.is_unauthorized());
        assert_eq!(error.code(), Some("unauthorized"));
        assert!(error
            .to_string()
            .contains("missing or invalid bearer token"));
        assert_eq!(*seen.last_auth.lock().unwrap(), None);

        // A blank token counts as no token.
        let blank = ConsoleReader::new(&client, Some("  ".into()));
        assert!(!blank.has_read_token());

        // With a token the header is `Bearer <token>`.
        let with_token = ConsoleReader::new(&client, Some("read-secret".into()));
        assert!(with_token.has_read_token());
        let _ = with_token.controllers(None, None).await.unwrap();
        assert_eq!(
            seen.last_auth.lock().unwrap().as_deref(),
            Some("Bearer read-secret")
        );

        // An unknown route is an API error with the server's text, not a decode error.
        let error = anonymous
            .get::<Value>(&["no-such-route"], &[])
            .await
            .expect_err("404");
        assert_eq!(error.status(), Some(404));
        assert!(error.to_string().contains("not found"));
    }

    #[tokio::test]
    async fn a_proxy_prefix_carries_over_to_the_console_root() {
        let (server, seen) = start("/hmi").await;
        let client = SnetClient::new(&server).expect("client");
        let reader = ConsoleReader::new(&client, None);
        reader.controllers(None, None).await.unwrap();
        assert_eq!(
            seen.last_path.lock().unwrap().as_str(),
            "/hmi/api/snet/controllers"
        );
    }

    #[test]
    fn the_console_root_sits_beside_the_v2_root() {
        let client = SnetClient::new("http://127.0.0.1:8898/hmi").unwrap();
        let reader = ConsoleReader::new(&client, None);
        assert_eq!(reader.root.as_str(), "http://127.0.0.1:8898/hmi/api/snet/");
        let plain = SnetClient::new("http://127.0.0.1:8898").unwrap();
        assert_eq!(
            ConsoleReader::new(&plain, None).root.as_str(),
            "http://127.0.0.1:8898/api/snet/"
        );
    }

    #[test]
    fn unknown_enum_spellings_fall_back_to_unknown() {
        let diagnostic: IoDiagnostic = serde_json::from_str("\"something_new\"").unwrap();
        assert_eq!(diagnostic, IoDiagnostic::Unknown);
        let state: IoCommState = serde_json::from_str("\"no_response\"").unwrap();
        assert_eq!(state, IoCommState::NoResponse);
        let verdict: VerifyVerdict = serde_json::from_str("\"abnormal\"").unwrap();
        assert_eq!(verdict, VerifyVerdict::Abnormal);
    }
}
