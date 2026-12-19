//! Plain data of the ops module: operation plans, pending operations, step reports, and the
//! small pure helpers (operation names, capability mapping, value checks).

use crate::core::{Capability, Tag, TagId, ValueKind};
use serde::Serialize;
use snet_apu::faceplate::{check_set_range, Operation, OperationKind, SetRangeRefusal, StepValue};
use std::time::Instant;
use uuid::Uuid;

/// Longest pulse the vendor picture actions can express (100 units of 50 ms).
pub const MAX_PULSE_MS: u64 = 5_000;
/// Shortest pulse accepted (one `ActionDelay` unit).
pub const MIN_PULSE_MS: u64 = 50;
/// Pulse length used for a point pulse when the request gives none (the popup default, 40 units).
pub const DEFAULT_PULSE_MS: u64 = 2_000;
/// Longest force the HMI offers.
pub const MAX_FORCE_SECONDS: u32 = 3_600;
/// Milliseconds per `ActionDelay` unit.
pub const DELAY_UNIT_MS: u64 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confirm {
    /// The client shows the summary and the operator acknowledges it.
    Ack,
    /// The operator types the value a second time; it must equal the prepared one.
    Reenter,
}

impl Confirm {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ack => "ack",
            Self::Reenter => "reenter",
        }
    }
}

/// What one step does to the controller.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum StepAction {
    /// Write a value that is known now.
    Write {
        value: f64,
    },
    /// Write the live value plus `delta`, read at execution time.
    WriteRelative {
        delta: f64,
    },
    Force {
        value: f64,
        seconds: u32,
    },
    Release,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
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
    /// This step is the 0 that ends a pulse: if it fails the point may be left at 1.
    pub pulse_reset: bool,
}

impl PlannedStep {
    pub fn describe(&self) -> String {
        let wait = if self.delay_ms > 0 {
            format!("wait {} ms, ", self.delay_ms)
        } else {
            String::new()
        };
        match &self.action {
            StepAction::Write { value } => format!("{wait}write {} = {value}", self.tag),
            StepAction::WriteRelative { delta } => {
                format!("{wait}write {} = current value {delta:+}", self.tag)
            }
            StepAction::Force { value, seconds } => {
                format!("{wait}force {} = {value} for {seconds} s", self.tag)
            }
            StepAction::Release => format!("{wait}release force on {}", self.tag),
        }
    }
}

/// A validated operation, ready to be stored as pending.
#[derive(Clone, Debug, Serialize)]
pub struct Plan {
    /// Faceplate key or canonical tag name.
    pub target: String,
    /// Operation id (`set_setpoint`, `adjust_manual_output:+0.5`, `write`, `pulse`, `force`, …).
    pub operation: String,
    pub label: String,
    pub capability: Capability,
    pub confirm: Confirm,
    /// The operator-supplied value (also what `reenter` must equal).
    pub value: Option<f64>,
    pub steps: Vec<PlannedStep>,
    pub summary: String,
}

impl Plan {
    /// Exclusion keys: the target itself plus every record point the steps write.
    pub fn busy_keys(&self) -> Vec<String> {
        let mut keys = vec![format!("target:{}", self.target.to_uppercase())];
        keys.extend(
            self.steps
                .iter()
                .map(|step| format!("point:{}:{}", step.tag_id.station, step.tag_id.index)),
        );
        keys.sort();
        keys.dedup();
        keys
    }
}

#[derive(Clone, Debug)]
pub struct Pending {
    pub id: Uuid,
    pub user: String,
    pub user_id: Option<i64>,
    pub plan: Plan,
    pub origin: Option<String>,
    pub deadline: Instant,
    /// A commit is running (or about to); a second commit of the same op is refused.
    pub committing: bool,
    /// Wrong `reenter` values so far; the operation is cancelled after [`MAX_REENTER_MISSES`].
    pub misses: u8,
}

pub const MAX_REENTER_MISSES: u8 = 3;

// ---------------------------------------------------------------------------------------
// Operation names
// ---------------------------------------------------------------------------------------

pub const ALL_KINDS: [OperationKind; 16] = [
    OperationKind::SetSetpoint,
    OperationKind::SetManualOutput,
    OperationKind::AdjustManualOutput,
    OperationKind::SetAutoMode,
    OperationKind::SetManualMode,
    OperationKind::SetKp,
    OperationKind::SetTi,
    OperationKind::SetTd,
    OperationKind::SetActionDirection,
    OperationKind::Open,
    OperationKind::Close,
    OperationKind::Pause,
    OperationKind::Start,
    OperationKind::Stop,
    OperationKind::SetDriveAuto,
    OperationKind::SetDriveManual,
];

pub fn kind_name(kind: OperationKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub fn kind_from_name(name: &str) -> Option<OperationKind> {
    ALL_KINDS
        .iter()
        .copied()
        .find(|kind| kind_name(*kind) == name)
}

/// PID setpoint / output / mode / tuning need `setpoint`; drive commands need `drive`.
pub fn kind_capability(kind: OperationKind) -> Capability {
    match kind {
        OperationKind::SetSetpoint
        | OperationKind::SetManualOutput
        | OperationKind::AdjustManualOutput
        | OperationKind::SetAutoMode
        | OperationKind::SetManualMode
        | OperationKind::SetKp
        | OperationKind::SetTi
        | OperationKind::SetTd
        | OperationKind::SetActionDirection => Capability::Setpoint,
        OperationKind::Open
        | OperationKind::Close
        | OperationKind::Pause
        | OperationKind::Start
        | OperationKind::Stop
        | OperationKind::SetDriveAuto
        | OperationKind::SetDriveManual => Capability::Drive,
    }
}

/// Stable id of one operation of a target: the kind name, with the delta appended for the
/// relative variants (`adjust_manual_output:+0.5`) because several operations share a kind.
pub fn operation_id(operation: &Operation) -> String {
    let base = kind_name(operation.kind);
    match operation.steps.first().map(|step| &step.value) {
        Some(StepValue::Relative { delta }) => format!("{base}:{delta:+}"),
        _ => base,
    }
}

// ---------------------------------------------------------------------------------------
// Value checks
// ---------------------------------------------------------------------------------------

/// Is `value` acceptable for the record point `tag`: finite float32, integer for int points,
/// inside the engineering range when the point has one. `strict_kind` also refuses points whose
/// value kind is not known.
pub fn check_tag_value(tag: &Tag, value: f64, strict_kind: bool) -> Result<(), String> {
    if !value.is_finite() || value.abs() > f64::from(f32::MAX) {
        return Err(format!("{value} is not a finite float32 value"));
    }
    match tag.kind {
        ValueKind::Int if value.fract() != 0.0 => {
            return Err(format!(
                "{} is an integer point; {value} is not an integer",
                tag.name
            ));
        }
        ValueKind::Other if strict_kind => {
            return Err(format!(
                "{} has no known value type; refusing to write it",
                tag.name
            ));
        }
        _ => {}
    }
    if let Some((low, high)) = tag.range {
        if let Err(refusal) = check_set_range(Some((low as f32, high as f32)), false, value) {
            let side = match refusal {
                SetRangeRefusal::AboveMaximum => "above",
                SetRangeRefusal::BelowMinimum => "below",
                SetRangeRefusal::NotZeroOrOne => "outside",
            };
            return Err(format!(
                "{value} is {side} the range {low}..{high} of {}",
                tag.name
            ));
        }
    }
    Ok(())
}
