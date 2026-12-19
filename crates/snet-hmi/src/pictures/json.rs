//! JSON shapes of the typed picture records (links, events, actions) for the render model.

use serde_json::{json, Value};
use snet_protocol::picture_runtime::{
    Action, ActionOp, AssignMethod, Event, EventKind, Link, LinkRule, Param, ScriptType, TableMode,
};

/// A finite float as a JSON number (whole numbers without a fraction), anything else as
/// `null`.
pub fn num(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        return json!(value as i64);
    }
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

pub fn param_json(param: &Param) -> Value {
    match param {
        Param::Float(v) | Param::Double(v) => num(*v),
        Param::Int(v) | Param::Bool(v) => json!(v),
        Param::U64(v) => json!(v),
        Param::Text(s) => json!(s),
        Param::Unknown { value_type, raw } => json!({"unknown": raw, "value_type": value_type}),
    }
}

fn params_json(params: &[Param]) -> Value {
    Value::Array(params.iter().map(param_json).collect())
}

pub fn script_type_name(kind: ScriptType) -> Value {
    match kind {
        ScriptType::SinglePoint => json!("single_point"),
        ScriptType::Script => json!("script"),
        ScriptType::SimpleExpression => json!("simple_expression"),
        ScriptType::Unknown(n) => json!({"unknown": n}),
    }
}

pub fn rule_json(rule: &LinkRule) -> Value {
    match rule {
        LinkRule::Direct => json!({"kind": "direct"}),
        LinkRule::Linear {
            src_min,
            src_max,
            dst_min,
            dst_max,
        } => json!({
            "kind": "linear",
            "src_min": num(*src_min), "src_max": num(*src_max),
            "dst_min": num(*dst_min), "dst_max": num(*dst_max),
        }),
        LinkRule::Table {
            mode,
            value_type,
            entries,
        } => json!({
            "kind": "table",
            "mode": match mode { TableMode::Range => "range", TableMode::Equal => "equal" },
            "value_type": value_type,
            "entries": entries.iter().map(|e| json!({
                "min": num(e.min), "max": num(e.max), "value": param_json(&e.value),
            })).collect::<Vec<_>>(),
        }),
        LinkRule::Format {
            format_type,
            int_digits,
            decimal_digits,
            align,
            template,
        } => json!({
            "kind": "format",
            "format_type": format_type,
            "int_digits": int_digits,
            "decimal_digits": decimal_digits,
            "align": align,
            "template": template,
        }),
        LinkRule::DateTime {
            format,
            day_offset,
            hour_offset,
            min_offset,
            sec_offset,
        } => json!({
            "kind": "datetime",
            "format": format,
            "day_offset": day_offset, "hour_offset": hour_offset,
            "min_offset": min_offset, "sec_offset": sec_offset,
        }),
        LinkRule::Other(n) => json!({"kind": "other", "rule": n}),
    }
}

pub fn link_json(link: &Link) -> Value {
    json!({
        "expression": link.expression,
        "script_type": script_type_name(link.script_type),
        "source_type": link.source_type,
        "rule": rule_json(&link.rule),
    })
}

pub fn event_kind_name(kind: EventKind) -> String {
    match kind {
        EventKind::LeftDown => "left_down".into(),
        EventKind::LeftClick => "left_click".into(),
        EventKind::LeftDoubleClick => "left_double_click".into(),
        EventKind::RightDown => "right_down".into(),
        EventKind::RightClick => "right_click".into(),
        EventKind::RightDoubleClick => "right_double_click".into(),
        EventKind::MouseMove => "mouse_move".into(),
        EventKind::MouseEnter => "mouse_enter".into(),
        EventKind::MouseLeave => "mouse_leave".into(),
        EventKind::KeyDown => "key_down".into(),
        EventKind::KeyUp => "key_up".into(),
        EventKind::Init => "init".into(),
        EventKind::Destroy => "destroy".into(),
        EventKind::Show => "show".into(),
        EventKind::Hide => "hide".into(),
        EventKind::Timer => "timer".into(),
        EventKind::Unknown(n) => format!("unknown_{n}"),
    }
}

fn method_json(method: &AssignMethod) -> Value {
    match method {
        AssignMethod::AnalogDialog {
            prompt,
            use_target_limits,
            low,
            high,
        } => json!({
            "type": "analog_dialog", "prompt": prompt,
            "use_target_limits": use_target_limits, "low": num(*low), "high": num(*high),
        }),
        AssignMethod::DigitalDialog { text_on, text_off } => {
            json!({"type": "digital_dialog", "text_on": text_on, "text_off": text_off})
        }
        AssignMethod::LegacySlider => json!({"type": "legacy_slider"}),
        AssignMethod::TextDialog { prompt } => json!({"type": "text_dialog", "prompt": prompt}),
        AssignMethod::Preset(p) => json!({"type": "preset", "value": param_json(p)}),
        AssignMethod::Add(p) => json!({"type": "add", "operand": param_json(p)}),
        AssignMethod::Sub(p) => json!({"type": "sub", "operand": param_json(p)}),
        AssignMethod::Mul(p) => json!({"type": "mul", "operand": param_json(p)}),
        AssignMethod::Div(p) => json!({"type": "div", "operand": param_json(p)}),
        AssignMethod::And(p) => json!({"type": "and", "operand": param_json(p)}),
        AssignMethod::Or(p) => json!({"type": "or", "operand": param_json(p)}),
        AssignMethod::Xor(p) => json!({"type": "xor", "operand": param_json(p)}),
        AssignMethod::Not => json!({"type": "not"}),
        AssignMethod::Cycle { low, high } => json!({"type": "cycle", "low": low, "high": high}),
        AssignMethod::EditBox { params } => {
            json!({"type": "edit_box", "params": params_json(params)})
        }
        AssignMethod::SliderBlock { params } => {
            json!({"type": "slider_block", "params": params_json(params)})
        }
    }
}

pub fn op_json(op: &ActionOp) -> Value {
    match op {
        ActionOp::Assign {
            target,
            method,
            confirm,
        } => json!({
            "type": "assign", "target": target, "confirm": confirm, "method": method_json(method),
        }),
        ActionOp::OpenPicture { name } => json!({"type": "open_picture", "name": name}),
        ActionOp::ClosePicture { name, current } => {
            json!({"type": "close_picture", "name": name, "current": current})
        }
        ActionOp::OpenGalleryWindow { name, params } => {
            json!({"type": "open_gallery_window", "name": name, "params": params_json(params)})
        }
        ActionOp::Logon { logoff, confirm } => {
            json!({"type": "logon", "logoff": logoff, "confirm": confirm})
        }
        ActionOp::ExecProgram {
            file,
            args,
            confirm,
        } => json!({"type": "exec_program", "file": file, "args": args, "confirm": confirm}),
        ActionOp::RunScript { script } => json!({"type": "run_script", "script": script}),
        ActionOp::RunExpression { expression } => {
            json!({"type": "run_expression", "expression": expression})
        }
        ActionOp::PopupMessage {
            variant,
            text,
            params,
        } => json!({
            "type": "popup_message", "variant": variant, "text": text, "params": params_json(params),
        }),
        ActionOp::PopupVariable { variant, params } => {
            json!({"type": "popup_variable", "variant": variant, "params": params_json(params)})
        }
        ActionOp::Sound { code, params } => {
            json!({"type": "sound", "code": code, "params": params_json(params)})
        }
        ActionOp::Exit { mode } => json!({"type": "exit", "mode": mode}),
        ActionOp::SafetyOperation { params } => {
            json!({"type": "safety_operation", "params": params_json(params)})
        }
        ActionOp::Other { code, params } => {
            json!({"type": "other", "code": code, "params": params_json(params)})
        }
    }
}

pub fn action_json(action: &Action) -> Value {
    json!({
        "code": action.code,
        "category": action.category,
        "name": action.name,
        "comment": action.comment,
        "target": action.target,
        "condition": action.condition,
        "condition_type": action.condition_type,
        "delay_units": action.delay_units,
        "delay_ms": action.delay_ms(),
        "op": op_json(&action.op),
    })
}

pub fn event_json(event: &Event) -> Value {
    json!({
        "kind": event_kind_name(event.kind),
        "id": event.kind.id(),
        "para": event.para,
        "mode": event.mode,
        "actions": event.actions.iter().map(action_json).collect::<Vec<_>>(),
    })
}
