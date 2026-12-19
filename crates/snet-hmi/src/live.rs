//! Live value table fed by the receiver tap; `GET /live` and the `GET /ws` push channel
//! (design §5).
//!
//! The store keeps the latest current value per `(station, packed index)` plus the raw
//! quality / alarm words. A background task folds the receiver batches in and, every
//! [`PUBLISH_INTERVAL`], publishes the points that changed as one `HmiEvent::Values` on the
//! bus; WebSocket connections forward that (filtered by their subscriptions) together with the
//! alarm / operation / system / audit events. Nothing here talks to the network except the
//! client sockets of the HTTP server itself.

use crate::core::{
    ApiError, Capability, EventBus, HmiEvent, LiveSource, LiveValue, Principal, Tag, TagId,
    TagRegistry, ValueKind,
};
use crate::HmiState;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    response::Response,
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use snet_collect::SnetSnapshotBatch;
use snet_protocol::{RdbBlock, SnetDataBlock, StatusKind};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, RwLock, Weak},
    time::Duration,
};
use tokio::sync::broadcast::{self, error::RecvError};
use tracing::{debug, warn};

/// How often changed values are published on the bus (and so pushed to WebSocket clients).
pub const PUBLISH_INTERVAL: Duration = Duration::from_millis(250);
/// A client that cannot take one message within this time is dropped.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest client message accepted on the WebSocket (a subscribe list of tens of thousands
/// of tags still fits).
const MAX_CLIENT_MESSAGE: usize = 1 << 20;

#[derive(Clone, Debug)]
struct Slot {
    /// `None` until a current-value sample arrives (a status word can come first).
    value: Option<f64>,
    quality: Option<u16>,
    alarm_word: Option<u16>,
    /// Time of the last current-value sample.
    updated_at: DateTime<Utc>,
    stale_after_seconds: u32,
    source: String,
}

impl Slot {
    fn new(batch: &SnetSnapshotBatch) -> Self {
        Self {
            value: None,
            quality: None,
            alarm_word: None,
            updated_at: batch.received_at,
            stale_after_seconds: batch.stale_after_seconds,
            source: batch.connector_id.clone(),
        }
    }
}

#[derive(Default)]
struct Shared {
    slots: RwLock<HashMap<TagId, Slot>>,
}

impl Shared {
    /// Fold one receiver batch in; returns the points whose value, quality or alarm word
    /// changed.
    fn apply(&self, batch: &SnetSnapshotBatch, registry: &TagRegistry) -> Vec<TagId> {
        let SnetDataBlock::Rdb(block) = &batch.block else {
            return Vec::new();
        };
        let mut changed = Vec::new();
        let mut slots = self.slots.write().unwrap_or_else(|e| e.into_inner());
        match block {
            RdbBlock::Current(current) => {
                for sample in &current.samples {
                    let id = TagId {
                        station: sample.address.station,
                        index: sample.address.packed_index,
                    };
                    // The wire does not say int or float; the point table does. Points outside
                    // the registry are read as float.
                    let value = match registry.get(id).map(|tag| tag.kind) {
                        Some(ValueKind::Int) => f64::from(sample.as_i32()),
                        _ => f64::from(sample.as_f32()),
                    };
                    let slot = slots.entry(id).or_insert_with(|| Slot::new(batch));
                    if slot.value.map(f64::to_bits) != Some(value.to_bits()) {
                        changed.push(id);
                    }
                    slot.value = Some(value);
                    slot.updated_at = batch.received_at;
                    slot.stale_after_seconds = batch.stale_after_seconds;
                    if slot.source != batch.connector_id {
                        slot.source = batch.connector_id.clone();
                    }
                }
            }
            RdbBlock::Status(status) => {
                for sample in &status.samples {
                    let id = TagId {
                        station: sample.address.station,
                        index: sample.address.packed_index,
                    };
                    let slot = slots.entry(id).or_insert_with(|| Slot::new(batch));
                    let word = match status.kind {
                        StatusKind::Quality => &mut slot.quality,
                        StatusKind::Alarm => &mut slot.alarm_word,
                    };
                    if *word != Some(sample.raw) {
                        changed.push(id);
                    }
                    *word = Some(sample.raw);
                }
            }
        }
        changed
    }

    fn value_at(&self, id: TagId, now: DateTime<Utc>) -> Option<LiveValue> {
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        slots.get(&id).and_then(|slot| live_value(slot, now))
    }
}

fn live_value(slot: &Slot, now: DateTime<Utc>) -> Option<LiveValue> {
    let value = slot.value?;
    let age = now.signed_duration_since(slot.updated_at);
    Some(LiveValue {
        value,
        quality: slot.quality,
        alarm_word: slot.alarm_word,
        updated_at: slot.updated_at,
        stale: age > chrono::Duration::seconds(i64::from(slot.stale_after_seconds)),
        source: slot.source.clone(),
    })
}

pub struct LiveStore {
    shared: Arc<Shared>,
}

impl LiveStore {
    /// Start consuming `tap` (decoded receiver batches) in a background task. Must be called
    /// inside a tokio runtime when `tap` is given. The task ends when the tap closes or the
    /// store is dropped.
    pub fn start(
        registry: Arc<TagRegistry>,
        bus: EventBus,
        tap: Option<broadcast::Receiver<Arc<SnetSnapshotBatch>>>,
    ) -> Arc<Self> {
        let shared = Arc::new(Shared::default());
        if let Some(tap) = tap {
            tokio::spawn(run(Arc::downgrade(&shared), registry, bus, tap));
        }
        Arc::new(Self { shared })
    }

    /// Every stored value (including points that are not in the registry).
    pub fn all(&self) -> Vec<(TagId, LiveValue)> {
        let now = Utc::now();
        let slots = self.shared.slots.read().unwrap_or_else(|e| e.into_inner());
        slots
            .iter()
            .filter_map(|(id, slot)| live_value(slot, now).map(|value| (*id, value)))
            .collect()
    }

    /// Like [`LiveSource::get`] with an explicit clock (for the `stale` flag).
    pub fn get_at(&self, id: TagId, now: DateTime<Utc>) -> Option<LiveValue> {
        self.shared.value_at(id, now)
    }

    #[cfg(test)]
    fn apply(&self, batch: &SnetSnapshotBatch, registry: &TagRegistry) -> Vec<TagId> {
        self.shared.apply(batch, registry)
    }
}

impl LiveSource for LiveStore {
    fn get(&self, id: TagId) -> Option<LiveValue> {
        self.shared.value_at(id, Utc::now())
    }

    fn many(&self, ids: &[TagId]) -> Vec<(TagId, LiveValue)> {
        let now = Utc::now();
        let slots = self.shared.slots.read().unwrap_or_else(|e| e.into_inner());
        ids.iter()
            .filter_map(|id| {
                slots
                    .get(id)
                    .and_then(|slot| live_value(slot, now))
                    .map(|value| (*id, value))
            })
            .collect()
    }
}

/// Background task: fold batches into the store, publish what changed every interval.
async fn run(
    shared: Weak<Shared>,
    registry: Arc<TagRegistry>,
    bus: EventBus,
    mut tap: broadcast::Receiver<Arc<SnetSnapshotBatch>>,
) {
    let mut pending: BTreeSet<TagId> = BTreeSet::new();
    let mut ticker = tokio::time::interval(PUBLISH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            received = tap.recv() => match received {
                Ok(batch) => {
                    let Some(shared) = shared.upgrade() else { break };
                    pending.extend(shared.apply(&batch, &registry));
                }
                Err(RecvError::Lagged(skipped)) => {
                    warn!(skipped, "live: receiver tap lagged, batches dropped");
                }
                Err(RecvError::Closed) => break,
            },
            _ = ticker.tick() => {
                let Some(shared) = shared.upgrade() else { break };
                publish(&shared, &bus, &mut pending);
            }
        }
    }
    if let Some(shared) = shared.upgrade() {
        publish(&shared, &bus, &mut pending);
    }
    debug!("live: consumer task ended");
}

fn publish(shared: &Shared, bus: &EventBus, pending: &mut BTreeSet<TagId>) {
    if pending.is_empty() {
        return;
    }
    let now = Utc::now();
    let values: Vec<(TagId, LiveValue)> = std::mem::take(pending)
        .into_iter()
        .filter_map(|id| shared.value_at(id, now).map(|value| (id, value)))
        .collect();
    if !values.is_empty() {
        // No subscriber is not an error.
        let _ = bus.send(HmiEvent::Values { values });
    }
}

// ---------------------------------------------------------------------------------------
// JSON shapes
// ---------------------------------------------------------------------------------------

/// One value as sent to clients (`/live` and the WebSocket):
/// `{"tag","station","index","value","quality","alarm_word","updated_at","stale","source"}`.
fn value_item(tag: &Tag, value: &LiveValue) -> Value {
    json!({
        "tag": tag.name,
        "station": tag.id.station,
        "index": tag.id.index,
        "value": value.value,
        "quality": value.quality,
        "alarm_word": value.alarm_word,
        "updated_at": value.updated_at,
        "stale": value.stale,
        "source": value.source,
    })
}

// ---------------------------------------------------------------------------------------
// GET /live
// ---------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct LiveQuery {
    tags: Option<String>,
}

pub fn routes() -> Router<HmiState> {
    Router::new()
        .route("/live", get(get_live))
        .route("/ws", get(ws_handler))
}

/// `GET /live?tags=A,B` — latest values. Without `tags`: every registry tag that has a value.
/// Response: `{"generated_at", "values": [...], "unknown": [...], "missing": [...]}` where
/// `unknown` are requested names not in the registry and `missing` are known tags that have
/// not been received yet.
async fn get_live(
    State(state): State<HmiState>,
    principal: Principal,
    Query(query): Query<LiveQuery>,
) -> Result<Json<Value>, ApiError> {
    principal.require(Capability::View)?;
    let registry = state.registry();
    let live = state.live();
    let requested: Vec<&str> = query
        .tags
        .as_deref()
        .map(|text| {
            text.split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut unknown = Vec::new();
    let mut missing = Vec::new();
    let mut values = Vec::new();
    if requested.is_empty() {
        for tag in registry.all() {
            if let Some(value) = live.get(tag.id) {
                values.push(value_item(tag, &value));
            }
        }
    } else {
        let mut seen = HashSet::new();
        for name in requested {
            match registry.by_name(name) {
                None => unknown.push(name.to_owned()),
                Some(tag) if seen.insert(tag.id) => match live.get(tag.id) {
                    Some(value) => values.push(value_item(tag, &value)),
                    None => missing.push(tag.name.clone()),
                },
                Some(_) => {}
            }
        }
    }
    Ok(Json(json!({
        "generated_at": Utc::now(),
        "values": values,
        "unknown": unknown,
        "missing": missing,
    })))
}

// ---------------------------------------------------------------------------------------
// GET /ws
// ---------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct ClientMessage {
    #[serde(default)]
    subscribe: Vec<String>,
    #[serde(default)]
    unsubscribe: Vec<String>,
}

/// Per-connection protocol state, independent of the socket (so it can be unit-tested).
struct Session {
    registry: Arc<TagRegistry>,
    live: Arc<LiveStore>,
    audit: bool,
    subscribed: HashSet<TagId>,
}

impl Session {
    fn new(state: &HmiState, principal: &Principal) -> Self {
        Self {
            registry: state.registry().clone(),
            live: state.live().clone(),
            audit: principal.has(Capability::AuditRead),
            subscribed: HashSet::new(),
        }
    }

    fn snapshot(&self, ids: &[TagId]) -> Option<String> {
        let items: Vec<Value> = self
            .live
            .many(ids)
            .iter()
            .filter_map(|(id, value)| Some(value_item(self.registry.get(*id)?, value)))
            .collect();
        (!items.is_empty())
            .then(|| json!({"type": "values", "snapshot": true, "values": items}).to_string())
    }

    /// Handle one text frame; returns the messages to send back.
    fn on_client(&mut self, text: &str) -> Vec<String> {
        let message: ClientMessage = match serde_json::from_str(text) {
            Ok(message) => message,
            Err(error) => {
                return vec![
                    json!({"type": "error", "message": format!("bad message: {error}")})
                        .to_string(),
                ];
            }
        };
        let mut out = Vec::new();
        let mut gone = Vec::new();
        for name in &message.unsubscribe {
            if let Some(tag) = self.registry.by_name(name) {
                if self.subscribed.remove(&tag.id) {
                    gone.push(tag.name.clone());
                }
            }
        }
        if !gone.is_empty() {
            out.push(json!({"type": "unsubscribed", "tags": gone}).to_string());
        }
        if !message.subscribe.is_empty() {
            let mut added = Vec::new();
            let mut names = Vec::new();
            let mut unknown = Vec::new();
            for name in &message.subscribe {
                match self.registry.by_name(name) {
                    Some(tag) => {
                        if self.subscribed.insert(tag.id) {
                            added.push(tag.id);
                            names.push(tag.name.clone());
                        }
                    }
                    None => unknown.push(name.clone()),
                }
            }
            out.push(json!({"type": "subscribed", "tags": names, "unknown": unknown}).to_string());
            out.extend(self.snapshot(&added));
        }
        out
    }

    /// The text to push for a bus event on this connection, if any.
    fn on_event(&self, event: &HmiEvent) -> Option<String> {
        match event {
            HmiEvent::Values { values } => {
                if self.subscribed.is_empty() {
                    return None;
                }
                let items: Vec<Value> = values
                    .iter()
                    .filter(|(id, _)| self.subscribed.contains(id))
                    .filter_map(|(id, value)| Some(value_item(self.registry.get(*id)?, value)))
                    .collect();
                (!items.is_empty()).then(|| json!({"type": "values", "values": items}).to_string())
            }
            HmiEvent::Audit { .. } if !self.audit => None,
            other => serde_json::to_string(other).ok(),
        }
    }

    /// After the bus lagged some value updates were lost: resend the subscribed values.
    fn resync(&self) -> Option<String> {
        let ids: Vec<TagId> = self.subscribed.iter().copied().collect();
        self.snapshot(&ids)
    }
}

/// `GET /ws` — WebSocket. Authenticated like every route (`Authorization: Bearer` or
/// `?token=`); needs `view`.
///
/// Client → server: `{"subscribe": ["TAG", …]}` / `{"unsubscribe": ["TAG", …]}`.
/// Server → client: `{"type":"subscribed","tags":[…],"unknown":[…]}`,
/// `{"type":"unsubscribed","tags":[…]}`, `{"type":"values","snapshot":true,"values":[…]}` for
/// newly subscribed tags, then `{"type":"values","values":[…]}` for changes (coalesced to
/// 250 ms); `alarm` / `operation` / `system` events for everyone, `audit` only with
/// `audit.read`.
async fn ws_handler(
    State(state): State<HmiState>,
    principal: Principal,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    principal.require(Capability::View)?;
    // Subscribe before the upgrade completes so no event in between is lost.
    let events = state.bus().subscribe();
    let session = Session::new(&state, &principal);
    Ok(upgrade
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| serve_socket(socket, session, events)))
}

async fn send(socket: &mut WebSocket, text: String) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Text(text.into()))).await,
        Ok(Ok(()))
    )
}

async fn serve_socket(
    mut socket: WebSocket,
    mut session: Session,
    mut events: broadcast::Receiver<HmiEvent>,
) {
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                Some(Ok(Message::Text(text))) => {
                    for reply in session.on_client(text.as_str()) {
                        if !send(&mut socket, reply).await {
                            return;
                        }
                    }
                }
                // Pings are answered by the library; binary frames are not part of the protocol.
                Some(Ok(_)) => {}
            },
            event = events.recv() => match event {
                Ok(event) => {
                    if let Some(text) = session.on_event(&event) {
                        if !send(&mut socket, text).await {
                            return;
                        }
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    debug!(skipped, "ws: connection lagged behind the event bus");
                    if let Some(text) = session.resync() {
                        if !send(&mut socket, text).await {
                            return;
                        }
                    }
                }
                Err(RecvError::Closed) => break,
            },
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::synthetic_registry;
    use chrono::TimeZone;
    use snet_protocol::{CurrentBlock, CurrentSample, PointAddress, StatusBlock, StatusSample};

    fn address(index: u16) -> PointAddress {
        PointAddress {
            station: 0,
            packed_index: index,
        }
    }

    fn batch(block: RdbBlock, received_at: DateTime<Utc>, stale_after: u32) -> SnetSnapshotBatch {
        SnetSnapshotBatch {
            connector_id: "rx1".into(),
            sender: "10.0.0.1:1".into(),
            received_at,
            stale_after_seconds: stale_after,
            history_interval_seconds: 60,
            block: SnetDataBlock::Rdb(block),
        }
    }

    fn current(samples: &[(u16, u32)]) -> RdbBlock {
        RdbBlock::Current(CurrentBlock {
            station: 0,
            group: 0,
            chunk: 0,
            samples: samples
                .iter()
                .map(|&(index, raw)| CurrentSample {
                    address: address(index),
                    raw,
                })
                .collect(),
        })
    }

    fn status(kind: StatusKind, samples: &[(u16, u16)]) -> RdbBlock {
        RdbBlock::Status(StatusBlock {
            station: 0,
            group: 0,
            chunk: 0,
            kind,
            samples: samples
                .iter()
                .map(|&(index, raw)| StatusSample {
                    address: address(index),
                    raw,
                })
                .collect(),
        })
    }

    fn id(index: u16) -> TagId {
        TagId { station: 0, index }
    }

    fn store(registry: &Arc<TagRegistry>) -> Arc<LiveStore> {
        LiveStore::start(registry.clone(), crate::core::event_bus(), None)
    }

    #[test]
    fn current_values_follow_the_point_kind() {
        let registry = Arc::new(synthetic_registry());
        let live = store(&registry);
        let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        // 10 = float, 11 = int, 99 = not in the registry (read as float).
        let changed = live.apply(
            &batch(
                current(&[
                    (10, 12.5f32.to_bits()),
                    (11, (-7i32) as u32),
                    (99, 1.5f32.to_bits()),
                ]),
                at,
                30,
            ),
            &registry,
        );
        assert_eq!(changed, vec![id(10), id(11), id(99)]);
        assert_eq!(live.get_at(id(10), at).unwrap().value, 12.5);
        assert_eq!(live.get_at(id(11), at).unwrap().value, -7.0);
        assert_eq!(live.get_at(id(99), at).unwrap().value, 1.5);
        assert_eq!(live.get_at(id(12), at), None);
        assert_eq!(live.get_at(id(10), at).unwrap().source, "rx1");

        // Same value again: nothing changed, but the timestamp moves on.
        let later = at + chrono::Duration::seconds(5);
        let again = live.apply(
            &batch(current(&[(10, 12.5f32.to_bits())]), later, 30),
            &registry,
        );
        assert!(again.is_empty());
        assert_eq!(live.get_at(id(10), later).unwrap().updated_at, later);
    }

    #[test]
    fn status_words_are_stored_raw_and_do_not_create_values() {
        let registry = Arc::new(synthetic_registry());
        let live = store(&registry);
        let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let changed = live.apply(
            &batch(status(StatusKind::Quality, &[(10, 0x00c0)]), at, 30),
            &registry,
        );
        assert_eq!(changed, vec![id(10)]);
        // A status word alone is not a value.
        assert_eq!(live.get_at(id(10), at), None);
        live.apply(
            &batch(status(StatusKind::Alarm, &[(10, 0x0008)]), at, 30),
            &registry,
        );
        live.apply(
            &batch(current(&[(10, 1.0f32.to_bits())]), at, 30),
            &registry,
        );
        let value = live.get_at(id(10), at).unwrap();
        assert_eq!(value.quality, Some(0x00c0));
        assert_eq!(value.alarm_word, Some(0x0008));
        // An unchanged status word is not a change.
        let none = live.apply(
            &batch(status(StatusKind::Alarm, &[(10, 0x0008)]), at, 30),
            &registry,
        );
        assert!(none.is_empty());
    }

    #[test]
    fn values_go_stale_after_the_batch_window() {
        let registry = Arc::new(synthetic_registry());
        let live = store(&registry);
        let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        live.apply(
            &batch(current(&[(10, 1.0f32.to_bits())]), at, 30),
            &registry,
        );
        let fresh = at + chrono::Duration::seconds(30);
        let old = at + chrono::Duration::seconds(31);
        assert!(!live.get_at(id(10), fresh).unwrap().stale);
        assert!(live.get_at(id(10), old).unwrap().stale);
    }

    #[test]
    fn session_subscribes_snapshots_and_filters_events() {
        let registry = Arc::new(synthetic_registry());
        let live = store(&registry);
        let now = Utc::now();
        live.apply(
            &batch(
                current(&[(10, 5.0f32.to_bits()), (12, 20.0f32.to_bits())]),
                now,
                30,
            ),
            &registry,
        );
        let mut session = Session {
            registry: registry.clone(),
            live: live.clone(),
            audit: false,
            subscribed: HashSet::new(),
        };
        // Nothing subscribed: values are not forwarded, other events are.
        let all = live.all();
        assert!(session
            .on_event(&HmiEvent::Values {
                values: all.clone()
            })
            .is_none());
        assert!(session
            .on_event(&HmiEvent::Alarm {
                payload: json!({"x": 1})
            })
            .unwrap()
            .contains("\"type\":\"alarm\""));
        assert!(session
            .on_event(&HmiEvent::Audit { payload: json!({}) })
            .is_none());

        let replies = session.on_client(r#"{"subscribe":["fv1001","NOPE","P1001_Y"]}"#);
        assert_eq!(replies.len(), 2);
        let ack: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!(ack["type"], "subscribed");
        assert_eq!(ack["tags"], json!(["FV1001", "P1001_Y"]));
        assert_eq!(ack["unknown"], json!(["NOPE"]));
        let snapshot: Value = serde_json::from_str(&replies[1]).unwrap();
        assert_eq!(snapshot["type"], "values");
        assert_eq!(snapshot["snapshot"], true);
        // P1001_Y has no value yet; only FV1001 is in the snapshot.
        assert_eq!(snapshot["values"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["values"][0]["tag"], "FV1001");
        assert_eq!(snapshot["values"][0]["value"], 5.0);

        // TI1001 has a value but is not subscribed: filtered out of pushes.
        let push: Value =
            serde_json::from_str(&session.on_event(&HmiEvent::Values { values: all }).unwrap())
                .unwrap();
        assert_eq!(push["values"].as_array().unwrap().len(), 1);
        assert_eq!(push["values"][0]["tag"], "FV1001");

        // Re-subscribing an already subscribed tag sends no new snapshot.
        let replies = session.on_client(r#"{"subscribe":["FV1001"]}"#);
        assert_eq!(replies.len(), 1);

        let replies = session.on_client(r#"{"unsubscribe":["FV1001"]}"#);
        assert!(replies[0].contains("unsubscribed"));
        assert!(session.resync().is_none());
        assert!(session.on_client("not json")[0].contains("\"type\":\"error\""));
    }

    #[test]
    fn audit_events_need_the_audit_capability() {
        let registry = Arc::new(synthetic_registry());
        let session = Session {
            registry: registry.clone(),
            live: store(&registry),
            audit: true,
            subscribed: HashSet::new(),
        };
        assert!(session
            .on_event(&HmiEvent::Audit {
                payload: json!({"a": 1})
            })
            .unwrap()
            .contains("\"type\":\"audit\""));
    }

    #[tokio::test]
    async fn changed_values_are_published_on_the_bus() {
        let registry = Arc::new(synthetic_registry());
        let bus = crate::core::event_bus();
        let mut events = bus.subscribe();
        let tap = snet_collect::snapshot_tap(16);
        let live = LiveStore::start(registry.clone(), bus, Some(tap.subscribe()));
        let at = Utc::now();
        tap.send(Arc::new(batch(current(&[(10, 3.0f32.to_bits())]), at, 30)))
            .unwrap();
        let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .expect("published in time")
            .unwrap();
        let HmiEvent::Values { values } = event else {
            panic!("expected values");
        };
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].0, id(10));
        assert_eq!(values[0].1.value, 3.0);
        assert_eq!(live.get(id(10)).unwrap().value, 3.0);
    }
}
