//! The drafts of a resolved picture event (`POST /pictures/{name}/objects/{id}/resolve`), read
//! into what the page does with each one. Pure: nothing is executed here. An operation goes to
//! `/ops/prepare` only after the operator has given its value and confirmed it.

use crate::model::OpRequest;
use serde_json::Value;

/// One thing a picture action asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Draft {
    /// Show another picture (a popup opens beside the canvas).
    OpenPicture { name: String, known: bool },
    /// Close the popup that shows this picture.
    ClosePicture { name: String },
    /// A gallery instance window: not shown by this client yet.
    OpenInstance { name: String },
    /// A write, through the two-step operation API.
    Operation(Operation),
    /// An action the backend does not run, with the reason.
    Unsupported { label: String, reason: String },
}

/// An operation draft, with what the operator must still supply.
#[derive(Debug, Clone, PartialEq)]
pub struct Operation {
    /// The request as the server drafted it (`value` is still empty for a dialog).
    pub request: OpRequest,
    /// The vendor action's name, shown as the dialog title.
    pub label: String,
    pub dialog: Dialog,
    /// The present value of the target, when the server had one.
    pub current: Option<f64>,
}

/// How the operator gives the value of an operation.
#[derive(Debug, Clone, PartialEq)]
pub enum Dialog {
    /// The request already carries its value.
    None,
    /// Type a number between `low` and `high`.
    Analog { prompt: String, low: f64, high: f64 },
    /// Choose between writing 1 (`text_on`) and 0 (`text_off`).
    Digital { text_on: String, text_off: String },
}

/// Read the drafts of a resolved event, in the order the vendor runs them.
pub fn parse(drafts: &[Value]) -> Vec<Draft> {
    drafts.iter().map(parse_one).collect()
}

fn parse_one(draft: &Value) -> Draft {
    let label = draft
        .get("action")
        .and_then(|action| action.get("name"))
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty());
    match draft.get("kind").and_then(Value::as_str) {
        Some("navigate") => parse_navigate(draft.get("navigate")),
        Some("op") => parse_op(draft, label),
        Some("unsupported") => Draft::Unsupported {
            label: label.unwrap_or("动作").to_owned(),
            reason: draft
                .get("unsupported")
                .and_then(Value::as_str)
                .unwrap_or("不支持的动作")
                .to_owned(),
        },
        _ => Draft::Unsupported {
            label: label.unwrap_or("动作").to_owned(),
            reason: "未知的草稿类型".to_owned(),
        },
    }
}

fn parse_navigate(navigate: Option<&Value>) -> Draft {
    let text = |key: &str| {
        navigate
            .and_then(|nav| nav.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    match navigate
        .and_then(|nav| nav.get("action"))
        .and_then(Value::as_str)
    {
        Some("open_picture") => Draft::OpenPicture {
            name: text("picture"),
            known: navigate
                .and_then(|nav| nav.get("known"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
        },
        Some("close_picture") => Draft::ClosePicture {
            name: text("picture"),
        },
        Some("open_instance_window") => Draft::OpenInstance { name: text("name") },
        _ => Draft::Unsupported {
            label: "画面跳转".to_owned(),
            reason: "未知的画面跳转".to_owned(),
        },
    }
}

fn parse_op(draft: &Value, label: Option<&str>) -> Draft {
    let Some(op) = draft.get("op") else {
        return Draft::Unsupported {
            label: label.unwrap_or("操作").to_owned(),
            reason: "草稿没有操作内容".to_owned(),
        };
    };
    let request: OpRequest = match serde_json::from_value(op.clone()) {
        Ok(request) => request,
        Err(error) => {
            return Draft::Unsupported {
                label: label.unwrap_or("操作").to_owned(),
                reason: format!("操作内容无法读取：{error}"),
            }
        }
    };
    let label = label.unwrap_or(request.operation.as_str()).to_owned();
    let dialog_value = draft.get("dialog");
    let current = dialog_value
        .and_then(|dialog| dialog.get("current"))
        .or_else(|| draft.get("basis").and_then(|basis| basis.get("current")))
        .and_then(Value::as_f64);
    let dialog = match dialog_value
        .and_then(|dialog| dialog.get("kind"))
        .and_then(Value::as_str)
    {
        Some("analog") => {
            let limits = dialog_value.and_then(|dialog| dialog.get("limits"));
            let number = |key: &str| limits.and_then(|l| l.get(key)).and_then(Value::as_f64);
            match (number("low"), number("high")) {
                (Some(low), Some(high)) if low <= high => Dialog::Analog {
                    prompt: dialog_value
                        .and_then(|dialog| dialog.get("prompt"))
                        .and_then(Value::as_str)
                        .filter(|text| !text.trim().is_empty())
                        .unwrap_or(&label)
                        .to_owned(),
                    low,
                    high,
                },
                _ => {
                    return Draft::Unsupported {
                        label,
                        reason: "数值范围无效，不能输入".to_owned(),
                    }
                }
            }
        }
        Some("digital") => Dialog::Digital {
            text_on: dialog_value
                .and_then(|dialog| dialog.get("text_on"))
                .and_then(Value::as_str)
                .unwrap_or("1")
                .to_owned(),
            text_off: dialog_value
                .and_then(|dialog| dialog.get("text_off"))
                .and_then(Value::as_str)
                .unwrap_or("0")
                .to_owned(),
        },
        _ => Dialog::None,
    };
    if matches!(dialog, Dialog::None) && request.value.is_none() && request.operation != "pulse" {
        let reason = if draft.get("needs_current_value").and_then(Value::as_bool) == Some(true) {
            "需要当前值来计算新值，服务端现在没有实时值"
        } else {
            "没有可以写入的值"
        };
        return Draft::Unsupported {
            label,
            reason: reason.to_owned(),
        };
    }
    Draft::Operation(Operation {
        request,
        label,
        dialog,
        current,
    })
}

/// Read a typed value: a finite number inside `[low, high]`, else the reason it is refused.
pub fn parse_within(text: &str, low: f64, high: f64) -> Result<f64, String> {
    let value: f64 = text
        .trim()
        .parse()
        .map_err(|_| "请输入一个数字".to_owned())?;
    if !value.is_finite() {
        return Err("请输入一个有限的数字".to_owned());
    }
    if value < low || value > high {
        return Err(format!(
            "值必须在 {} 到 {} 之间",
            format_number(low),
            format_number(high)
        ));
    }
    Ok(value)
}

/// A number as the dialogs show it: whole numbers without decimals.
pub fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn navigation_drafts_read_the_picture_names() {
        let drafts = parse(&[
            json!({"kind": "navigate", "navigate": {"action": "open_picture", "picture": "P1", "known": true}}),
            json!({"kind": "navigate", "navigate": {"action": "open_picture", "picture": "X", "known": false}}),
            json!({"kind": "navigate", "navigate": {"action": "close_picture", "picture": "P1", "current": true}}),
            json!({"kind": "navigate", "navigate": {"action": "open_instance_window", "name": "G"}}),
        ]);
        assert_eq!(
            drafts,
            vec![
                Draft::OpenPicture {
                    name: "P1".into(),
                    known: true
                },
                Draft::OpenPicture {
                    name: "X".into(),
                    known: false
                },
                Draft::ClosePicture { name: "P1".into() },
                Draft::OpenInstance { name: "G".into() },
            ]
        );
    }

    #[test]
    fn an_analog_operation_asks_for_its_value_within_the_limits() {
        let drafts = parse(&[json!({
            "kind": "op",
            "confirm": true,
            "action": {"name": "设定值", "comment": ""},
            "op": {"target": "S0_1_2", "operation": "write", "value": null, "pulse_ms": null, "origin": "picture:P/object:1/event:left_click"},
            "dialog": {"kind": "analog", "prompt": "输入设定值", "use_target_limits": false,
                       "limits": {"low": 0, "high": 100, "source": "action"},
                       "current": 42.5},
        })]);
        match &drafts[0] {
            Draft::Operation(op) => {
                assert_eq!(op.label, "设定值");
                assert_eq!(op.request.value, None);
                assert_eq!(op.current, Some(42.5));
                assert_eq!(
                    op.dialog,
                    Dialog::Analog {
                        prompt: "输入设定值".into(),
                        low: 0.0,
                        high: 100.0
                    }
                );
            }
            other => panic!("expected an operation, got {other:?}"),
        }
    }

    #[test]
    fn a_pulse_and_a_preset_carry_their_value_without_a_dialog() {
        let drafts = parse(&[
            json!({"kind": "op", "action": {"name": "启动"}, "dialog": null,
                   "op": {"target": "S0_1_2", "operation": "pulse", "value": 1.0, "pulse_ms": 500, "origin": null}}),
            json!({"kind": "op", "action": {"name": "置1"}, "dialog": null,
                   "op": {"target": "T1", "operation": "write", "value": 1.0, "pulse_ms": null, "origin": null}}),
        ]);
        match (&drafts[0], &drafts[1]) {
            (Draft::Operation(pulse), Draft::Operation(write)) => {
                assert_eq!(pulse.request.pulse_ms, Some(500));
                assert_eq!(pulse.dialog, Dialog::None);
                assert_eq!(write.request.value, Some(1.0));
            }
            other => panic!("expected two operations, got {other:?}"),
        }
    }

    #[test]
    fn a_derived_value_without_a_live_value_is_unsupported_with_the_reason() {
        let drafts = parse(&[json!({
            "kind": "op", "action": {"name": "加"}, "dialog": null,
            "needs_current_value": true,
            "op": {"target": "T1", "operation": "write", "value": null, "pulse_ms": null, "origin": null},
        })]);
        match &drafts[0] {
            Draft::Unsupported { label, reason } => {
                assert_eq!(label, "加");
                assert!(reason.contains("实时值"), "{reason}");
            }
            other => panic!("expected unsupported, got {other:?}"),
        }
    }

    #[test]
    fn unsupported_and_unknown_drafts_keep_their_reason() {
        let drafts = parse(&[
            json!({"kind": "unsupported", "action": {"name": "脚本"}, "unsupported": "脚本不执行"}),
            json!({"kind": "mystery"}),
        ]);
        assert_eq!(
            drafts[0],
            Draft::Unsupported {
                label: "脚本".into(),
                reason: "脚本不执行".into()
            }
        );
        assert!(matches!(drafts[1], Draft::Unsupported { .. }));
    }

    #[test]
    fn typed_values_are_checked_against_the_limits() {
        assert_eq!(parse_within(" 12.5 ", 0.0, 100.0), Ok(12.5));
        assert!(parse_within("101", 0.0, 100.0)
            .unwrap_err()
            .contains("0 到 100"));
        assert!(parse_within("abc", 0.0, 100.0).is_err());
        assert!(parse_within("NaN", 0.0, 100.0).is_err());
        assert_eq!(format_number(3.0), "3");
        assert_eq!(format_number(-0.5), "-0.5");
    }
}
