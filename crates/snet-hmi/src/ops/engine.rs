//! The operation engine: validation, the pending-operation table, and execution.
//!
//! Safety properties (see the integration tests):
//!
//! * the controller is only ever touched through [`PointWriter`], and only after `commit`;
//! * nothing is sent when the writer is absent or `!enabled()`;
//! * `commit` needs the creator's session, a non-expired pending op, and (for `reenter`
//!   operations) the same value again; a pending op runs at most once;
//! * the audit record "before" must be stored first, otherwise nothing is written;
//! * once a commit started it is run in its own task, so a client that disconnects cannot
//!   abandon a pulse between its `1` and its `0`.

use super::inventory::{target_kind_name, Inventory};
use super::model::{
    check_tag_value, kind_capability, kind_from_name, kind_name, operation_id, Confirm, Pending,
    Plan, PlannedStep, StepAction, DEFAULT_PULSE_MS, DELAY_UNIT_MS, MAX_FORCE_SECONDS,
    MAX_PULSE_MS, MAX_REENTER_MISSES, MIN_PULSE_MS,
};
use super::store;
use crate::core::{
    ApiError, AuditEntry, AuditSink, Capability, EventBus, HmiEvent, LiveSource, OpRequest,
    PointWriter, Principal, Tag, TagId, TagRegistry,
};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use snet_apu::faceplate::{
    FaceplateInventory, FaceplateTarget, Operation, PinBinding, PointAttribute, PointRef,
    Precondition, StepValue,
};
use sqlx::SqlitePool;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Everything an engine needs; tests build it with fakes.
pub struct EngineParts {
    pub pool: SqlitePool,
    pub registry: Arc<TagRegistry>,
    pub live: Arc<dyn LiveSource>,
    pub bus: EventBus,
    pub audit: Arc<dyn AuditSink>,
    /// `None` = the server cannot write at all.
    pub writer: Option<Arc<dyn PointWriter>>,
    pub inventory: FaceplateInventory,
    /// How long a prepared operation stays committable (60 s in production).
    pub ttl: Duration,
}

pub const DEFAULT_TTL: Duration = Duration::from_secs(60);
const MAX_PENDING: usize = 256;
const MAX_PENDING_PER_USER: usize = 32;

/// Result of `prepare`.
#[derive(Clone, Debug, Serialize)]
pub struct Prepared {
    pub op_id: String,
    pub target: String,
    pub operation: String,
    pub label: String,
    pub summary: String,
    pub capability: Capability,
    pub confirm: Confirm,
    pub steps: Vec<PlannedStep>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StepReport {
    pub index: usize,
    pub tag: String,
    pub pin: Option<String>,
    pub description: String,
    /// The value actually sent (relative steps resolve it at execution time).
    pub value: Option<f64>,
    /// `ok`, `failed` or `skipped` (an earlier step failed).
    pub state: &'static str,
    pub status: Option<u8>,
    pub detail: String,
    pub error: Option<String>,
    pub pulse_reset: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommitReport {
    pub op_id: String,
    pub target: String,
    pub operation: String,
    pub ok: bool,
    pub state: &'static str,
    pub steps: Vec<StepReport>,
    /// The `0` that ends a pulse did not go out: the point may be left at `1`.
    pub pulse_reset_failed: bool,
    pub error: Option<String>,
    /// The audit record after the execution could not be stored.
    pub audit_warning: Option<String>,
}

/// Held while an operation runs; releases the exclusion keys when dropped.
pub struct BusyGuard {
    busy: Arc<Mutex<HashSet<String>>>,
    keys: Vec<String>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let mut busy = lock(&self.busy);
        for key in &self.keys {
            busy.remove(key);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct OpsEngine {
    pool: SqlitePool,
    registry: Arc<TagRegistry>,
    live: Arc<dyn LiveSource>,
    bus: EventBus,
    audit: Arc<dyn AuditSink>,
    writer: Option<Arc<dyn PointWriter>>,
    inventory: Inventory,
    ttl: Duration,
    pending: Mutex<HashMap<Uuid, Pending>>,
    busy: Arc<Mutex<HashSet<String>>>,
}

fn unavailable(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, "operation_unavailable", message)
}

fn out_of_range(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "out_of_range", message)
}

impl OpsEngine {
    pub fn new(parts: EngineParts) -> Arc<Self> {
        Arc::new(Self {
            pool: parts.pool,
            registry: parts.registry,
            live: parts.live,
            bus: parts.bus,
            audit: parts.audit,
            writer: parts.writer,
            inventory: Inventory::new(parts.inventory),
            ttl: parts.ttl,
            pending: Mutex::new(HashMap::new()),
            busy: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    pub fn writes_enabled(&self) -> bool {
        self.writer.as_ref().is_some_and(|writer| writer.enabled())
    }

    fn emit(&self, event: &str, mut payload: Value) {
        if let Value::Object(map) = &mut payload {
            map.insert("event".into(), json!(event));
            map.insert("at".into(), json!(Utc::now()));
        }
        // No receivers is fine.
        let _ = self.bus.send(HmiEvent::Operation { payload });
    }

    // -----------------------------------------------------------------------------------
    // Symbols and points
    // -----------------------------------------------------------------------------------

    /// The record point behind a pin reference of a block. Fails closed: a name that does not
    /// match the point number, or an ambiguous number, resolves to nothing.
    pub fn resolve_point(&self, point: &PointRef) -> Option<TagId> {
        if let Some(name) = point.tag.as_deref() {
            let tag = self.registry.by_name(name)?;
            return (tag.id.index == point.point).then_some(tag.id);
        }
        let exact = TagId {
            station: point.station,
            index: point.point,
        };
        if self.registry.get(exact).is_some() {
            return Some(exact);
        }
        let mut same_index = self
            .registry
            .all()
            .iter()
            .filter(|tag| tag.id.index == point.point);
        match (same_index.next(), same_index.next()) {
            (Some(tag), None) => Some(tag.id),
            _ => None,
        }
    }

    /// `S0_<program hex>_<block>.<PIN>` → the record point a write to that pin is delivered to.
    pub fn resolve_pin(&self, symbol: &str) -> Option<TagId> {
        let (key, pin) = symbol.trim().split_once('.')?;
        let target = self.inventory.target(key)?;
        let pin = target
            .pins
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(pin.trim()))?;
        let (point, _via) = pin.delivery_point().ok()?;
        self.resolve_point(point)
    }

    /// Read resolution (picture display): a pin bound to a record point — input or output —
    /// reads that point; otherwise the write resolution ([`OpsEngine::resolve_pin`]).
    pub fn resolve_pin_for_read(&self, symbol: &str) -> Option<TagId> {
        let (key, pin_name) = symbol.trim().split_once('.')?;
        let target = self.inventory.target(key)?;
        let pin = target
            .pins
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(pin_name.trim()))?;
        match &pin.binding {
            snet_apu::faceplate::PinBinding::Point(point) => self.resolve_point(point),
            _ => self.resolve_pin(symbol),
        }
    }

    /// The constant on a pin (`DOT = 3`, `MDL = 0` …), for display.
    pub fn pin_constant(&self, symbol: &str) -> Option<f64> {
        let (key, pin_name) = symbol.trim().split_once('.')?;
        let target = self.inventory.target(key)?;
        let pin = target
            .pins
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(pin_name.trim()))?;
        match &pin.binding {
            snet_apu::faceplate::PinBinding::Constant { value } => *value,
            _ => None,
        }
    }

    fn find_tag(&self, name: &str) -> Result<&Tag, ApiError> {
        if let Some(tag) = self.registry.by_name(name) {
            return Ok(tag);
        }
        self.resolve_pin(name)
            .and_then(|id| self.registry.get(id))
            .ok_or_else(|| ApiError::not_found(format!("unknown tag {name}")))
    }

    // -----------------------------------------------------------------------------------
    // Faceplates
    // -----------------------------------------------------------------------------------

    fn blocked_reasons(&self, target: &FaceplateTarget, operation: &Operation) -> Vec<String> {
        let mut reasons = operation.blocked_by.clone();
        if reasons.is_empty() && operation.steps.is_empty() {
            reasons.push("operation has no write steps".into());
        }
        for step in &operation.steps {
            if step.attribute != PointAttribute::Value {
                reasons.push(format!(
                    "{}: only the real-time value (attribute 0) is written",
                    step.pin
                ));
            }
            if self.resolve_point(&step.point).is_none() {
                reasons.push(format!(
                    "{}: the bound point is not in the tag registry",
                    step.pin
                ));
            }
            if target.pin(&step.pin).is_some_and(|pin| pin.negated) {
                reasons.push(format!(
                    "{}: negated pin (the record holds the inverse); not offered by the HMI",
                    step.pin
                ));
            }
        }
        reasons.dedup();
        reasons
    }

    fn live_json(&self, id: Option<TagId>) -> Value {
        id.and_then(|id| self.live.get(id))
            .and_then(|value| serde_json::to_value(value).ok())
            .unwrap_or(Value::Null)
    }

    fn live_value(&self, id: Option<TagId>) -> Option<f64> {
        id.and_then(|id| self.live.get(id)).map(|value| value.value)
    }

    fn summary_json(&self, target: &FaceplateTarget) -> Value {
        let available: Vec<String> = target
            .operations
            .iter()
            .filter(|operation| self.blocked_reasons(target, operation).is_empty())
            .map(operation_id)
            .collect();
        json!({
            "key": target.popup_symbol(),
            "kind": target_kind_name(target.kind),
            "program": target.program,
            "program_number": target.program_number,
            "block": target.block,
            "label": target.label,
            "function_block": target.function_block,
            "primary_tag": target.primary_tag,
            "vendor_supported": target.faceplate.supported,
            "bindable": target.faceplate.bindable,
            "issues": target.faceplate.issues,
            "operations": available,
        })
    }

    /// `GET /faceplates`.
    pub fn list(&self, kind: Option<&str>, query: Option<&str>, limit: usize) -> Vec<Value> {
        // Accept the CLI spellings (`snet apu faceplates --kind`) as aliases of the kind names.
        let kind = kind.map(|kind| match kind.trim().to_ascii_lowercase().as_str() {
            "pid" => "pid1".to_owned(),
            "motor" => "motor_block".to_owned(),
            "valve" => "valve_block".to_owned(),
            other => other.to_owned(),
        });
        let query = query
            .map(|query| query.trim().to_lowercase())
            .filter(|query| !query.is_empty());
        self.inventory
            .targets()
            .iter()
            .filter(|target| {
                kind.as_deref()
                    .is_none_or(|kind| kind == target_kind_name(target.kind))
            })
            .filter(|target| {
                let Some(query) = &query else { return true };
                let mut haystack = vec![
                    target.popup_symbol(),
                    target.program.clone(),
                    target.label.clone(),
                    target.function_block.clone().unwrap_or_default(),
                    target.primary_tag.clone().unwrap_or_default(),
                ];
                for pin in &target.pins {
                    if let Some(point) = bound_point(&pin.binding) {
                        haystack.extend(point.tag.clone());
                        haystack.extend(point.comment.clone());
                    }
                }
                haystack
                    .iter()
                    .any(|text| text.to_lowercase().contains(query))
            })
            .take(limit)
            .map(|target| self.summary_json(target))
            .collect()
    }

    /// `GET /faceplates/{key}`: pins with bindings and live values, operations with availability.
    pub fn detail(&self, key: &str) -> Option<Value> {
        let target = self.inventory.target(key)?;
        let pins: Vec<Value> = target
            .pins
            .iter()
            .map(|pin| {
                let point = bound_point(&pin.binding);
                let id = point.and_then(|point| self.resolve_point(point));
                let tag = id.and_then(|id| self.registry.get(id));
                let writable =
                    !pin.output && !pin.negated && pin.delivery_point().is_ok() && id.is_some();
                json!({
                    "name": pin.name,
                    "index": pin.index,
                    "output": pin.output,
                    "struct_pin": pin.struct_pin,
                    "negated": pin.negated,
                    "binding": pin.binding,
                    "tag": tag.map(|tag| tag.name.clone()),
                    "tag_id": id,
                    "unit": tag.and_then(|tag| tag.unit.clone()),
                    "range": tag.and_then(|tag| tag.range),
                    "live": self.live_json(id),
                    "writable": writable,
                })
            })
            .collect();
        let operations: Vec<Value> = target
            .operations
            .iter()
            .map(|operation| self.operation_json(target, operation))
            .collect();
        let mut value = self.summary_json(target);
        if let Value::Object(map) = &mut value {
            map.insert("faceplate".into(), json!(target.faceplate));
            map.insert("unmapped".into(), json!(target.unmapped));
            map.insert("writes_enabled".into(), json!(self.writes_enabled()));
            map.insert("pins".into(), Value::Array(pins));
            map.insert("operations".into(), Value::Array(operations));
        }
        Some(value)
    }

    fn operation_json(&self, target: &FaceplateTarget, operation: &Operation) -> Value {
        let blocked = self.blocked_reasons(target, operation);
        let available = blocked.is_empty();
        let mut operand = Value::Null;
        let steps: Vec<Value> = operation
            .steps
            .iter()
            .map(|step| {
                let id = self.resolve_point(&step.point);
                let tag = id.and_then(|id| self.registry.get(id));
                if let StepValue::Operand { name, min, max } = &step.value {
                    operand = json!({
                        "name": name, "min": min, "max": max,
                        "tag_range": tag.and_then(|tag| tag.range),
                        "kind": tag.map(|tag| tag.kind),
                    });
                }
                json!({
                    "pin": step.pin,
                    "tag": tag.map(|tag| tag.name.clone()).or_else(|| step.point.tag.clone()),
                    "tag_id": id,
                    "value": step.value,
                    "delay_ms": step.delay_before.map(|delay| u64::from(delay.0) * DELAY_UNIT_MS),
                    "via": step.via,
                })
            })
            .collect();
        let requires: Vec<Value> = operation
            .requires
            .iter()
            .map(|requirement| match requirement {
                Precondition::PinEquals { pin, value } => {
                    let id = target
                        .pin(pin)
                        .and_then(|pin| bound_point(&pin.binding))
                        .and_then(|point| self.resolve_point(point));
                    let current = self.live_value(id);
                    json!({
                        "type": "pin_equals",
                        "pin": pin,
                        "value": value,
                        "current": current,
                        "met": current.map(|current| (current - value).abs() < 0.5),
                        "enforced": false,
                    })
                }
                Precondition::FunctionZone { index, name } => json!({
                    "type": "function_zone", "index": index, "name": name, "enforced": false,
                }),
            })
            .collect();
        json!({
            "id": operation_id(operation),
            "kind": kind_name(operation.kind),
            "label": operation.label,
            "origin": operation.origin,
            "capability": kind_capability(operation.kind),
            "confirm": Confirm::Ack,
            "available": available,
            "writable_now": available && self.writes_enabled(),
            "blocked_by": blocked,
            "operand": operand,
            "steps": steps,
            "requires": requires,
            "notes": operation.notes,
        })
    }

    // -----------------------------------------------------------------------------------
    // Prepare
    // -----------------------------------------------------------------------------------

    /// Validate a request and store it as a pending operation. Writes nothing.
    pub async fn prepare(
        &self,
        principal: &Principal,
        request: &OpRequest,
    ) -> Result<Prepared, ApiError> {
        principal.require_session()?;
        let plan = match request.operation.trim() {
            "write" => self.plan_write(principal, request)?,
            "pulse" => self.plan_pulse(principal, request)?,
            "force" | "release" => {
                return Err(ApiError::bad_request(
                    "force and release are prepared with POST /ops/force and /ops/release",
                ))
            }
            other => self.plan_faceplate(principal, request, other)?,
        };
        self.store_plan(principal, plan, request.origin.clone())
            .await
    }

    /// `POST /ops/force`.
    pub async fn prepare_force(
        &self,
        principal: &Principal,
        tag: &str,
        value: f64,
        seconds: u32,
        origin: Option<String>,
    ) -> Result<Prepared, ApiError> {
        principal.require_session()?;
        principal.require(Capability::PointForce)?;
        let tag = self.find_tag(tag)?;
        if seconds == 0 || seconds > MAX_FORCE_SECONDS {
            return Err(out_of_range(format!(
                "force duration must be 1..={MAX_FORCE_SECONDS} seconds"
            )));
        }
        check_tag_value(tag, value, true).map_err(out_of_range)?;
        let step = PlannedStep {
            pin: None,
            tag: tag.name.clone(),
            tag_id: tag.id,
            action: StepAction::Force { value, seconds },
            delay_ms: 0,
            via: None,
            pulse_reset: false,
        };
        let plan = Plan {
            target: tag.name.clone(),
            operation: "force".into(),
            label: format!("Force {}", tag.name),
            capability: Capability::PointForce,
            confirm: Confirm::Reenter,
            value: Some(value),
            summary: step.describe(),
            steps: vec![step],
        };
        self.store_plan(principal, plan, origin).await
    }

    /// `POST /ops/release`.
    pub async fn prepare_release(
        &self,
        principal: &Principal,
        tag: &str,
        origin: Option<String>,
    ) -> Result<Prepared, ApiError> {
        principal.require_session()?;
        principal.require(Capability::PointForce)?;
        let tag = self.find_tag(tag)?;
        let step = PlannedStep {
            pin: None,
            tag: tag.name.clone(),
            tag_id: tag.id,
            action: StepAction::Release,
            delay_ms: 0,
            via: None,
            pulse_reset: false,
        };
        let plan = Plan {
            target: tag.name.clone(),
            operation: "release".into(),
            label: format!("Release force on {}", tag.name),
            capability: Capability::PointForce,
            confirm: Confirm::Ack,
            value: None,
            summary: step.describe(),
            steps: vec![step],
        };
        self.store_plan(principal, plan, origin).await
    }

    fn plan_write(&self, principal: &Principal, request: &OpRequest) -> Result<Plan, ApiError> {
        principal.require(Capability::PointWrite)?;
        let tag = self.find_tag(&request.target)?;
        if request.pulse_ms.is_some() {
            return Err(ApiError::bad_request("pulse_ms only applies to pulse"));
        }
        let value = request
            .value
            .ok_or_else(|| ApiError::bad_request("write needs a value"))?;
        check_tag_value(tag, value, true).map_err(out_of_range)?;
        let step = PlannedStep {
            pin: None,
            tag: tag.name.clone(),
            tag_id: tag.id,
            action: StepAction::Write { value },
            delay_ms: 0,
            via: None,
            pulse_reset: false,
        };
        Ok(Plan {
            target: tag.name.clone(),
            operation: "write".into(),
            label: format!("Write {}", tag.name),
            capability: Capability::PointWrite,
            confirm: Confirm::Reenter,
            value: Some(value),
            summary: step.describe(),
            steps: vec![step],
        })
    }

    fn plan_pulse(&self, principal: &Principal, request: &OpRequest) -> Result<Plan, ApiError> {
        principal.require(Capability::PointWrite)?;
        let tag = self.find_tag(&request.target)?;
        if request.value.is_some() {
            return Err(ApiError::bad_request(
                "pulse takes no value (it writes 1 then 0)",
            ));
        }
        let pulse_ms = request.pulse_ms.unwrap_or(DEFAULT_PULSE_MS);
        if !(MIN_PULSE_MS..=MAX_PULSE_MS).contains(&pulse_ms) {
            return Err(out_of_range(format!(
                "pulse_ms must be {MIN_PULSE_MS}..={MAX_PULSE_MS}"
            )));
        }
        for value in [1.0, 0.0] {
            check_tag_value(tag, value, true).map_err(out_of_range)?;
        }
        let make = |value: f64, delay_ms: u64, pulse_reset: bool| PlannedStep {
            pin: None,
            tag: tag.name.clone(),
            tag_id: tag.id,
            action: StepAction::Write { value },
            delay_ms,
            via: None,
            pulse_reset,
        };
        let steps = vec![make(1.0, 0, false), make(0.0, pulse_ms, true)];
        Ok(Plan {
            target: tag.name.clone(),
            operation: "pulse".into(),
            label: format!("Pulse {}", tag.name),
            capability: Capability::PointWrite,
            confirm: Confirm::Ack,
            value: None,
            summary: join_steps(&steps),
            steps,
        })
    }

    fn plan_faceplate(
        &self,
        principal: &Principal,
        request: &OpRequest,
        operation_name: &str,
    ) -> Result<Plan, ApiError> {
        let base = operation_name.split(':').next().unwrap_or(operation_name);
        let kind = kind_from_name(base)
            .ok_or_else(|| ApiError::bad_request(format!("unknown operation {operation_name}")))?;
        principal.require(kind_capability(kind))?;
        let target = self
            .inventory
            .target(&request.target)
            .ok_or_else(|| ApiError::not_found(format!("unknown faceplate {}", request.target)))?;
        let mut candidates: Vec<&Operation> = target
            .operations
            .iter()
            .filter(|operation| operation_id(operation) == operation_name)
            .collect();
        if candidates.is_empty() && !operation_name.contains(':') {
            candidates = target
                .operations
                .iter()
                .filter(|operation| operation.kind == kind)
                .collect();
        }
        let operation = match candidates.as_slice() {
            [] => {
                return Err(ApiError::not_found(format!(
                    "{} has no operation {operation_name}",
                    target.popup_symbol()
                )))
            }
            [one] => *one,
            many => {
                return Err(ApiError::bad_request(format!(
                    "{operation_name} is ambiguous; use one of: {}",
                    many.iter()
                        .map(|operation| operation_id(operation))
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            }
        };
        let blocked = self.blocked_reasons(target, operation);
        if !blocked.is_empty() {
            return Err(unavailable(format!(
                "{} is not available on {}: {}",
                operation_id(operation),
                target.popup_symbol(),
                blocked.join("; ")
            )));
        }

        let has_operand = operation
            .steps
            .iter()
            .any(|step| matches!(step.value, StepValue::Operand { .. }));
        let has_delay = operation
            .steps
            .iter()
            .any(|step| step.delay_before.is_some());
        let operand = match (has_operand, request.value) {
            (true, Some(value)) => Some(value),
            (true, None) => return Err(ApiError::bad_request("this operation needs a value")),
            (false, None) => None,
            (false, Some(_)) => return Err(ApiError::bad_request("this operation takes no value")),
        };
        if let Some(pulse_ms) = request.pulse_ms {
            if !has_delay {
                return Err(ApiError::bad_request(
                    "pulse_ms only applies to pulse operations",
                ));
            }
            if !(MIN_PULSE_MS..=MAX_PULSE_MS).contains(&pulse_ms) {
                return Err(out_of_range(format!(
                    "pulse_ms must be {MIN_PULSE_MS}..={MAX_PULSE_MS}"
                )));
            }
        }

        let mut steps: Vec<PlannedStep> = Vec::new();
        for write in &operation.steps {
            let id = self
                .resolve_point(&write.point)
                .ok_or_else(|| unavailable("bound point is not in the tag registry"))?;
            let tag = self
                .registry
                .get(id)
                .ok_or_else(|| unavailable("bound point is not in the tag registry"))?;
            let action = match &write.value {
                StepValue::Fixed(value) => StepAction::Write { value: *value },
                StepValue::Operand { name, min, max } => {
                    let value = operand.unwrap_or_default();
                    if !value.is_finite() {
                        return Err(out_of_range(format!("{name} is not a finite number")));
                    }
                    if min.is_some_and(|min| value < min) || max.is_some_and(|max| value > max) {
                        return Err(out_of_range(format!(
                            "{name} = {value} is outside {}..{}",
                            min.map_or("-inf".to_owned(), |min| min.to_string()),
                            max.map_or("inf".to_owned(), |max| max.to_string()),
                        )));
                    }
                    StepAction::Write { value }
                }
                StepValue::Relative { delta } => StepAction::WriteRelative { delta: *delta },
            };
            if let StepAction::Write { value } = &action {
                check_tag_value(tag, *value, false).map_err(out_of_range)?;
            }
            let delay_ms = write.delay_before.map_or(0, |delay| {
                request
                    .pulse_ms
                    .unwrap_or(u64::from(delay.0) * DELAY_UNIT_MS)
            });
            let pulse_reset = match (&action, steps.last()) {
                (StepAction::Write { value }, Some(previous)) => {
                    *value == 0.0
                        && delay_ms > 0
                        && previous.tag_id == id
                        && matches!(previous.action, StepAction::Write { value } if value != 0.0)
                }
                _ => false,
            };
            steps.push(PlannedStep {
                pin: Some(write.pin.clone()),
                tag: tag.name.clone(),
                tag_id: id,
                action,
                delay_ms,
                via: write.via.clone(),
                pulse_reset,
            });
        }
        let key = target.popup_symbol();
        Ok(Plan {
            summary: format!("{} on {key}: {}", operation.label, join_steps(&steps)),
            target: key,
            operation: operation_id(operation),
            label: operation.label.clone(),
            capability: kind_capability(kind),
            confirm: Confirm::Ack,
            value: operand,
            steps,
        })
    }

    async fn store_plan(
        &self,
        principal: &Principal,
        plan: Plan,
        origin: Option<String>,
    ) -> Result<Prepared, ApiError> {
        if !self.writes_enabled() {
            return Err(ApiError::writes_disabled(
                "this server was started without write capability",
            ));
        }
        self.sweep_expired().await;
        {
            let busy = lock(&self.busy);
            if let Some(key) = plan.busy_keys().iter().find(|key| busy.contains(*key)) {
                return Err(ApiError::conflict(format!(
                    "an operation on {} is already running ({key})",
                    plan.target
                )));
            }
        }
        let id = Uuid::new_v4();
        let created_at = Utc::now();
        let expires_at = created_at
            + chrono::Duration::from_std(self.ttl).unwrap_or(chrono::Duration::seconds(60));
        {
            let pending = lock(&self.pending);
            let mine = pending
                .values()
                .filter(|op| op.user == principal.user)
                .count();
            if pending.len() >= MAX_PENDING || mine >= MAX_PENDING_PER_USER {
                return Err(ApiError::conflict(
                    "too many pending operations; commit or let them expire",
                ));
            }
        }
        store::insert_prepared(
            &self.pool,
            &id.to_string(),
            &principal.user,
            &plan,
            origin.as_deref(),
            created_at,
            expires_at,
        )
        .await?;
        let prepared = Prepared {
            op_id: id.to_string(),
            target: plan.target.clone(),
            operation: plan.operation.clone(),
            label: plan.label.clone(),
            summary: plan.summary.clone(),
            capability: plan.capability,
            confirm: plan.confirm,
            steps: plan.steps.clone(),
            expires_at,
        };
        lock(&self.pending).insert(
            id,
            Pending {
                id,
                user: principal.user.clone(),
                user_id: principal.user_id,
                plan,
                origin,
                deadline: Instant::now() + self.ttl,
                committing: false,
                misses: 0,
            },
        );
        self.emit(
            "prepared",
            json!({
                "op_id": prepared.op_id, "user": principal.user,
                "target": prepared.target, "operation": prepared.operation,
                "confirm": prepared.confirm, "summary": prepared.summary,
                "expires_at": prepared.expires_at,
            }),
        );
        Ok(prepared)
    }

    async fn sweep_expired(&self) {
        let expired: Vec<Pending> = {
            let mut pending = lock(&self.pending);
            let now = Instant::now();
            let ids: Vec<Uuid> = pending
                .values()
                .filter(|op| !op.committing && now >= op.deadline)
                .map(|op| op.id)
                .collect();
            ids.iter().filter_map(|id| pending.remove(id)).collect()
        };
        for op in expired {
            store::mark_expired(&self.pool, &op.id.to_string(), Utc::now()).await;
            self.emit(
                "expired",
                json!({"op_id": op.id, "user": op.user, "target": op.plan.target}),
            );
        }
    }

    // -----------------------------------------------------------------------------------
    // Commit
    // -----------------------------------------------------------------------------------

    /// Run a prepared operation. Refusals before anything was sent are `Err`; once steps run,
    /// failures are reported in the returned [`CommitReport`] (`ok == false`).
    pub async fn commit(
        self: &Arc<Self>,
        principal: &Principal,
        op_id: &str,
        reenter: Option<f64>,
    ) -> Result<CommitReport, ApiError> {
        principal.require_session()?;
        let id =
            Uuid::parse_str(op_id.trim()).map_err(|_| ApiError::not_found("unknown operation"))?;
        let writer = self
            .writer
            .clone()
            .filter(|writer| writer.enabled())
            .ok_or_else(|| {
                ApiError::writes_disabled("this server was started without write capability")
            })?;

        let gate = self.gate(principal, id, reenter);
        let (pending, guard) = match gate {
            Ok(go) => go,
            Err(failure) => {
                if let Some((op, state)) = failure.closed {
                    let result = json!({"reason": state});
                    store::mark_finished(
                        &self.pool,
                        &op.id.to_string(),
                        state,
                        &result,
                        Utc::now(),
                    )
                    .await;
                    self.emit(
                        state,
                        json!({"op_id": op.id, "user": op.user, "target": op.plan.target}),
                    );
                }
                return Err(failure.error);
            }
        };
        let engine = self.clone();
        let user = principal.user.clone();
        tokio::spawn(async move { engine.execute(pending, guard, writer, user).await })
            .await
            .map_err(|error| ApiError::internal(format!("commit task failed: {error}")))?
    }

    /// All the checks of `commit`, under the table lock so two commits of one operation cannot
    /// both pass. On success the operation is marked `committing` and its exclusion keys held.
    fn gate(
        &self,
        principal: &Principal,
        id: Uuid,
        reenter: Option<f64>,
    ) -> Result<(Pending, BusyGuard), Box<GateFailure>> {
        let fail = |error: ApiError| {
            Box::new(GateFailure {
                error,
                closed: None,
            })
        };
        let mut pending = lock(&self.pending);
        let Some(op) = pending.get_mut(&id) else {
            return Err(fail(ApiError::not_found(
                "unknown or already used operation",
            )));
        };
        if op.user != principal.user || op.user_id != principal.user_id {
            return Err(fail(ApiError::forbidden(
                "only the user who prepared an operation can commit it",
            )));
        }
        if Instant::now() >= op.deadline && !op.committing {
            let op = pending.remove(&id).expect("present");
            return Err(Box::new(GateFailure {
                error: ApiError::new(StatusCode::GONE, "expired", "the operation has expired"),
                closed: Some((op, "expired")),
            }));
        }
        if op.committing {
            return Err(fail(ApiError::conflict(
                "this operation is already being committed",
            )));
        }
        principal.require(op.plan.capability).map_err(fail)?;
        if op.plan.confirm == Confirm::Reenter {
            let matches = reenter.is_some() && reenter == op.plan.value;
            if !matches {
                op.misses += 1;
                if op.misses >= MAX_REENTER_MISSES {
                    let op = pending.remove(&id).expect("present");
                    return Err(Box::new(GateFailure {
                        error: ApiError::bad_request(
                            "reenter value does not match; the operation was cancelled",
                        ),
                        closed: Some((op, "cancelled")),
                    }));
                }
                return Err(fail(ApiError::bad_request(
                    "reenter value is missing or does not match the prepared value",
                )));
            }
        }
        let keys = op.plan.busy_keys();
        {
            let mut busy = lock(&self.busy);
            if let Some(key) = keys.iter().find(|key| busy.contains(*key)) {
                return Err(fail(ApiError::conflict(format!(
                    "an operation on {} is already running ({key})",
                    op.plan.target
                ))));
            }
            busy.extend(keys.iter().cloned());
        }
        op.committing = true;
        Ok((
            op.clone(),
            BusyGuard {
                busy: self.busy.clone(),
                keys,
            },
        ))
    }

    async fn execute(
        &self,
        pending: Pending,
        _guard: BusyGuard,
        writer: Arc<dyn PointWriter>,
        user: String,
    ) -> Result<CommitReport, ApiError> {
        let id = pending.id;
        let plan = &pending.plan;
        // The audit record comes first: if it cannot be stored, nothing is written.
        let before = AuditEntry {
            at: Utc::now(),
            user: user.clone(),
            action: "ops.commit".into(),
            target: Some(plan.target.clone()),
            detail: json!({
                "op_id": id, "operation": plan.operation, "label": plan.label,
                "value": plan.value, "confirm": plan.confirm, "origin": pending.origin,
                "capability": plan.capability, "steps": plan.steps, "phase": "start",
            }),
            result: "started".into(),
        };
        if let Err(error) = self.audit.record(before).await {
            if let Some(op) = lock(&self.pending).get_mut(&id) {
                op.committing = false;
            }
            tracing::warn!(op = %id, %error, "audit unavailable; operation not executed");
            return Err(error);
        }
        store::mark_executing(&self.pool, &id.to_string(), Utc::now()).await;
        self.emit(
            "committed",
            json!({"op_id": id, "user": user, "target": plan.target, "operation": plan.operation}),
        );

        let steps = self.run_steps(&pending, writer.as_ref(), &user).await;
        let ok = steps.iter().all(|step| step.state == "ok");
        let pulse_reset_failed = steps
            .iter()
            .any(|step| step.pulse_reset && step.state == "failed");
        let error = steps
            .iter()
            .find(|step| step.state == "failed")
            .map(|step| {
                let reason = step.error.clone().unwrap_or_else(|| step.detail.clone());
                if step.pulse_reset {
                    format!(
                        "PULSE RESET FAILED on {}: the point may be left at 1 ({reason})",
                        step.tag
                    )
                } else {
                    format!(
                        "step {} ({}) failed: {reason}",
                        step.index + 1,
                        step.description
                    )
                }
            });
        lock(&self.pending).remove(&id);

        let state = if ok { "done" } else { "failed" };
        let result = json!({
            "ok": ok, "error": error, "pulse_reset_failed": pulse_reset_failed, "steps": steps,
        });
        store::mark_finished(&self.pool, &id.to_string(), state, &result, Utc::now()).await;
        let after = AuditEntry {
            at: Utc::now(),
            user: user.clone(),
            action: "ops.result".into(),
            target: Some(plan.target.clone()),
            detail: json!({
                "op_id": id, "operation": plan.operation, "value": plan.value,
                "pulse_reset_failed": pulse_reset_failed, "steps": steps, "phase": "end",
            }),
            result: if ok {
                "ok".into()
            } else {
                error.clone().unwrap_or_else(|| "failed".into())
            },
        };
        let audit_warning = match self.audit.record(after).await {
            Ok(()) => None,
            Err(error) => {
                tracing::error!(op = %id, %error, "audit record after execution failed");
                Some(format!("the result could not be audited: {error}"))
            }
        };
        self.emit(
            "finished",
            json!({
                "op_id": id, "user": user, "target": plan.target, "operation": plan.operation,
                "ok": ok, "error": error, "pulse_reset_failed": pulse_reset_failed,
                "audit_warning": audit_warning,
            }),
        );
        Ok(CommitReport {
            op_id: id.to_string(),
            target: plan.target.clone(),
            operation: plan.operation.clone(),
            ok,
            state,
            steps,
            pulse_reset_failed,
            error,
            audit_warning,
        })
    }

    async fn run_steps(
        &self,
        pending: &Pending,
        writer: &dyn PointWriter,
        user: &str,
    ) -> Vec<StepReport> {
        let plan = &pending.plan;
        let mut reports: Vec<StepReport> = Vec::with_capacity(plan.steps.len());
        let mut stopped = false;
        for (index, step) in plan.steps.iter().enumerate() {
            let mut report = StepReport {
                index,
                tag: step.tag.clone(),
                pin: step.pin.clone(),
                description: step.describe(),
                value: None,
                state: "skipped",
                status: None,
                detail: String::new(),
                error: None,
                pulse_reset: step.pulse_reset,
            };
            if stopped {
                report.detail = "not executed: an earlier step failed".into();
                reports.push(report);
                continue;
            }
            if step.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(step.delay_ms)).await;
            }
            let outcome = self.run_step(step, writer, &mut report).await;
            match outcome {
                Ok((status, detail)) => {
                    report.state = "ok";
                    report.status = status;
                    report.detail = detail;
                }
                Err(error) => {
                    report.state = "failed";
                    report.error = Some(error.clone());
                    report.detail = error;
                    stopped = true;
                }
            }
            self.emit(
                "step",
                json!({"op_id": pending.id, "user": user, "target": plan.target, "step": report}),
            );
            if report.state == "failed" && step.pulse_reset {
                // The 1 went out and the 0 did not: say so loudly, everywhere.
                let message = format!(
                    "pulse reset failed on {}: the point may be left at 1 ({})",
                    step.tag, report.detail
                );
                tracing::error!(op = %pending.id, "{message}");
                self.emit(
                    "pulse_reset_failed",
                    json!({
                        "op_id": pending.id, "user": user, "target": plan.target,
                        "tag": step.tag, "level": "critical", "message": message,
                    }),
                );
                let entry = AuditEntry {
                    at: Utc::now(),
                    user: user.to_owned(),
                    action: "ops.pulse_reset_failed".into(),
                    target: Some(plan.target.clone()),
                    detail: json!({"op_id": pending.id, "tag": step.tag, "step": report}),
                    result: format!("FAILED: {message}"),
                };
                if let Err(error) = self.audit.record(entry).await {
                    tracing::error!(op = %pending.id, %error, "audit of pulse reset failure failed");
                }
            }
            reports.push(report);
        }
        reports
    }

    /// One controller call. `Ok((status, detail))` only when the writer reports success.
    async fn run_step(
        &self,
        step: &PlannedStep,
        writer: &dyn PointWriter,
        report: &mut StepReport,
    ) -> Result<(Option<u8>, String), String> {
        let outcome = match &step.action {
            StepAction::Write { value } => {
                report.value = Some(*value);
                writer.write(step.tag_id, *value as f32).await
            }
            StepAction::WriteRelative { delta } => {
                let live = self
                    .live
                    .get(step.tag_id)
                    .ok_or_else(|| format!("no live value for {}", step.tag))?;
                if live.stale {
                    return Err(format!("the live value of {} is stale", step.tag));
                }
                let value = live.value + delta;
                if let Some(tag) = self.registry.get(step.tag_id) {
                    check_tag_value(tag, value, false)?;
                }
                report.value = Some(value);
                writer.write(step.tag_id, value as f32).await
            }
            StepAction::Force { value, seconds } => {
                report.value = Some(*value);
                writer.force(step.tag_id, *value as f32, *seconds).await
            }
            StepAction::Release => writer.release(step.tag_id).await,
        }?;
        if outcome.ok {
            Ok((outcome.status, outcome.detail))
        } else {
            Err(format!("the controller refused: {}", outcome.detail))
        }
    }

    // -----------------------------------------------------------------------------------
    // History
    // -----------------------------------------------------------------------------------

    pub async fn recent(&self, limit: usize) -> Result<Vec<Value>, ApiError> {
        store::recent(&self.pool, limit.clamp(1, 500) as i64).await
    }

    /// Number of operations waiting for a commit (tests, status).
    pub fn pending_count(&self) -> usize {
        lock(&self.pending).len()
    }
}

struct GateFailure {
    error: ApiError,
    /// The operation left the table (expired / cancelled): `(op, state)`.
    closed: Option<(Pending, &'static str)>,
}

fn bound_point(binding: &PinBinding) -> Option<&PointRef> {
    match binding {
        PinBinding::Point(point) => Some(point),
        PinBinding::Wire {
            origin: Some(origin),
            ..
        } => Some(origin),
        _ => None,
    }
}

fn join_steps(steps: &[PlannedStep]) -> String {
    steps
        .iter()
        .map(PlannedStep::describe)
        .collect::<Vec<_>>()
        .join("; ")
}
