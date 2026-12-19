//! Turning the actions of a picture event into operation drafts. Nothing is executed or
//! written: the client takes the drafts to `POST /ops/prepare`.

use super::eval::{
    compile_link_source, evaluate_source, looks_like_pin_symbol, tag_json, LiveItems, Outcome,
};
use super::json::{action_json, event_kind_name, num};
use super::model::Instance;
use crate::core::{LiveSource, OpRequest, SymbolResolver, TagId, TagRegistry};
use serde_json::{json, Value};
use snet_protocol::expression::Value as ExprValue;
use snet_protocol::picture_runtime::{Action, ActionOp, AssignMethod, Event};
use std::collections::HashMap;

pub struct ResolveCtx<'a> {
    pub registry: &'a TagRegistry,
    pub live: &'a dyn LiveSource,
    pub symbols: &'a dyn SymbolResolver,
    pub picture: &'a str,
    pub object: &'a str,
    /// Gallery instance the object belongs to (what `.ATTR` resolves against).
    pub instance: Option<&'a Instance>,
    pub known_picture: &'a dyn Fn(&str) -> bool,
}

/// Pick the event a request names: `{"event": 2}`, `{"event": "left_click"}` or
/// `{"event": {"id": 2, "index": 0}}` (`index` picks among several events of the same kind).
pub fn select_event<'e>(events: &'e [Event], selector: &Value) -> Result<&'e Event, String> {
    let (wanted, index) = match selector {
        Value::Object(map) => (
            map.get("id")
                .or_else(|| map.get("kind"))
                .unwrap_or(&Value::Null),
            map.get("index").and_then(Value::as_u64).unwrap_or(0) as usize,
        ),
        other => (other, 0),
    };
    let matches = |event: &Event| match wanted {
        Value::Number(n) => n.as_i64() == Some(event.kind.id()),
        Value::String(s) => {
            s.eq_ignore_ascii_case(&event_kind_name(event.kind))
                || s.trim().parse::<i64>().ok() == Some(event.kind.id())
        }
        _ => false,
    };
    if wanted.is_null() {
        return Err("`event` is required: an event id, a kind name, or {\"id\", \"index\"}".into());
    }
    events
        .iter()
        .filter(|event| matches(event))
        .nth(index)
        .ok_or_else(|| {
            format!(
                "the object has no such event; it has: {}",
                if events.is_empty() {
                    "none".to_owned()
                } else {
                    events
                        .iter()
                        .map(|e| format!("{} ({})", event_kind_name(e.kind), e.kind.id()))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            )
        })
}

struct Target {
    name: String,
    id: Option<TagId>,
    via: &'static str,
}

impl ResolveCtx<'_> {
    fn resolve_target(&self, raw: &str) -> Result<Target, String> {
        let text = raw.trim();
        if text.is_empty() {
            return Err("the assignment has no target".into());
        }
        let (base, attr) = if let Some(pin) = text.strip_prefix('.') {
            if let Some(ext) = self
                .instance
                .and_then(|inst| inst.ext.iter().find(|p| p.name.eq_ignore_ascii_case(pin)))
            {
                return Err(format!(
                    "target .{} is a property of the gallery instance (a client-side element property)",
                    ext.name
                ));
            }
            match self.instance.and_then(|inst| inst.tag.as_deref()) {
                Some(tag) => (tag.to_owned(), pin.to_owned()),
                None => {
                    return Err(format!(
                        "target {text} is relative to a gallery instance (or sets an element property) and the object has no instance binding"
                    ))
                }
            }
        } else if text.starts_with('#') {
            return Err(format!("template-instance target {text} is not supported"));
        } else {
            match text.split_once('.') {
                Some((base, attr)) => (base.to_owned(), attr.to_owned()),
                None => (text.to_owned(), "AV".to_owned()),
            }
        };
        if let Some(tag) = self.registry.by_name(&base) {
            if attr.eq_ignore_ascii_case("AV") {
                return Ok(Target {
                    name: tag.name.clone(),
                    id: Some(tag.id),
                    via: "registry",
                });
            }
            if !looks_like_pin_symbol(&base) {
                return Err(format!(
                    "attribute {attr} of {} cannot be written (only the value, AV)",
                    tag.name
                ));
            }
        }
        if looks_like_pin_symbol(&base) {
            let symbol = format!("{base}.{attr}");
            return match self.symbols.resolve_pin(&symbol) {
                Some(id) => Ok(Target {
                    name: self
                        .registry
                        .get(id)
                        .map(|tag| tag.name.clone())
                        .unwrap_or(symbol),
                    id: Some(id),
                    via: "symbol",
                }),
                None => Err(format!("unknown pin {symbol}")),
            };
        }
        Err(format!(
            "target {text} is neither a record point of this project nor an algorithm block pin"
        ))
    }

    fn live_value(&self, id: Option<TagId>) -> Option<f64> {
        self.live.get(id?).map(|live| live.value)
    }

    /// Evaluate an action condition now (informational: the client re-checks on commit).
    fn condition_value(&self, action: &Action) -> Value {
        let Some(source) = action.condition.as_deref() else {
            return Value::Null;
        };
        let overrides = HashMap::new();
        let items = LiveItems::new(self.registry, self.live, self.symbols, &overrides);
        let compiled = compile_link_source(source, action.condition_type != 2);
        let outcome = match compiled {
            Ok(expr) => match evaluate_source(&expr, self.instance, &items) {
                Ok(ExprValue::Str(_)) => Outcome::Unsupported("condition gave text".into()),
                Ok(value) => Outcome::Number(value.as_f64().unwrap_or(0.0)),
                Err(outcome) => outcome,
            },
            Err(reason) => Outcome::Unsupported(reason),
        };
        match outcome {
            Outcome::Number(v) => json!(v != 0.0),
            other => other.to_json(),
        }
    }

    fn base_draft(&self, index: usize, action: &Action, confirm: bool) -> Value {
        json!({
            "index": index,
            "confirm": confirm,
            "condition": action.condition,
            "condition_value": self.condition_value(action),
            "delay_ms": action.delay_ms(),
            "action": action_json(action),
        })
    }

    fn unsupported(&self, index: usize, action: &Action, confirm: bool, reason: String) -> Value {
        let mut draft = self.base_draft(index, action, confirm);
        draft["kind"] = json!("unsupported");
        draft["unsupported"] = json!(reason);
        draft
    }

    fn origin(&self, event: &Event) -> String {
        format!(
            "picture:{}/object:{}/event:{}",
            self.picture,
            self.object,
            event_kind_name(event.kind)
        )
    }

    fn op_draft(
        &self,
        index: usize,
        action: &Action,
        confirm: bool,
        target: &Target,
        request: OpRequest,
    ) -> Value {
        let mut draft = self.base_draft(index, action, confirm);
        draft["kind"] = json!("op");
        draft["op"] = serde_json::to_value(request).unwrap_or(Value::Null);
        draft["target_tag"] = target
            .id
            .map(|id| tag_json(self.registry, id))
            .unwrap_or(Value::Null);
        draft["target_via"] = json!(target.via);
        draft
    }

    fn assign(
        &self,
        index: usize,
        action: &Action,
        event: &Event,
        raw_target: &str,
        method: &AssignMethod,
        confirm: bool,
    ) -> Value {
        let target = match self.resolve_target(raw_target) {
            Ok(target) => target,
            Err(reason) => return self.unsupported(index, action, confirm, reason),
        };
        let request = |operation: &str, value: Option<f64>| OpRequest {
            target: target.name.clone(),
            operation: operation.into(),
            value,
            pulse_ms: None,
            origin: Some(self.origin(event)),
        };
        let range = target
            .id
            .and_then(|id| self.registry.get(id))
            .and_then(|tag| tag.range);

        // Methods that need the present value: computed when a live value exists, else the
        // client must read it (`needs_current_value`).
        let derived = |name: &str, operand: f64, f: &dyn Fn(f64) -> Option<f64>| {
            let base = self.live_value(target.id);
            let value = base.and_then(f);
            let mut draft = self.op_draft(
                index,
                action,
                confirm,
                &target,
                request("write", value.filter(|v| v.is_finite())),
            );
            draft["needs_current_value"] = json!(value.is_none());
            draft["basis"] =
                json!({"method": name, "operand": num(operand), "current": base.map(num)});
            draft
        };
        let operand_f = |param: &snet_protocol::picture_runtime::Param| param.as_f64();

        match method {
            AssignMethod::Preset(param) => match operand_f(param) {
                Some(value) => {
                    let mut draft = self.op_draft(
                        index,
                        action,
                        confirm,
                        &target,
                        request("write", Some(value)),
                    );
                    draft["basis"] = json!({"method": "preset", "operand": num(value)});
                    draft
                }
                None => self.unsupported(
                    index,
                    action,
                    confirm,
                    "text presets cannot be expressed as an operation value".into(),
                ),
            },
            AssignMethod::Add(param)
            | AssignMethod::Sub(param)
            | AssignMethod::Mul(param)
            | AssignMethod::Div(param) => {
                let Some(operand) = operand_f(param) else {
                    return self.unsupported(
                        index,
                        action,
                        confirm,
                        "operand is not a number".into(),
                    );
                };
                match method {
                    AssignMethod::Add(_) => derived("add", operand, &|v| Some(v + operand)),
                    AssignMethod::Sub(_) => derived("sub", operand, &|v| Some(v - operand)),
                    AssignMethod::Mul(_) => derived("mul", operand, &|v| Some(v * operand)),
                    _ => {
                        if operand == 0.0 {
                            self.unsupported(
                                index,
                                action,
                                confirm,
                                "division by a zero operand".into(),
                            )
                        } else {
                            derived("div", operand, &|v| Some(v / operand))
                        }
                    }
                }
            }
            AssignMethod::And(param) | AssignMethod::Or(param) | AssignMethod::Xor(param) => {
                let Some(operand) = param.as_i64() else {
                    return self.unsupported(
                        index,
                        action,
                        confirm,
                        "operand is not an integer".into(),
                    );
                };
                match method {
                    AssignMethod::And(_) => derived("and", operand as f64, &|v| {
                        Some(((v as i64) & operand) as f64)
                    }),
                    AssignMethod::Or(_) => derived("or", operand as f64, &|v| {
                        Some(((v as i64) | operand) as f64)
                    }),
                    _ => derived("xor", operand as f64, &|v| {
                        Some(((v as i64) ^ operand) as f64)
                    }),
                }
            }
            AssignMethod::Not => derived("not", 0.0, &|v| Some(if v == 0.0 { 1.0 } else { 0.0 })),
            AssignMethod::Cycle { low, high } => {
                let (low, high) = if low <= high {
                    (*low, *high)
                } else {
                    (*high, *low)
                };
                derived("cycle", 1.0, &|v| {
                    let current = v as i64;
                    let next = if current < low || current >= high || current + 1 > high {
                        low
                    } else {
                        current + 1
                    };
                    Some(next as f64)
                })
            }
            AssignMethod::AnalogDialog {
                prompt,
                use_target_limits,
                low,
                high,
            } => {
                let (limits, source) = match (use_target_limits, range) {
                    (true, Some(range)) => (range, "tag_range"),
                    _ => ((*low, *high), "action"),
                };
                let mut draft =
                    self.op_draft(index, action, confirm, &target, request("write", None));
                draft["dialog"] = json!({
                    "kind": "analog",
                    "prompt": prompt,
                    "use_target_limits": use_target_limits,
                    "limits": {"low": num(limits.0), "high": num(limits.1), "source": source},
                    "action_limits": {"low": num(*low), "high": num(*high)},
                    "tag_range": range.map(|(lo, hi)| json!({"low": num(lo), "high": num(hi)})),
                    "current": self.live_value(target.id).map(num),
                });
                draft
            }
            AssignMethod::DigitalDialog { text_on, text_off } => {
                let mut draft =
                    self.op_draft(index, action, confirm, &target, request("write", None));
                draft["dialog"] = json!({
                    "kind": "digital",
                    "text_on": text_on,
                    "text_off": text_off,
                    "on_value": 1,
                    "off_value": 0,
                    "note": "which button writes 1 is inferred from the dialog field order",
                    "current": self.live_value(target.id).map(num),
                });
                draft
            }
            AssignMethod::TextDialog { .. } => self.unsupported(
                index,
                action,
                confirm,
                "text entry writes a string tag, which an operation draft cannot carry".into(),
            ),
            AssignMethod::LegacySlider
            | AssignMethod::EditBox { .. }
            | AssignMethod::SliderBlock { .. } => self.unsupported(
                index,
                action,
                confirm,
                "slider / in-place edit assignments are not resolved".into(),
            ),
        }
    }

    /// "Set 1, then 0 after a delay on the same target" as one pulse.
    fn try_pulse(&self, actions: &[Action], at: usize, event: &Event) -> Option<Value> {
        let (first, second) = (actions.get(at)?, actions.get(at + 1)?);
        let (
            ActionOp::Assign {
                target: t1,
                method: AssignMethod::Preset(on),
                confirm: c1,
            },
            ActionOp::Assign {
                target: t2,
                method: AssignMethod::Preset(off),
                confirm: c2,
            },
        ) = (&first.op, &second.op)
        else {
            return None;
        };
        if first.condition.is_some()
            || second.condition.is_some()
            || on.as_f64() != Some(1.0)
            || off.as_f64() != Some(0.0)
            || second.delay_ms() == 0
        {
            return None;
        }
        let (a, b) = (self.resolve_target(t1).ok()?, self.resolve_target(t2).ok()?);
        if a.name != b.name {
            return None;
        }
        let confirm = *c1 || *c2;
        let request = OpRequest {
            target: a.name.clone(),
            operation: "pulse".into(),
            value: Some(1.0),
            pulse_ms: Some(second.delay_ms()),
            origin: Some(self.origin(event)),
        };
        let mut draft = self.op_draft(at, first, confirm, &a, request);
        draft["steps"] = json!([at, at + 1]);
        draft["basis"] = json!({"method": "pulse", "delay_units": second.delay_units});
        Some(draft)
    }

    pub fn resolve_event(&self, event: &Event) -> Value {
        let mut drafts = Vec::new();
        let mut at = 0;
        while at < event.actions.len() {
            if let Some(pulse) = self.try_pulse(&event.actions, at, event) {
                drafts.push(pulse);
                at += 2;
                continue;
            }
            drafts.push(self.resolve_action(at, &event.actions[at], event));
            at += 1;
        }
        json!({
            "picture": self.picture,
            "object": self.object,
            "event": {"kind": event_kind_name(event.kind), "id": event.kind.id(), "para": event.para, "mode": event.mode},
            "drafts": drafts,
        })
    }

    fn resolve_action(&self, index: usize, action: &Action, event: &Event) -> Value {
        let navigate = |navigate: Value| {
            let mut draft = self.base_draft(index, action, false);
            draft["kind"] = json!("navigate");
            draft["navigate"] = navigate;
            draft
        };
        match &action.op {
            ActionOp::Assign {
                target,
                method,
                confirm,
            } => self.assign(index, action, event, target, method, *confirm),
            ActionOp::OpenPicture { name } => navigate(json!({
                "action": "open_picture",
                "picture": name,
                "known": (self.known_picture)(name),
            })),
            ActionOp::ClosePicture { name, current } => navigate(json!({
                "action": "close_picture",
                "picture": name,
                "current": current,
            })),
            ActionOp::OpenGalleryWindow { name, .. } => navigate(json!({
                "action": "open_instance_window",
                "name": name,
            })),
            ActionOp::Logon { logoff, confirm } => self.unsupported(
                index,
                action,
                *confirm,
                format!(
                    "{} is a session action: use the auth endpoints",
                    if *logoff { "logout" } else { "login" }
                ),
            ),
            ActionOp::SafetyOperation { .. } => self.unsupported(
                index,
                action,
                false,
                "safety operation: the meaning of its parameters is unconfirmed".into(),
            ),
            ActionOp::RunScript { .. } | ActionOp::RunExpression { .. } => self.unsupported(
                index,
                action,
                false,
                "scripts and expressions are not executed by the backend".into(),
            ),
            ActionOp::ExecProgram { confirm, .. } => self.unsupported(
                index,
                action,
                *confirm,
                "starting programs is not supported".into(),
            ),
            ActionOp::PopupMessage { .. } | ActionOp::PopupVariable { .. } => self.unsupported(
                index,
                action,
                false,
                "message / variable boxes are client-side".into(),
            ),
            ActionOp::Sound { .. } => {
                self.unsupported(index, action, false, "alarm sound is client-side".into())
            }
            ActionOp::Exit { .. } => self.unsupported(
                index,
                action,
                false,
                "leaving the runtime is client-side".into(),
            ),
            ActionOp::Other { code, .. } => self.unsupported(
                index,
                action,
                false,
                format!("action code {code} is not resolved"),
            ),
        }
    }
}
