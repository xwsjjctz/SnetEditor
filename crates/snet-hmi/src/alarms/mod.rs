//! Alarm configuration, alarm engine and the local acknowledge / shelve / suppress states;
//! `/alarms/*` (design: `docs/hmi-backend-design.md` §6).
//!
//! OWNER: alarms work package. Keep the signatures of `AlarmEngine::start`, `migrate` and
//! `routes`.
//!
//! ## Where alarms come from
//!
//! Every point has an *effective status word* (bits `0x01` deviation, `0x02` LL, `0x04` L,
//! `0x08` H, `0x10` HH, `0x20` switch-on, `0x40` switch-off, `0x60` change). Raise / return
//! events are the bit transitions of that word, whichever way it is produced:
//!
//! * **controller path** — the alarm status words (AS, SNet type 2 subtype 35) the controller
//!   computed;
//! * **local path** — the operator-station rules applied to live values with the limits of
//!   `alarm.db` (`eval`).
//!
//! The vendor operator station picks the path from a controller "run function" bit 0. That
//! field is not decoded by `snet_protocol::controller::ControllerStatus` (only `run_flags`
//! at +0x21 is), so this engine decides from the data itself, per control station: a station
//! counts as *controller-computed* once a non-zero alarm status word has been seen from it
//! (sticky). A point follows the controller only when additionally a status word for it has
//! arrived; every other configured point is evaluated locally. `GET /alarms/status` reports
//! the decision per station.
//!
//! Acknowledge / shelve / suppress / out-of-service exist only inside this system; nothing is
//! ever sent to a controller or to the vendor operator stations.

mod eval;
mod routes;
mod store;

pub use eval::{
    eval_analog, eval_switch, kinds_from_bits, AlarmKind, BITS_ALL, BIT_DEVIATION, BIT_HIGH,
    BIT_HIGH_HIGH, BIT_LOW, BIT_LOW_LOW, BIT_SWITCH_OFF, BIT_SWITCH_ON,
};
pub use routes::routes;
pub use store::HistoryQuery;

use crate::core::{
    ApiError, AuditEntry, AuditSink, EventBus, HmiEvent, LiveSource, Tag, TagId, TagRegistry,
    ValueKind,
};
use crate::HmiConfig;
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use snet_collect::SnetSnapshotBatch;
use snet_protocol::alarm_config::{
    read_alarm_db, AlarmDb, AlarmLevel, AlarmRecord, AnalogAlarm, SwitchAlarmType,
};
use snet_protocol::{CurrentBlock, RdbBlock, SnetDataBlock, StatusBlock, StatusKind};
use sqlx::SqlitePool;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use store::{EventRow, StateRow};
use tokio::sync::{broadcast, Mutex};

pub async fn migrate(pool: &SqlitePool) -> anyhow::Result<()> {
    store::migrate(pool).await
}

/// Longest allowed shelving (7 days).
pub const MAX_SHELVE_MINUTES: u32 = 7 * 24 * 60;

// ---------------------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------------------

/// The result of looking for `alarm.db`.
#[derive(Clone, Debug, Default)]
pub struct AlarmConfigLoad {
    pub db: Option<AlarmDb>,
    /// Where it came from (relative to the project), for `/alarms/status`.
    pub path: Option<String>,
    /// Why there is no configuration (no project, file missing, unreadable).
    pub note: Option<String>,
}

impl AlarmConfigLoad {
    pub fn from_db(db: AlarmDb) -> Self {
        Self {
            db: Some(db),
            path: None,
            note: None,
        }
    }

    /// `<project>/<DataNN>/rdb/alarm.db`; a missing file or project means "no alarm configured".
    pub fn from_config(config: &HmiConfig) -> Self {
        let Some(project) = &config.project else {
            return Self {
                note: Some("no project configured".into()),
                ..Self::default()
            };
        };
        let data = config.data_directory.as_deref().unwrap_or("Data01");
        let relative = format!("{data}/rdb/alarm.db");
        let path = project.join(data).join("rdb").join("alarm.db");
        if !path.is_file() {
            return Self {
                path: Some(relative),
                note: Some("alarm.db not found: no point has alarms enabled".into()),
                ..Self::default()
            };
        }
        match read_alarm_db(&path) {
            Ok(db) => Self {
                db: Some(db),
                path: Some(relative),
                note: None,
            },
            Err(error) => {
                tracing::warn!(%error, "alarm.db could not be read");
                Self {
                    path: Some(relative),
                    note: Some(format!("alarm.db unreadable: {error:#}")),
                    ..Self::default()
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
enum Class {
    Analog(AnalogAlarm),
    Switch(Option<SwitchAlarmType>),
    Other,
}

#[derive(Clone, Debug)]
struct PointCfg {
    record: AlarmRecord,
    class: Class,
    level: u8,
}

impl PointCfg {
    fn limit_for(&self, kind: AlarmKind) -> Option<f64> {
        let record = &self.record;
        match (&self.class, kind) {
            (Class::Analog(_), AlarmKind::Deviation) => Some(record.deviation),
            (Class::Analog(_), AlarmKind::LowLow) => Some(record.low_low),
            (Class::Analog(_), AlarmKind::Low) => Some(record.low),
            (Class::Analog(_), AlarmKind::High) => Some(record.high),
            (Class::Analog(_), AlarmKind::HighHigh) => Some(record.high_high),
            _ => None,
        }
        .map(f64::from)
    }

    fn local_eval(&self, prev_bits: u16, value: f64, prev_value: Option<f64>) -> u16 {
        match &self.class {
            Class::Analog(analog) => eval_analog(analog, prev_bits, value, prev_value),
            Class::Switch(kind) => eval_switch(*kind, value, prev_value),
            Class::Other => 0,
        }
    }

    fn to_json(&self, tag: &Tag) -> Value {
        let (class, analog, switch) = match &self.class {
            Class::Analog(a) => (
                "analog",
                Some(json!({
                    "high_high": a.high_high, "high": a.high, "low": a.low,
                    "low_low": a.low_low, "deviation": a.deviation, "deadband": a.deadband,
                })),
                None,
            ),
            Class::Switch(kind) => ("switch", None, kind.map(switch_key)),
            Class::Other => ("other", None, None),
        };
        json!({
            "tag": tag.name,
            "station": tag.id.station,
            "index": tag.id.index,
            "enabled": true,
            "class": class,
            "level": self.level,
            "level_zh": AlarmLevel::from_code(self.level).name_zh(),
            "mask": self.record.mask,
            "analog": analog,
            "switch": switch,
        })
    }
}

fn switch_key(kind: SwitchAlarmType) -> &'static str {
    match kind {
        SwitchAlarmType::On => "on",
        SwitchAlarmType::Off => "off",
        SwitchAlarmType::Change => "change",
    }
}

struct ConfigSet {
    points: HashMap<TagId, PointCfg>,
    path: Option<String>,
    note: Option<String>,
    records: usize,
    /// Records for points the tag registry does not know.
    unregistered: usize,
}

impl ConfigSet {
    fn build(load: AlarmConfigLoad, registry: &TagRegistry) -> Self {
        let mut set = Self {
            points: HashMap::new(),
            path: load.path,
            note: load.note,
            records: 0,
            unregistered: 0,
        };
        let Some(db) = load.db else {
            return set;
        };
        let station = db.header.station as u8;
        for record in db.records.iter().filter(|record| !record.system) {
            set.records += 1;
            let id = TagId {
                station,
                index: record.index,
            };
            let Some(tag) = registry.get(id) else {
                set.unregistered += 1;
                continue;
            };
            let class = match tag.kind {
                ValueKind::Float => Class::Analog(record.analog()),
                ValueKind::Int => Class::Switch(record.switch_type()),
                ValueKind::Other => Class::Other,
            };
            set.points.insert(
                id,
                PointCfg {
                    record: *record,
                    class,
                    level: record.level() as u8,
                },
            );
        }
        set
    }
}

// ---------------------------------------------------------------------------------------
// Runtime state
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum StateKind {
    Shelved,
    Suppressed,
    OutOfService,
}

impl StateKind {
    fn key(self) -> &'static str {
        match self {
            Self::Shelved => "shelved",
            Self::Suppressed => "suppressed",
            Self::OutOfService => "out_of_service",
        }
    }
    fn from_key(key: &str) -> Option<Self> {
        [Self::Shelved, Self::Suppressed, Self::OutOfService]
            .into_iter()
            .find(|kind| kind.key() == key)
    }
    fn set_action(self) -> &'static str {
        match self {
            Self::Shelved => "shelve",
            Self::Suppressed => "suppress",
            Self::OutOfService => "out_of_service",
        }
    }
    fn clear_action(self) -> &'static str {
        match self {
            Self::Shelved => "unshelve",
            Self::Suppressed => "unsuppress",
            Self::OutOfService => "in_service",
        }
    }
}

#[derive(Clone, Debug)]
struct TagState {
    tag_name: String,
    until: Option<DateTime<Utc>>,
    reason: String,
    user: String,
    since: DateTime<Utc>,
}

#[derive(Clone, Debug)]
struct ActiveAlarm {
    id: u64,
    tag: TagId,
    tag_name: String,
    kind: AlarmKind,
    level: u8,
    returned: bool,
    acked: bool,
    raised_at: DateTime<Utc>,
    returned_at: Option<DateTime<Utc>>,
    acked_at: Option<DateTime<Utc>>,
    acked_by: Option<String>,
    value: Option<f64>,
    limit: Option<f64>,
    source: &'static str,
    /// Found already in alarm when the engine first saw the point (start-up / restart).
    baseline: bool,
}

#[derive(Default)]
struct PointRt {
    /// Effective status word; `None` until the first observation.
    bits: Option<u16>,
    /// Result of the local evaluation (kept warm even while the controller path is used).
    local_bits: u16,
    last_value: Option<f64>,
    /// Last alarm status word received from the controller for this point.
    as_word: Option<u16>,
}

#[derive(Default)]
struct StationInfo {
    /// A non-zero alarm status word has been seen: the controller computes alarms.
    controller: bool,
    controller_since: Option<DateTime<Utc>>,
    status_blocks: u64,
    value_blocks: u64,
    last_status_at: Option<DateTime<Utc>>,
    last_value_at: Option<DateTime<Utc>>,
    run_flags: Option<u8>,
    main_run: Option<bool>,
}

#[derive(Default)]
struct Inner {
    points: HashMap<TagId, PointRt>,
    active: BTreeMap<u64, ActiveAlarm>,
    tag_states: HashMap<(TagId, StateKind), TagState>,
    stations: BTreeMap<u8, StationInfo>,
    next_alarm_id: u64,
    batches: u64,
    last_batch_at: Option<DateTime<Utc>>,
}

impl Inner {
    fn blocked(&self, id: TagId) -> bool {
        self.tag_states.contains_key(&(id, StateKind::Suppressed))
            || self.tag_states.contains_key(&(id, StateKind::OutOfService))
    }

    fn shelved(&self, id: TagId) -> bool {
        self.tag_states.contains_key(&(id, StateKind::Shelved))
    }

    fn status_of(&self, alarm: &ActiveAlarm) -> &'static str {
        if self.shelved(alarm.tag) {
            "shelved"
        } else if alarm.returned {
            "returned_unacknowledged"
        } else if alarm.acked {
            "active_acknowledged"
        } else {
            "active_unacknowledged"
        }
    }
}

/// Which alarms `GET /alarms/active` returns.
#[derive(Clone, Debug, Default)]
pub struct ActiveFilter {
    /// Also list alarms hidden by a shelve.
    pub include_shelved: bool,
    pub tag: Option<String>,
    /// Exact status (`active_unacknowledged`, `active_acknowledged`, `returned_unacknowledged`,
    /// `shelved`).
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AckResult {
    /// An active alarm is now acknowledged.
    Acknowledged,
    /// A returned alarm was acknowledged and left the list.
    Cleared,
}

// ---------------------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------------------

pub struct AlarmEngine {
    pool: SqlitePool,
    registry: Arc<TagRegistry>,
    live: Arc<dyn LiveSource>,
    bus: EventBus,
    audit: Arc<dyn AuditSink>,
    cfg: ConfigSet,
    inner: Mutex<Inner>,
}

impl AlarmEngine {
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        pool: &SqlitePool,
        config: &HmiConfig,
        registry: Arc<TagRegistry>,
        live: Arc<dyn LiveSource>,
        bus: EventBus,
        audit: Arc<dyn AuditSink>,
        tap: Option<broadcast::Receiver<Arc<SnetSnapshotBatch>>>,
    ) -> anyhow::Result<Arc<Self>> {
        let load = AlarmConfigLoad::from_config(config);
        Self::start_with_config(pool, load, registry, live, bus, audit, tap).await
    }

    /// Like [`AlarmEngine::start`] with an explicit alarm configuration (tests, tools).
    pub async fn start_with_config(
        pool: &SqlitePool,
        load: AlarmConfigLoad,
        registry: Arc<TagRegistry>,
        live: Arc<dyn LiveSource>,
        bus: EventBus,
        audit: Arc<dyn AuditSink>,
        tap: Option<broadcast::Receiver<Arc<SnetSnapshotBatch>>>,
    ) -> anyhow::Result<Arc<Self>> {
        store::migrate(pool).await?;
        let cfg = ConfigSet::build(load, &registry);
        let mut inner = Inner {
            next_alarm_id: store::max_alarm_id(pool).await? + 1,
            ..Inner::default()
        };
        for row in store::load_states(pool).await? {
            let Some(kind) = StateKind::from_key(&row.state) else {
                continue;
            };
            inner.tag_states.insert(
                (
                    TagId {
                        station: row.station,
                        index: row.index,
                    },
                    kind,
                ),
                TagState {
                    tag_name: row.tag,
                    until: row.until_ms.and_then(DateTime::from_timestamp_millis),
                    reason: row.reason,
                    user: row.user,
                    since: DateTime::from_timestamp_millis(row.since_ms).unwrap_or_default(),
                },
            );
        }
        let engine = Arc::new(Self {
            pool: pool.clone(),
            registry,
            live,
            bus,
            audit,
            cfg,
            inner: Mutex::new(inner),
        });
        // Shelves that ran out while the service was down.
        engine.tick(Utc::now()).await;
        let weak = Arc::downgrade(&engine);
        tokio::spawn(run_loop(weak, tap));
        Ok(engine)
    }

    // ---- receiving ---------------------------------------------------------------------

    /// Feed one decoded receiver batch (the background task calls this for every tap batch).
    pub async fn process_batch(&self, batch: &SnetSnapshotBatch) {
        let at = batch.received_at;
        let mut inner = self.inner.lock().await;
        inner.batches += 1;
        inner.last_batch_at = Some(at);
        match &batch.block {
            SnetDataBlock::Rdb(RdbBlock::Current(block)) => {
                self.on_current(&mut inner, block, at).await
            }
            SnetDataBlock::Rdb(RdbBlock::Status(block)) if block.kind == StatusKind::Alarm => {
                self.on_alarm_status(&mut inner, block, at).await
            }
            SnetDataBlock::Controller(status) => {
                let station = inner.stations.entry(status.station).or_default();
                station.run_flags = Some(status.run_flags);
                station.main_run = Some(status.main_run);
            }
            _ => {}
        }
    }

    async fn on_current(&self, inner: &mut Inner, block: &CurrentBlock, at: DateTime<Utc>) {
        let station = inner.stations.entry(block.station).or_default();
        station.value_blocks += 1;
        station.last_value_at = Some(at);
        for sample in &block.samples {
            let id = TagId {
                station: sample.address.station,
                index: sample.address.packed_index,
            };
            let Some(cfg) = self.cfg.points.get(&id) else {
                // Not configured: only keep the value if we already track the point.
                if let Some(rt) = inner.points.get_mut(&id) {
                    if let Some(value) = self.sample_value(id, sample.raw) {
                        rt.last_value = Some(value);
                    }
                }
                continue;
            };
            let Some(value) = self.sample_value(id, sample.raw) else {
                continue;
            };
            let controller_station = inner
                .stations
                .get(&id.station)
                .is_some_and(|s| s.controller);
            let rt = inner.points.entry(id).or_default();
            let prev = rt.last_value;
            rt.last_value = Some(value);
            rt.local_bits = cfg.local_eval(rt.local_bits, value, prev);
            if !(controller_station && rt.as_word.is_some()) {
                let bits = rt.local_bits;
                self.set_bits(inner, id, bits, at, "local").await;
            }
        }
    }

    /// Value of a current-value sample according to the point's type; `None` when unusable.
    fn sample_value(&self, id: TagId, raw: u32) -> Option<f64> {
        let value = match self.registry.get(id)?.kind {
            ValueKind::Float => f64::from(f32::from_bits(raw)),
            ValueKind::Int => f64::from(raw as i32),
            ValueKind::Other => return None,
        };
        value.is_finite().then_some(value)
    }

    async fn on_alarm_status(&self, inner: &mut Inner, block: &StatusBlock, at: DateTime<Utc>) {
        let station_id = block.station;
        {
            let station = inner.stations.entry(station_id).or_default();
            station.status_blocks += 1;
            station.last_status_at = Some(at);
        }
        let mut flipped = false;
        let mut touched = Vec::new();
        for sample in &block.samples {
            let id = TagId {
                station: sample.address.station,
                index: sample.address.packed_index,
            };
            let word = sample.raw & BITS_ALL;
            let known = inner.points.contains_key(&id);
            if !known {
                if self.registry.get(id).is_none() {
                    continue;
                }
                if word == 0 {
                    // A point without alarm configuration that is quiet: remember it as
                    // baseline 0 so that its first real alarm is a raise, not a "present".
                    inner.points.insert(
                        id,
                        PointRt {
                            bits: Some(0),
                            as_word: Some(sample.raw),
                            ..PointRt::default()
                        },
                    );
                    continue;
                }
            }
            if word != 0 {
                let station = inner.stations.entry(station_id).or_default();
                if !station.controller {
                    station.controller = true;
                    station.controller_since = Some(at);
                    flipped = true;
                }
            }
            inner.points.entry(id).or_default().as_word = Some(sample.raw);
            touched.push(id);
        }
        if !inner
            .stations
            .get(&station_id)
            .is_some_and(|s| s.controller)
        {
            return;
        }
        let ids: Vec<TagId> = if flipped {
            inner
                .points
                .iter()
                .filter(|(id, rt)| id.station == station_id && rt.as_word.is_some())
                .map(|(id, _)| *id)
                .collect()
        } else {
            touched
        };
        for id in ids {
            let Some(word) = inner.points.get(&id).and_then(|rt| rt.as_word) else {
                continue;
            };
            self.set_bits(inner, id, word & BITS_ALL, at, "controller")
                .await;
        }
    }

    /// Move a point to a new effective status word and raise / return the alarms that changed.
    async fn set_bits(
        &self,
        inner: &mut Inner,
        id: TagId,
        new: u16,
        at: DateTime<Utc>,
        source: &'static str,
    ) {
        let rt = inner.points.entry(id).or_default();
        let old = rt.bits;
        if old == Some(new) {
            return;
        }
        rt.bits = Some(new);
        let new_kinds = kinds_from_bits(new);
        let old_kinds = old.map(kinds_from_bits).unwrap_or_default();
        for kind in new_kinds.iter().filter(|kind| !old_kinds.contains(kind)) {
            self.raise(inner, id, *kind, at, source, old.is_none())
                .await;
        }
        for kind in old_kinds.iter().filter(|kind| !new_kinds.contains(kind)) {
            self.return_alarm(inner, id, *kind, at).await;
        }
    }

    fn live_value(&self, inner: &Inner, id: TagId) -> Option<f64> {
        inner
            .points
            .get(&id)
            .and_then(|rt| rt.last_value)
            .or_else(|| self.live.get(id).map(|live| live.value))
    }

    async fn raise(
        &self,
        inner: &mut Inner,
        id: TagId,
        kind: AlarmKind,
        at: DateTime<Utc>,
        source: &'static str,
        baseline: bool,
    ) {
        if inner.blocked(id) {
            return;
        }
        if inner
            .active
            .values()
            .any(|alarm| alarm.tag == id && alarm.kind == kind && !alarm.returned)
        {
            return;
        }
        let Some(tag) = self.registry.get(id) else {
            return;
        };
        let cfg = self.cfg.points.get(&id);
        let mut acked = false;
        if baseline {
            // Restart: an alarm whose last recorded step was an acknowledge stays acknowledged.
            match store::last_action(&self.pool, id.station, id.index, kind.key()).await {
                Ok(Some(action)) => acked = action == "ack",
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "alarm history lookup failed"),
            }
        }
        let alarm = ActiveAlarm {
            id: inner.next_alarm_id,
            tag: id,
            tag_name: tag.name.clone(),
            kind,
            level: cfg.map_or(0, |cfg| cfg.level),
            returned: false,
            acked,
            raised_at: at,
            returned_at: None,
            acked_at: None,
            acked_by: None,
            value: self.live_value(inner, id),
            limit: cfg.and_then(|cfg| cfg.limit_for(kind)),
            source,
            baseline,
        };
        inner.next_alarm_id += 1;
        let view = self.alarm_view(inner, &alarm);
        let row = EventRow {
            alarm_id: Some(alarm.id),
            at_ms: at.timestamp_millis(),
            tag: alarm.tag_name.clone(),
            station: id.station,
            index: id.index,
            action: if baseline { "present" } else { "raise" },
            kind: Some(kind.key()),
            level: Some(alarm.level),
            value: alarm.value,
            limit: alarm.limit,
            user: None,
            source: Some(source),
            detail: if acked {
                json!({"restored_ack": true})
            } else {
                Value::Null
            },
        };
        inner.active.insert(alarm.id, alarm);
        self.emit(row, Some(view)).await;
    }

    async fn return_alarm(&self, inner: &mut Inner, id: TagId, kind: AlarmKind, at: DateTime<Utc>) {
        let Some(alarm_id) = inner
            .active
            .values()
            .find(|alarm| alarm.tag == id && alarm.kind == kind && !alarm.returned)
            .map(|alarm| alarm.id)
        else {
            return;
        };
        let value = self.live_value(inner, id);
        let alarm = inner.active.get_mut(&alarm_id).expect("alarm just found");
        alarm.returned = true;
        alarm.returned_at = Some(at);
        let row = EventRow {
            alarm_id: Some(alarm.id),
            at_ms: at.timestamp_millis(),
            tag: alarm.tag_name.clone(),
            station: id.station,
            index: id.index,
            action: "return",
            kind: Some(kind.key()),
            level: Some(alarm.level),
            value,
            limit: alarm.limit,
            user: None,
            source: Some(alarm.source),
            detail: Value::Null,
        };
        let acked = alarm.acked;
        if acked {
            inner.active.remove(&alarm_id);
        }
        let view = inner
            .active
            .get(&alarm_id)
            .map(|alarm| self.alarm_view(inner, alarm));
        self.emit(row, view).await;
    }

    /// Persist an event row and publish it on the bus.
    async fn emit(&self, row: EventRow, alarm: Option<Value>) {
        if let Err(error) = store::insert_event(&self.pool, &row).await {
            tracing::warn!(%error, action = row.action, "alarm event could not be stored");
        }
        let mut payload = row.to_json(None);
        payload["alarm"] = alarm.unwrap_or(Value::Null);
        let _ = self.bus.send(HmiEvent::Alarm { payload });
    }

    // ---- time --------------------------------------------------------------------------

    /// Expire shelves that are due. The background task calls this every second.
    pub async fn tick(&self, now: DateTime<Utc>) {
        let mut inner = self.inner.lock().await;
        let due: Vec<(TagId, TagState)> = inner
            .tag_states
            .iter()
            .filter(|((_, kind), state)| {
                *kind == StateKind::Shelved && state.until.is_some_and(|until| until <= now)
            })
            .map(|((id, _), state)| (*id, state.clone()))
            .collect();
        for (id, state) in due {
            if let Err(error) =
                store::delete_state(&self.pool, id.station, id.index, StateKind::Shelved.key())
                    .await
            {
                tracing::warn!(%error, "shelve expiry could not be stored");
            }
            inner.tag_states.remove(&(id, StateKind::Shelved));
            let row = EventRow {
                alarm_id: None,
                at_ms: now.timestamp_millis(),
                tag: state.tag_name,
                station: id.station,
                index: id.index,
                action: "unshelve",
                kind: None,
                level: None,
                value: None,
                limit: None,
                user: Some("system".into()),
                source: None,
                detail: json!({"reason": "expired", "shelved_by": state.user}),
            };
            self.emit(row, None).await;
        }
    }

    // ---- views -------------------------------------------------------------------------

    fn alarm_view(&self, inner: &Inner, alarm: &ActiveAlarm) -> Value {
        let tag = self.registry.get(alarm.tag);
        json!({
            "id": alarm.id,
            "tag": alarm.tag_name,
            "station": alarm.tag.station,
            "index": alarm.tag.index,
            "comment": tag.and_then(|tag| tag.comment.clone()),
            "unit": tag.and_then(|tag| tag.unit.clone()),
            "kind": alarm.kind,
            "kind_zh": alarm.kind.name_zh(),
            "level": alarm.level,
            "level_zh": AlarmLevel::from_code(alarm.level).name_zh(),
            "status": inner.status_of(alarm),
            "returned": alarm.returned,
            "acknowledged": alarm.acked,
            "raised_at": alarm.raised_at,
            "returned_at": alarm.returned_at,
            "acked_at": alarm.acked_at,
            "acked_by": alarm.acked_by,
            "value": alarm.value,
            "limit": alarm.limit,
            "current_value": self.live_value(inner, alarm.tag),
            "source": alarm.source,
            "baseline": alarm.baseline,
        })
    }

    /// Active alarms, unacknowledged first, then by level (highest first), then newest first.
    pub async fn active(&self, filter: &ActiveFilter) -> Value {
        let inner = self.inner.lock().await;
        let mut counts = json!({
            "active_unacknowledged": 0, "active_acknowledged": 0,
            "returned_unacknowledged": 0, "shelved": 0,
        });
        let mut picked: Vec<&ActiveAlarm> = Vec::new();
        for alarm in inner.active.values() {
            let status = inner.status_of(alarm);
            let count = counts[status].as_u64().unwrap_or(0) + 1;
            counts[status] = json!(count);
            if status == "shelved" && !filter.include_shelved && filter.status.is_none() {
                continue;
            }
            if filter
                .status
                .as_deref()
                .is_some_and(|wanted| wanted != status)
            {
                continue;
            }
            if filter
                .tag
                .as_deref()
                .is_some_and(|tag| !alarm.tag_name.eq_ignore_ascii_case(tag))
            {
                continue;
            }
            picked.push(alarm);
        }
        picked.sort_by(|a, b| {
            (
                a.acked,
                std::cmp::Reverse(a.level),
                std::cmp::Reverse(a.raised_at),
                std::cmp::Reverse(a.id),
            )
                .cmp(&(
                    b.acked,
                    std::cmp::Reverse(b.level),
                    std::cmp::Reverse(b.raised_at),
                    std::cmp::Reverse(b.id),
                ))
        });
        let alarms: Vec<Value> = picked
            .into_iter()
            .map(|alarm| self.alarm_view(&inner, alarm))
            .collect();
        json!({"count": alarms.len(), "counts": counts, "alarms": alarms})
    }

    pub async fn history(&self, query: &HistoryQuery) -> Result<Value, ApiError> {
        let rows = store::query_history(&self.pool, query).await?;
        Ok(json!({"count": rows.len(), "events": rows}))
    }

    /// Alarm configuration of one tag, or of every configured point.
    pub fn config(&self, tag: Option<&str>) -> Result<Value, ApiError> {
        match tag {
            Some(name) => {
                let tag = self
                    .registry
                    .by_name(name)
                    .ok_or_else(|| ApiError::not_found(format!("unknown tag {name}")))?;
                Ok(self.cfg.points.get(&tag.id).map_or_else(
                    || {
                        json!({
                            "tag": tag.name, "station": tag.id.station, "index": tag.id.index,
                            "enabled": false,
                        })
                    },
                    |cfg| cfg.to_json(tag),
                ))
            }
            None => {
                let mut ids: Vec<&TagId> = self.cfg.points.keys().collect();
                ids.sort();
                let items: Vec<Value> = ids
                    .into_iter()
                    .filter_map(|id| Some(self.cfg.points[id].to_json(self.registry.get(*id)?)))
                    .collect();
                Ok(json!({"count": items.len(), "points": items}))
            }
        }
    }

    /// The tag-level states: shelved, suppressed, out of service.
    pub async fn tag_states(&self) -> Value {
        let inner = self.inner.lock().await;
        let mut items: Vec<Value> = inner
            .tag_states
            .iter()
            .map(|((id, kind), state)| state_view(*id, *kind, state))
            .collect();
        items.sort_by_key(|item| item["tag"].as_str().map(str::to_owned));
        json!({"count": items.len(), "states": items})
    }

    pub async fn status(&self) -> Value {
        let inner = self.inner.lock().await;
        let stations: Vec<Value> = inner
            .stations
            .iter()
            .map(|(station, info)| {
                let (mode, reason) = if info.controller {
                    (
                        "controller",
                        "non-zero alarm status words received from the controller; points with a status word follow the controller",
                    )
                } else if info.status_blocks > 0 {
                    (
                        "local",
                        "alarm status words are all zero (controller not computing alarms, or no alarm yet): evaluating alarm.db limits on live values",
                    )
                } else {
                    (
                        "local",
                        "no alarm status blocks received from this station: evaluating alarm.db limits on live values",
                    )
                };
                json!({
                    "station": station,
                    "mode": mode,
                    "reason": reason,
                    "controller_since": info.controller_since,
                    "alarm_status_blocks": info.status_blocks,
                    "value_blocks": info.value_blocks,
                    "last_status_at": info.last_status_at,
                    "last_value_at": info.last_value_at,
                    "run_flags": info.run_flags,
                    "main_run": info.main_run,
                })
            })
            .collect();
        let count_status = |wanted: &str| {
            inner
                .active
                .values()
                .filter(|alarm| inner.status_of(alarm) == wanted)
                .count()
        };
        let count_state = |kind: StateKind| {
            inner
                .tag_states
                .keys()
                .filter(|(_, state)| *state == kind)
                .count()
        };
        json!({
            "path": "auto",
            "path_note": "The vendor station chooses by a controller run-function bit 0 that is not decoded here; this engine treats a station as controller-computed once a non-zero alarm status word has been seen from it, and evaluates every other configured point locally from alarm.db.",
            "controller_flag_decoded": false,
            "stations": stations,
            "config": {
                "loaded": self.cfg.path.is_some() && self.cfg.note.is_none(),
                "path": self.cfg.path,
                "note": self.cfg.note,
                "records": self.cfg.records,
                "points": self.cfg.points.len(),
                "unregistered_records": self.cfg.unregistered,
            },
            "alarms": {
                "active_unacknowledged": count_status("active_unacknowledged"),
                "active_acknowledged": count_status("active_acknowledged"),
                "returned_unacknowledged": count_status("returned_unacknowledged"),
                "shelved": count_status("shelved"),
            },
            "tags": {
                "shelved": count_state(StateKind::Shelved),
                "suppressed": count_state(StateKind::Suppressed),
                "out_of_service": count_state(StateKind::OutOfService),
            },
            "receiver": {"batches": inner.batches, "last_batch_at": inner.last_batch_at},
        })
    }

    // ---- user actions (all audited; an audit failure fails the action) ------------------

    async fn audit_action(
        &self,
        user: &str,
        action: &str,
        target: Option<String>,
        detail: Value,
    ) -> Result<(), ApiError> {
        self.audit
            .record(AuditEntry {
                at: Utc::now(),
                user: user.to_owned(),
                action: action.to_owned(),
                target,
                detail,
                result: "ok".into(),
            })
            .await
    }

    /// Acknowledge one alarm. An active alarm stays listed as acknowledged; a returned one
    /// leaves the list.
    pub async fn ack(&self, user: &str, alarm_id: u64) -> Result<(AckResult, Value), ApiError> {
        let mut inner = self.inner.lock().await;
        let alarm = inner
            .active
            .get(&alarm_id)
            .ok_or_else(|| ApiError::not_found(format!("no such alarm {alarm_id}")))?;
        if inner.shelved(alarm.tag) {
            return Err(ApiError::conflict("alarm is shelved; unshelve it first"));
        }
        if alarm.acked {
            return Err(ApiError::conflict("alarm is already acknowledged"));
        }
        let (tag_name, kind) = (alarm.tag_name.clone(), alarm.kind);
        self.audit_action(
            user,
            "alarm.ack",
            Some(tag_name),
            json!({"alarm_ids": [alarm_id], "kind": kind.key()}),
        )
        .await?;
        Ok(self.apply_ack(&mut inner, user, alarm_id, Utc::now()).await)
    }

    /// Acknowledge several alarms with one audit record. Alarms that cannot be acknowledged are
    /// reported in `skipped` (unknown id, shelved, already acknowledged).
    pub async fn ack_many(&self, user: &str, ids: &[u64]) -> Result<Value, ApiError> {
        let mut inner = self.inner.lock().await;
        let mut accept: Vec<u64> = Vec::new();
        let mut skipped: Vec<Value> = Vec::new();
        for &id in ids {
            let reason = match inner.active.get(&id) {
                _ if accept.contains(&id) => Some("duplicate id"),
                None => Some("not found"),
                Some(alarm) if inner.shelved(alarm.tag) => Some("shelved"),
                Some(alarm) if alarm.acked => Some("already acknowledged"),
                Some(_) => None,
            };
            match reason {
                Some(reason) => skipped.push(json!({"id": id, "reason": reason})),
                None => accept.push(id),
            }
        }
        if !accept.is_empty() {
            let tags: Vec<&str> = accept
                .iter()
                .filter_map(|id| inner.active.get(id).map(|alarm| alarm.tag_name.as_str()))
                .collect();
            self.audit_action(
                user,
                "alarm.ack",
                Some(tags.join(",")),
                json!({"alarm_ids": accept}),
            )
            .await?;
        }
        let now = Utc::now();
        let mut acked = Vec::new();
        for id in accept {
            self.apply_ack(&mut inner, user, id, now).await;
            acked.push(id);
        }
        Ok(json!({"acknowledged": acked, "skipped": skipped}))
    }

    async fn apply_ack(
        &self,
        inner: &mut Inner,
        user: &str,
        alarm_id: u64,
        now: DateTime<Utc>,
    ) -> (AckResult, Value) {
        let alarm = inner.active.get_mut(&alarm_id).expect("checked by caller");
        alarm.acked = true;
        alarm.acked_at = Some(now);
        alarm.acked_by = Some(user.to_owned());
        let result = if alarm.returned {
            AckResult::Cleared
        } else {
            AckResult::Acknowledged
        };
        let row = EventRow {
            alarm_id: Some(alarm.id),
            at_ms: now.timestamp_millis(),
            tag: alarm.tag_name.clone(),
            station: alarm.tag.station,
            index: alarm.tag.index,
            action: "ack",
            kind: Some(alarm.kind.key()),
            level: Some(alarm.level),
            value: alarm.value,
            limit: alarm.limit,
            user: Some(user.to_owned()),
            source: Some(alarm.source),
            detail: Value::Null,
        };
        let view = self.alarm_view(inner, inner.active.get(&alarm_id).expect("present"));
        if result == AckResult::Cleared {
            inner.active.remove(&alarm_id);
        }
        self.emit(row, Some(view.clone())).await;
        (result, view)
    }

    fn resolve_tag(&self, name: &str) -> Result<&Tag, ApiError> {
        self.registry
            .by_name(name)
            .ok_or_else(|| ApiError::not_found(format!("unknown tag {name}")))
    }

    async fn set_tag_state(
        &self,
        user: &str,
        tag_name: &str,
        kind: StateKind,
        minutes: Option<u32>,
        reason: &str,
    ) -> Result<Value, ApiError> {
        let tag = self.resolve_tag(tag_name)?;
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(ApiError::bad_request("a reason is required"));
        }
        let now = Utc::now();
        let until = match (kind, minutes) {
            (StateKind::Shelved, Some(minutes)) if (1..=MAX_SHELVE_MINUTES).contains(&minutes) => {
                Some(now + Duration::minutes(i64::from(minutes)))
            }
            (StateKind::Shelved, _) => {
                return Err(ApiError::bad_request(format!(
                    "minutes must be between 1 and {MAX_SHELVE_MINUTES}"
                )))
            }
            _ => None,
        };
        let mut inner = self.inner.lock().await;
        self.audit_action(
            user,
            &format!("alarm.{}", kind.set_action()),
            Some(tag.name.clone()),
            json!({"reason": reason, "minutes": minutes, "until": until}),
        )
        .await?;
        store::upsert_state(
            &self.pool,
            &StateRow {
                station: tag.id.station,
                index: tag.id.index,
                state: kind.key().into(),
                tag: tag.name.clone(),
                until_ms: until.map(|at| at.timestamp_millis()),
                reason: reason.into(),
                user: user.into(),
                since_ms: now.timestamp_millis(),
            },
        )
        .await?;
        let state = TagState {
            tag_name: tag.name.clone(),
            until,
            reason: reason.into(),
            user: user.into(),
            since: now,
        };
        let view = state_view(tag.id, kind, &state);
        inner.tag_states.insert((tag.id, kind), state);
        // Suppressed / out-of-service points drop their listed alarms (the vendor cuts them);
        // shelved ones stay, hidden.
        let mut removed = Vec::new();
        if kind != StateKind::Shelved {
            let ids: Vec<u64> = inner
                .active
                .values()
                .filter(|alarm| alarm.tag == tag.id)
                .map(|alarm| alarm.id)
                .collect();
            for id in ids {
                if let Some(alarm) = inner.active.remove(&id) {
                    removed.push(alarm);
                }
            }
        }
        self.emit(
            EventRow {
                alarm_id: None,
                at_ms: now.timestamp_millis(),
                tag: tag.name.clone(),
                station: tag.id.station,
                index: tag.id.index,
                action: kind.set_action(),
                kind: None,
                level: None,
                value: None,
                limit: None,
                user: Some(user.into()),
                source: None,
                detail: json!({"reason": reason, "minutes": minutes, "until": until}),
            },
            None,
        )
        .await;
        for alarm in removed {
            self.emit(
                EventRow {
                    alarm_id: Some(alarm.id),
                    at_ms: now.timestamp_millis(),
                    tag: alarm.tag_name,
                    station: alarm.tag.station,
                    index: alarm.tag.index,
                    action: "removed",
                    kind: Some(alarm.kind.key()),
                    level: Some(alarm.level),
                    value: alarm.value,
                    limit: alarm.limit,
                    user: Some(user.into()),
                    source: Some(alarm.source),
                    detail: json!({"by": kind.set_action()}),
                },
                None,
            )
            .await;
        }
        Ok(view)
    }

    async fn clear_tag_state(
        &self,
        user: &str,
        tag_name: &str,
        kind: StateKind,
        reason: &str,
    ) -> Result<Value, ApiError> {
        let tag = self.resolve_tag(tag_name)?;
        let mut inner = self.inner.lock().await;
        let Some(state) = inner.tag_states.get(&(tag.id, kind)) else {
            return Err(ApiError::conflict(format!(
                "{} is not {}",
                tag.name,
                kind.key()
            )));
        };
        let view = state_view(tag.id, kind, state);
        let reason = reason.trim();
        self.audit_action(
            user,
            &format!("alarm.{}", kind.clear_action()),
            Some(tag.name.clone()),
            json!({"reason": reason}),
        )
        .await?;
        store::delete_state(&self.pool, tag.id.station, tag.id.index, kind.key()).await?;
        inner.tag_states.remove(&(tag.id, kind));
        self.emit(
            EventRow {
                alarm_id: None,
                at_ms: Utc::now().timestamp_millis(),
                tag: tag.name.clone(),
                station: tag.id.station,
                index: tag.id.index,
                action: kind.clear_action(),
                kind: None,
                level: None,
                value: None,
                limit: None,
                user: Some(user.into()),
                source: None,
                detail: json!({"reason": reason}),
            },
            None,
        )
        .await;
        Ok(view)
    }

    /// Hide a tag's alarms for `minutes` (1..=10080); they come back when it runs out.
    pub async fn shelve(
        &self,
        user: &str,
        tag: &str,
        minutes: u32,
        reason: &str,
    ) -> Result<Value, ApiError> {
        self.set_tag_state(user, tag, StateKind::Shelved, Some(minutes), reason)
            .await
    }

    pub async fn unshelve(&self, user: &str, tag: &str, reason: &str) -> Result<Value, ApiError> {
        self.clear_tag_state(user, tag, StateKind::Shelved, reason)
            .await
    }

    /// 报警切除: the point raises no alarms until it is lifted; current ones leave the list.
    pub async fn suppress(&self, user: &str, tag: &str, reason: &str) -> Result<Value, ApiError> {
        self.set_tag_state(user, tag, StateKind::Suppressed, None, reason)
            .await
    }

    pub async fn unsuppress(&self, user: &str, tag: &str, reason: &str) -> Result<Value, ApiError> {
        self.clear_tag_state(user, tag, StateKind::Suppressed, reason)
            .await
    }

    /// 停用 (OOSRV): like [`AlarmEngine::suppress`], kept as a separate list as in the vendor system.
    pub async fn out_of_service(
        &self,
        user: &str,
        tag: &str,
        reason: &str,
    ) -> Result<Value, ApiError> {
        self.set_tag_state(user, tag, StateKind::OutOfService, None, reason)
            .await
    }

    pub async fn in_service(&self, user: &str, tag: &str, reason: &str) -> Result<Value, ApiError> {
        self.clear_tag_state(user, tag, StateKind::OutOfService, reason)
            .await
    }
}

fn state_view(id: TagId, kind: StateKind, state: &TagState) -> Value {
    json!({
        "tag": state.tag_name,
        "station": id.station,
        "index": id.index,
        "state": kind.key(),
        "until": state.until,
        "reason": state.reason,
        "user": state.user,
        "since": state.since,
    })
}

/// Background task: feed tap batches to the engine and expire shelves. Ends when the engine
/// is dropped.
async fn run_loop(
    weak: std::sync::Weak<AlarmEngine>,
    mut rx: Option<broadcast::Receiver<Arc<SnetSnapshotBatch>>>,
) {
    enum Event {
        Batch(Arc<SnetSnapshotBatch>),
        Tick,
        Skip,
    }
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let event = tokio::select! {
            message = async {
                match rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => match message {
                Ok(batch) => Event::Batch(batch),
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "alarm engine lagged behind the receiver tap");
                    Event::Skip
                }
                Err(broadcast::error::RecvError::Closed) => {
                    rx = None;
                    Event::Skip
                }
            },
            _ = ticker.tick() => Event::Tick,
        };
        let Some(engine) = weak.upgrade() else {
            return;
        };
        match event {
            Event::Batch(batch) => engine.process_batch(&batch).await,
            Event::Tick => engine.tick(Utc::now()).await,
            Event::Skip => {}
        }
    }
}
