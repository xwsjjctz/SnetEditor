//! Faceplates (the operation panels of the loops and devices) and operations: prepare, commit,
//! point write, force, release, and the recent-operation log.
//!
//! Nothing is sent to the controller by `prepare`. The client shows the summary and the steps,
//! then calls `commit` with the same operation id. A write needs a logged-in user (see
//! [`crate::SnetClient::login`]) with the matching capability.

use super::{tags::TagId, LiveValue};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A draft operation, the body of `POST /ops/prepare`. Picture actions produce the same shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpRequest {
    /// Faceplate key (`S0_<program hex>_<block>`) or a tag name.
    pub target: String,
    /// Operation id such as `set_setpoint`, `adjust_manual_output:+0.5`, `start`, `write`,
    /// `pulse`.
    pub operation: String,
    pub value: Option<f64>,
    /// For `pulse`: milliseconds between the 1 and the 0.
    pub pulse_ms: Option<u64>,
    /// Where the draft came from (picture, object, event), for the audit trail.
    pub origin: Option<String>,
}

/// What one step of an operation does to the controller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum StepAction {
    /// Write a value known now.
    Write { value: f64 },
    /// Write the live value plus `delta`, read at execution time.
    WriteRelative { delta: f64 },
    /// Force the point to `value` for `seconds`.
    Force { value: f64, seconds: u32 },
    /// Release a force.
    Release,
}

/// One step of a prepared operation.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PlannedStep {
    /// Block pin, for faceplate operations.
    pub pin: Option<String>,
    pub tag: String,
    pub tag_id: TagId,
    #[serde(flatten)]
    pub action: StepAction,
    /// Wait this long after the previous step before executing this one.
    pub delay_ms: u64,
    /// Relay block between the written point and the pin (`MOVE#12`).
    pub via: Option<String>,
    /// This step is the `0` that ends a pulse: if it fails, the point may be left at `1`.
    pub pulse_reset: bool,
}

/// A prepared (validated, not yet executed) operation, the answer of the prepare routes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Prepared {
    /// Pass this to [`crate::SnetClient::commit_operation`].
    pub op_id: String,
    pub target: String,
    pub operation: String,
    pub label: String,
    /// Human-readable one-line summary for the confirmation dialog.
    pub summary: String,
    pub capability: String,
    /// `ack`: the operator acknowledges the summary. `reenter`: the value is typed again.
    pub confirm: String,
    pub steps: Vec<PlannedStep>,
    /// The prepared operation can be committed until this time (60 s by default).
    pub expires_at: DateTime<Utc>,
}

/// The result of one executed step.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StepReport {
    pub index: usize,
    pub tag: String,
    pub pin: Option<String>,
    pub description: String,
    /// The value actually sent (relative steps resolve it at execution time).
    pub value: Option<f64>,
    /// `ok`, `failed` or `skipped` (an earlier step failed).
    pub state: String,
    /// SF reply status code, when the controller answered.
    pub status: Option<u8>,
    pub detail: String,
    pub error: Option<String>,
    pub pulse_reset: bool,
}

/// The result of `POST /ops/{op_id}/commit`. A failed commit is an error whose
/// [`crate::ClientError::commit_report`] returns this, with the steps that did and did not go out.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CommitReport {
    pub op_id: String,
    pub target: String,
    pub operation: String,
    pub ok: bool,
    /// `done`, `failed`, `expired`, … (the engine's state).
    pub state: String,
    pub steps: Vec<StepReport>,
    /// The `0` that ends a pulse did not go out: the point may be left at `1`.
    pub pulse_reset_failed: bool,
    pub error: Option<String>,
    /// The audit record could not be stored after the execution.
    pub audit_warning: Option<String>,
}

/// One line of `GET /faceplates`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FaceplateSummary {
    /// The faceplate key (`S0_<program hex>_<block>`), used in `/faceplates/{key}` and as target.
    pub key: String,
    /// `pid1`, `motor_block`, `valve_block`, … (the vendor block kind).
    pub kind: String,
    pub program: String,
    pub program_number: u32,
    pub block: u32,
    pub label: String,
    pub function_block: Option<String>,
    pub primary_tag: Option<String>,
    /// The vendor faceplate template is known.
    pub vendor_supported: bool,
    /// The pins can be bound to record points.
    pub bindable: bool,
    /// Why the faceplate is not fully usable (free text from the parser).
    pub issues: Vec<String>,
    /// Operation ids available now.
    pub operations: Vec<String>,
}

/// `GET /faceplates` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FaceplateList {
    pub count: usize,
    pub faceplates: Vec<FaceplateSummary>,
}

/// Query for `GET /faceplates`. Unset fields are not sent.
#[derive(Debug, Clone, Default)]
pub struct FaceplateQuery {
    /// `pid1`, `motor_block`, `valve_block`, or the CLI aliases `pid`, `motor`, `valve`.
    pub kind: Option<String>,
    /// Case-insensitive text over key, program, label and the bound tags.
    pub text: Option<String>,
    /// The server clamps this to 1..=10 000 (default 1000).
    pub limit: Option<usize>,
}

/// One pin of a faceplate with its binding and live value.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PinDetail {
    pub name: String,
    pub index: usize,
    pub output: bool,
    pub struct_pin: Option<u8>,
    pub negated: bool,
    /// How the pin is bound (the vendor binding, kept as JSON).
    pub binding: Value,
    pub tag: Option<String>,
    pub tag_id: Option<TagId>,
    pub unit: Option<String>,
    /// Engineering range `(low, high)` of the bound point.
    pub range: Option<(f64, f64)>,
    pub live: Option<LiveValue>,
    /// The pin can be written from the client (float points only, output pins never).
    pub writable: bool,
}

/// One operation of a faceplate with its availability.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OperationInfo {
    pub id: String,
    pub kind: String,
    pub label: String,
    /// Where the operation comes from in the vendor faceplate (kept as JSON).
    pub origin: Value,
    /// `set_setpoint` and the like need `setpoint`; drive commands need `drive`.
    pub capability: String,
    /// `ack` or `reenter`.
    pub confirm: String,
    /// Not blocked by the faceplate's state.
    pub available: bool,
    /// Available and the server can write (writer enabled).
    pub writable_now: bool,
    pub blocked_by: Vec<String>,
    /// The operand the operator edits (`name`, `min`, `max`, `tag_range`, `kind`), if any.
    pub operand: Value,
    pub steps: Vec<Value>,
    pub requires: Vec<Value>,
    pub notes: Vec<String>,
}

/// `GET /faceplates/{key}` answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FaceplateDetail {
    pub key: String,
    pub kind: String,
    pub program: String,
    pub program_number: u32,
    pub block: u32,
    pub label: String,
    pub function_block: Option<String>,
    pub primary_tag: Option<String>,
    pub vendor_supported: bool,
    pub bindable: bool,
    pub issues: Vec<String>,
    /// The vendor faceplate description (kept as JSON).
    pub faceplate: Value,
    /// Vendor data this model does not map yet.
    pub unmapped: Vec<String>,
    /// The server has a writer configured (false = operations are shown but cannot run).
    pub writes_enabled: bool,
    pub pins: Vec<PinDetail>,
    pub operations: Vec<OperationInfo>,
}

/// One row of `GET /ops/recent`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OperationRecord {
    pub id: String,
    pub user: String,
    pub target: String,
    pub operation: String,
    pub value: Option<f64>,
    pub steps: Value,
    pub confirm: String,
    pub origin: Option<String>,
    /// `prepared`, `committing`, `done`, `failed`, `expired`, `cancelled`, …
    pub state: String,
    /// The stored commit report (`ok`, `error`, `steps`, …), or `null`.
    pub result: Value,
    pub created_at: String,
    pub expires_at: String,
    pub committed_at: Option<String>,
    pub finished_at: Option<String>,
}

/// `GET /ops/recent` answer, newest first.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RecentOps {
    pub count: usize,
    pub operations: Vec<OperationRecord>,
}
