//! Rules of the faceplate page: how a block is classified, what its
//! status code means, when an operation may be offered, and how a refusal reads to the operator.
//!
//! The status table is the one `snet_apu::faceplate::drive_status_text` uses (the vendor
//! `Language/0/9.ini` `MVDRV_QS` text). It is repeated here because the editor depends on the
//! client, not on the engine.

use crate::model::{
    CommitReport, FaceplateDetail, OperationInfo, PinDetail, PlannedStep, StepAction, StepReport,
};
use crate::ClientError;
use serde_json::Value;

/// Smallest value the vendor faceplate still reads as boolean true (`1.1755e-38`).
pub const BOOL_THRESHOLD: f64 = 1.1755e-38;

/// A boolean pin is on when its value is above the vendor threshold.
pub fn bool_on(value: f64) -> bool {
    value.is_finite() && value > BOOL_THRESHOLD
}

// ------------------------------------------------------------------------------------------
// Classification
// ------------------------------------------------------------------------------------------

/// The filter row above the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KindFilter {
    All,
    Pid,
    Motor,
    Valve,
    Drive,
}

impl KindFilter {
    pub const ALL: [KindFilter; 5] = [
        KindFilter::All,
        KindFilter::Pid,
        KindFilter::Motor,
        KindFilter::Valve,
        KindFilter::Drive,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Pid => "PID 回路",
            Self::Motor => "电机",
            Self::Valve => "阀门",
            Self::Drive => "驱动块",
        }
    }

    /// Whether a faceplate of server kind `kind` (`pid1`, `mvdrv`, …) is shown under this filter.
    pub fn matches(self, kind: &str) -> bool {
        match self {
            Self::All => true,
            Self::Pid => CardKind::of(kind) == CardKind::Pid,
            Self::Motor => CardKind::of(kind) == CardKind::Motor,
            Self::Valve => CardKind::of(kind) == CardKind::Valve,
            Self::Drive => CardKind::of(kind) == CardKind::Drive,
        }
    }
}

/// How a card is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardKind {
    /// `PID1`: setpoint, measurement, output and mode.
    Pid,
    /// A function block with `SR1`/`SP1` command inputs.
    Motor,
    /// A function block with `OP1`/`CL1` command inputs.
    Valve,
    /// The `MVDRV` / `DVDRV` drive blocks.
    Drive,
    Other,
}

impl CardKind {
    pub fn of(kind: &str) -> Self {
        match kind {
            "pid1" => Self::Pid,
            "motor_block" => Self::Motor,
            "valve_block" => Self::Valve,
            "mvdrv" | "dvdrv" => Self::Drive,
            _ => Self::Other,
        }
    }

    /// Short tag shown on the card.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Pid => "PID",
            Self::Motor => "电机",
            Self::Valve => "阀",
            Self::Drive => "驱动",
            Self::Other => "其他",
        }
    }
}

/// Name of the server kind for the detail panel (`mvdrv` is shown as `MVDRV`).
pub fn kind_name(kind: &str) -> String {
    match kind {
        "pid1" => "PID1".to_owned(),
        "motor_block" => "电机功能块".to_owned(),
        "valve_block" => "阀功能块".to_owned(),
        "mvdrv" => "MVDRV".to_owned(),
        "dvdrv" => "DVDRV".to_owned(),
        other => other.to_owned(),
    }
}

/// Chinese label of a vendor pin, where the vendor panel names it. Pins the panel does not name
/// keep their vendor name.
pub fn pin_label(card: CardKind, name: &str) -> Option<&'static str> {
    match card {
        CardKind::Pid => match name {
            "PV" => Some("测量"),
            "SV" => Some("设定"),
            "MV" => Some("输出"),
            "Q" => Some("输出 Q"),
            "KP" => Some("比例"),
            "TI" => Some("积分"),
            "TD" => Some("微分"),
            "IS" => Some("积数"),
            "DE" => Some("滞区"),
            "MH" => Some("上限"),
            "ML" => Some("下限"),
            "PS" => Some("正反"),
            "AM" => Some("模式"),
            _ => None,
        },
        _ => match name {
            "OM" => Some("远程"),
            "DF" => Some("状况"),
            "OE" => Some("允许"),
            "ESD" => Some("联关"),
            "ESO" => Some("联开"),
            "STP" => Some("中停"),
            "AM" => Some("自动"),
            "OP1" => Some("开启"),
            "OP2" => Some("自开"),
            "CL1" => Some("关闭"),
            "CL2" => Some("自关"),
            "OPF" => Some("开到位"),
            "CLF" => Some("关到位"),
            "DOT" => Some("时限"),
            "QOC" => Some("驱动"),
            "QOP" => Some("驱开"),
            "QCL" => Some("驱关"),
            "DS" => Some("状态"),
            _ => None,
        },
    }
}

// ------------------------------------------------------------------------------------------
// Values
// ------------------------------------------------------------------------------------------

/// `DS` text of the drive faceplate (`Language/0/9.ini` `MVDRV_QS`).
pub fn drive_status_text(ds: u32) -> &'static str {
    match ds {
        1 => "就地状态",
        2 => "故障状态",
        3 => "紧急停车",
        4 => "操作禁止",
        5 => "就绪状态",
        6 => "中停过程",
        7 => "开启过程",
        8 => "开启成功",
        9 => "开启故障",
        10 => "闭合过程",
        11 => "闭合成功",
        12 => "闭合故障",
        _ => "非法状态",
    }
}

/// The status code of a `DS` value: the nearest whole number, when it is a sane code.
pub fn ds_code(value: f64) -> Option<u32> {
    if !value.is_finite() {
        return None;
    }
    let rounded = value.round();
    (0.0..=255.0).contains(&rounded).then_some(rounded as u32)
}

/// What a drive's status code means for the operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveState {
    Running,
    Stopped,
    Moving,
    Fault,
    Local,
    Locked,
    Unknown,
}

impl DriveState {
    pub fn of(ds: u32) -> Self {
        match ds {
            2 | 3 | 9 | 12 => Self::Fault,
            6 | 7 | 10 => Self::Moving,
            8 => Self::Running,
            5 | 11 => Self::Stopped,
            4 => Self::Locked,
            1 => Self::Local,
            _ => Self::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "运行",
            Self::Stopped => "停止",
            Self::Moving => "动作中",
            Self::Fault => "故障",
            Self::Local => "就地",
            Self::Locked => "禁止",
            Self::Unknown => "未知",
        }
    }
}

/// Loop mode of a PID: `AM` 0 is automatic, 1 is manual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Manual,
    Unknown,
}

pub fn pid_mode(am: Option<f64>) -> Mode {
    match am {
        Some(value) if bool_on(value) => Mode::Manual,
        Some(_) => Mode::Auto,
        None => Mode::Unknown,
    }
}

/// Drive mode: `AM` 1 is automatic (the commands then come from the interlock), 0 is manual.
pub fn drive_mode(am: Option<f64>) -> Mode {
    match am {
        Some(value) if bool_on(value) => Mode::Auto,
        Some(_) => Mode::Manual,
        None => Mode::Unknown,
    }
}

pub fn mode_label(mode: Mode, auto_text: &'static str, manual_text: &'static str) -> &'static str {
    match mode {
        Mode::Auto => auto_text,
        Mode::Manual => manual_text,
        Mode::Unknown => "模式未知",
    }
}

/// Where a value sits on its engineering range, `0.0..=1.0`. `None` when the range is missing or
/// empty, or the value is not finite.
pub fn bar_fraction(value: Option<f64>, range: Option<(f64, f64)>) -> Option<f32> {
    let value = value.filter(|v| v.is_finite())?;
    let (low, high) = range?;
    if !(low.is_finite() && high.is_finite()) || high <= low {
        return None;
    }
    Some((((value - low) / (high - low)).clamp(0.0, 1.0)) as f32)
}

/// Engineering range of a pin as the server sent it.
pub fn pin_range(pin: &PinDetail) -> Option<(f64, f64)> {
    pin.range
        .filter(|(low, high)| low.is_finite() && high.is_finite())
}

// ------------------------------------------------------------------------------------------
// Pins of a detail
// ------------------------------------------------------------------------------------------

pub fn find_pin<'a>(detail: &'a FaceplateDetail, name: &str) -> Option<&'a PinDetail> {
    detail
        .pins
        .iter()
        .find(|pin| pin.name.eq_ignore_ascii_case(name))
}

/// Every point name a detail binds, once each, sorted, for the live watch.
pub fn bound_tags(detail: &FaceplateDetail) -> Vec<String> {
    let mut seen = std::collections::BTreeMap::new();
    for tag in detail.pins.iter().filter_map(|pin| pin.tag.as_deref()) {
        let tag = tag.trim();
        if !tag.is_empty() {
            seen.entry(tag.to_uppercase())
                .or_insert_with(|| tag.to_owned());
        }
    }
    seen.into_values().collect()
}

// ------------------------------------------------------------------------------------------
// Operations
// ------------------------------------------------------------------------------------------

/// The number the operator types for an operation, when it has one.
#[derive(Clone, Debug, PartialEq)]
pub struct OperandSpec {
    pub name: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

pub fn operand_spec(op: &OperationInfo) -> Option<OperandSpec> {
    let map = op.operand.as_object()?;
    Some(OperandSpec {
        name: map
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("数值")
            .to_owned(),
        min: map.get("min").and_then(Value::as_f64),
        max: map.get("max").and_then(Value::as_f64),
    })
}

/// Parse and check the typed value. The text is trimmed; it must be a finite number inside the
/// operand's range.
pub fn parse_operand(text: &str, spec: &OperandSpec) -> Result<f64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("请输入{}的数值", spec.name));
    }
    let value: f64 = text
        .parse()
        .map_err(|_| format!("{} 不是数字：{text}", spec.name))?;
    if !value.is_finite() {
        return Err(format!("{} 必须是有限数值", spec.name));
    }
    let below = spec.min.is_some_and(|min| value < min);
    let above = spec.max.is_some_and(|max| value > max);
    if below || above {
        let low = spec.min.map_or("-∞".to_owned(), |min| format!("{min}"));
        let high = spec.max.map_or("+∞".to_owned(), |max| format!("{max}"));
        return Err(format!("{} 超出范围 {low} … {high}", spec.name));
    }
    Ok(value)
}

/// Whether the operation writes an absolute value with the operand (its steps are `Operand`).
pub fn is_derived(origin: &Value) -> bool {
    origin.as_str() == Some("derived")
}

pub fn origin_text(origin: &Value) -> &'static str {
    match origin.as_str() {
        Some("vendor_faceplate") => "厂商面板",
        Some("vendor_popup_picture") => "厂商弹窗画面",
        Some("derived") => "按块文档推出",
        _ => "来源未知",
    }
}

/// Preconditions as text (`AM = 0`). Unknown shapes are left out rather than guessed at.
pub fn requires_text(requires: &[Value]) -> Vec<String> {
    requires.iter().filter_map(requires_one).collect()
}

fn requires_one(value: &Value) -> Option<String> {
    let map = value.as_object()?;
    if let Some(inner) = map.get("pin_equals") {
        let pin = inner.get("pin")?.as_str()?;
        let expected = inner.get("value")?.as_f64()?;
        return Some(format!("前提：{pin} = {expected}"));
    }
    if let Some(inner) = map.get("function_zone") {
        let name = inner.get("name").and_then(Value::as_str).unwrap_or("?");
        return Some(format!("前提：功能组 {name}"));
    }
    None
}

/// Everything the gate needs to decide whether an operation can be executed right now.
pub struct OpContext {
    pub writes_enabled: bool,
    pub signed_in: bool,
    pub has_capability: bool,
    /// A prepare or commit for this object is in flight.
    pub busy: bool,
}

/// The reasons an operation cannot run now, in the order the operator should read them. Empty
/// means it can run. The server's own `blocked_by` comes first and is shown as it is.
pub fn blockers(op: &OperationInfo, ctx: &OpContext, input_error: Option<&str>) -> Vec<String> {
    let mut reasons = op.blocked_by.clone();
    if !op.available && reasons.is_empty() {
        reasons.push("当前状态下不可用".to_owned());
    }
    if !ctx.writes_enabled {
        reasons.push("服务器未开启写能力，只能查看（writes_disabled）".to_owned());
    }
    if !ctx.signed_in {
        reasons.push("未登录：请先在“连接”页登录".to_owned());
    } else if !ctx.has_capability {
        reasons.push(format!("当前账号缺少权限：{}", op.capability));
    }
    if ctx.busy {
        reasons.push("该对象正有操作在准备或执行".to_owned());
    }
    if let Some(error) = input_error {
        reasons.push(error.to_owned());
    }
    reasons
}

/// One planned step in words, for the confirm dialog and the result table.
pub fn describe_step(step: &PlannedStep) -> String {
    let wait = if step.delay_ms > 0 {
        format!("等待 {} ms，", step.delay_ms)
    } else {
        String::new()
    };
    let action = match &step.action {
        StepAction::Write { value } => format!("写 {} = {value}", step.tag),
        StepAction::WriteRelative { delta } => format!("写 {} = 当前值 {delta:+}", step.tag),
        StepAction::Force { value, seconds } => {
            format!("强制 {} = {value}，{seconds} 秒", step.tag)
        }
        StepAction::Release => format!("解除强制 {}", step.tag),
    };
    let pin = step
        .pin
        .as_deref()
        .map(|pin| format!("（引脚 {pin}）"))
        .unwrap_or_default();
    let via = step
        .via
        .as_deref()
        .map(|via| format!("，经 {via}"))
        .unwrap_or_default();
    format!("{wait}{action}{pin}{via}")
}

/// The value a step writes, for the old → new line of the dialog. Relative steps show the delta.
pub fn step_target_text(step: &PlannedStep) -> Option<String> {
    match &step.action {
        StepAction::Write { value } => Some(format!("{value}")),
        StepAction::WriteRelative { delta } => Some(format!("当前值 {delta:+}")),
        _ => None,
    }
}

pub fn step_state_label(state: &str) -> &'static str {
    match state {
        "ok" => "成功",
        "failed" => "失败",
        "skipped" => "跳过",
        _ => "未知",
    }
}

// ------------------------------------------------------------------------------------------
// Refusals and results
// ------------------------------------------------------------------------------------------

/// A refusal or failure as the operator reads it: a title, and the server's words when it has
/// some.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Explained {
    pub title: String,
    pub detail: Option<String>,
}

/// Map a client error to words. The codes are the ones the server sends (see
/// `snet_hmi::core::ApiError`); a code the page does not know keeps the server's message.
pub fn explain(error: &ClientError) -> Explained {
    match error {
        ClientError::Api {
            status,
            code,
            message,
            ..
        } => {
            let (title, detail) = match (*status, code.as_str()) {
                (503, "writes_disabled") => ("服务器未开启写能力，操作没有发送", Some(message)),
                (403, _) => ("没有权限执行此操作，操作没有发送", Some(message)),
                (409, "conflict") => (
                    "该对象上已有操作在准备或执行（忙），操作没有发送，请稍后再试",
                    Some(message),
                ),
                (409, _) => ("当前状态下不能执行，操作没有发送", Some(message)),
                (410, _) => ("操作已过期（超过 60 秒未提交），没有发送，请重新准备", None),
                (404, _) => ("操作不存在，或已经提交过", Some(message)),
                (401, _) => ("未登录或会话已过期，请到“连接”页重新登录", None),
                (400, "out_of_range") => ("输入值超出允许范围，操作没有发送", Some(message)),
                (400, _) => ("服务器拒绝了这次请求，操作没有发送", Some(message)),
                (502, "write_failed") => (
                    "写出失败：部分步骤可能没有执行，见下方步骤结果",
                    Some(message),
                ),
                _ => ("服务器返回错误", Some(message)),
            };
            Explained {
                title: title.to_owned(),
                detail: detail.filter(|text| !text.trim().is_empty()).cloned(),
            }
        }
        other => Explained {
            title: "无法连接服务器，操作结果未知，请刷新后核对现场".to_owned(),
            detail: Some(other.to_string()),
        },
    }
}

/// The outcome of one operation, kept per object to show under its operation list.
#[derive(Clone, Debug, PartialEq)]
pub struct OpOutcome {
    pub title: String,
    pub success: bool,
    pub headline: String,
    pub steps: Vec<StepReport>,
    /// The `0` that ends a pulse did not go out: the point may be left at `1`.
    pub pulse_reset_failed: bool,
    pub finished_at: String,
}

/// The outcome of a commit that returned a report.
pub fn outcome_from_report(title: &str, report: &CommitReport, at: &str) -> OpOutcome {
    let headline = if report.ok {
        "执行完成".to_owned()
    } else {
        report
            .error
            .clone()
            .unwrap_or_else(|| "执行失败".to_owned())
    };
    OpOutcome {
        title: title.to_owned(),
        success: report.ok,
        headline,
        steps: report.steps.clone(),
        pulse_reset_failed: report.pulse_reset_failed,
        finished_at: at.to_owned(),
    }
}

/// The outcome of a prepare or commit that failed. A failed commit also carries the report of
/// the steps that did and did not go out.
pub fn outcome_from_error(title: &str, error: &ClientError, at: &str) -> OpOutcome {
    let explained = explain(error);
    let headline = match &explained.detail {
        Some(detail) => format!("{}（{detail}）", explained.title),
        None => explained.title,
    };
    let (steps, pulse_reset_failed) = match error.commit_report() {
        Some(report) => (report.steps, report.pulse_reset_failed),
        None => (Vec::new(), false),
    };
    OpOutcome {
        title: title.to_owned(),
        success: false,
        headline,
        steps,
        pulse_reset_failed,
        finished_at: at.to_owned(),
    }
}

/// Wording of the loud banner for a pulse whose reset step failed.
pub fn pulse_banner(target: &str) -> (String, String) {
    (
        format!("脉冲复位失败：{target} 可能停在 1"),
        "这是一次脉冲操作，结束的那一个 0 没有写出。请立即到现场确认该点的实际状态，并在需要时手动写 0；页面不会自动重试。".to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OperationInfo, StepReport};
    use serde_json::json;

    fn op(id: &str) -> OperationInfo {
        OperationInfo {
            id: id.to_owned(),
            kind: id.to_owned(),
            label: id.to_owned(),
            origin: json!("vendor_faceplate"),
            capability: "setpoint".to_owned(),
            confirm: "ack".to_owned(),
            available: true,
            writable_now: true,
            blocked_by: Vec::new(),
            operand: Value::Null,
            steps: Vec::new(),
            requires: Vec::new(),
            notes: Vec::new(),
        }
    }

    fn ready() -> OpContext {
        OpContext {
            writes_enabled: true,
            signed_in: true,
            has_capability: true,
            busy: false,
        }
    }

    #[test]
    fn drive_status_table_matches_the_vendor_text() {
        let expected = [
            (1, "就地状态"),
            (2, "故障状态"),
            (3, "紧急停车"),
            (4, "操作禁止"),
            (5, "就绪状态"),
            (6, "中停过程"),
            (7, "开启过程"),
            (8, "开启成功"),
            (9, "开启故障"),
            (10, "闭合过程"),
            (11, "闭合成功"),
            (12, "闭合故障"),
            (0, "非法状态"),
            (13, "非法状态"),
        ];
        for (code, text) in expected {
            assert_eq!(drive_status_text(code), text, "code {code}");
        }
    }

    #[test]
    fn drive_states_group_the_status_codes() {
        assert_eq!(DriveState::of(2), DriveState::Fault);
        assert_eq!(DriveState::of(9), DriveState::Fault);
        assert_eq!(DriveState::of(7), DriveState::Moving);
        assert_eq!(DriveState::of(8), DriveState::Running);
        assert_eq!(DriveState::of(11), DriveState::Stopped);
        assert_eq!(DriveState::of(4), DriveState::Locked);
        assert_eq!(DriveState::of(99), DriveState::Unknown);
    }

    #[test]
    fn ds_codes_round_and_reject_nonsense() {
        assert_eq!(ds_code(8.0), Some(8));
        assert_eq!(ds_code(7.6), Some(8));
        assert_eq!(ds_code(f64::NAN), None);
        assert_eq!(ds_code(-1.0), None);
        assert_eq!(ds_code(1000.0), None);
    }

    #[test]
    fn pid_mode_reads_am_one_as_manual() {
        assert_eq!(pid_mode(Some(0.0)), Mode::Auto);
        assert_eq!(pid_mode(Some(1.0)), Mode::Manual);
        assert_eq!(pid_mode(None), Mode::Unknown);
        assert_eq!(drive_mode(Some(1.0)), Mode::Auto);
        assert_eq!(drive_mode(Some(0.0)), Mode::Manual);
    }

    #[test]
    fn bool_pins_use_the_vendor_threshold() {
        assert!(bool_on(1.0));
        assert!(!bool_on(0.0));
        assert!(!bool_on(BOOL_THRESHOLD));
        assert!(!bool_on(f64::NAN));
    }

    #[test]
    fn bars_sit_on_the_engineering_range_and_clamp() {
        assert_eq!(bar_fraction(Some(50.0), Some((0.0, 100.0))), Some(0.5));
        assert_eq!(bar_fraction(Some(150.0), Some((0.0, 100.0))), Some(1.0));
        assert_eq!(bar_fraction(Some(-5.0), Some((0.0, 100.0))), Some(0.0));
        assert_eq!(bar_fraction(Some(5.0), Some((10.0, 10.0))), None);
        assert_eq!(bar_fraction(Some(5.0), None), None);
        assert_eq!(bar_fraction(None, Some((0.0, 1.0))), None);
    }

    #[test]
    fn kind_filters_follow_the_server_kinds() {
        assert!(KindFilter::Pid.matches("pid1"));
        assert!(!KindFilter::Pid.matches("mvdrv"));
        assert!(KindFilter::Drive.matches("mvdrv"));
        assert!(KindFilter::Drive.matches("dvdrv"));
        assert!(KindFilter::Motor.matches("motor_block"));
        assert!(KindFilter::Valve.matches("valve_block"));
        assert!(KindFilter::All.matches("anything"));
    }

    #[test]
    fn pin_labels_follow_the_vendor_panels() {
        assert_eq!(pin_label(CardKind::Pid, "SV"), Some("设定"));
        assert_eq!(pin_label(CardKind::Pid, "AM"), Some("模式"));
        assert_eq!(pin_label(CardKind::Drive, "AM"), Some("自动"));
        assert_eq!(pin_label(CardKind::Motor, "RF"), None);
    }

    #[test]
    fn operand_is_parsed_and_checked_against_the_range() {
        let spec = OperandSpec {
            name: "SV".to_owned(),
            min: Some(0.0),
            max: Some(100.0),
        };
        assert_eq!(parse_operand(" 12.5 ", &spec), Ok(12.5));
        assert!(parse_operand("", &spec).unwrap_err().contains("SV"));
        assert!(parse_operand("abc", &spec).is_err());
        assert!(parse_operand("NaN", &spec).is_err());
        assert!(parse_operand("-1", &spec).unwrap_err().contains("超出范围"));
        assert!(parse_operand("100.5", &spec).is_err());
    }

    #[test]
    fn operand_spec_comes_from_the_operation_json() {
        let mut operation = op("set_setpoint");
        assert!(operand_spec(&operation).is_none());
        operation.operand = json!({"name": "SV", "min": 0.0, "max": 100.0});
        let spec = operand_spec(&operation).expect("operand");
        assert_eq!(spec.name, "SV");
        assert_eq!(spec.max, Some(100.0));
    }

    #[test]
    fn blocked_operations_keep_the_server_reason_first() {
        let mut operation = op("set_setpoint");
        operation.available = false;
        operation.blocked_by = vec!["整型点暂不写入".to_owned()];
        let reasons = blockers(&operation, &ready(), None);
        assert_eq!(reasons, vec!["整型点暂不写入".to_owned()]);
    }

    #[test]
    fn writes_disabled_and_missing_rights_are_reasons() {
        let operation = op("start");
        let ctx = OpContext {
            writes_enabled: false,
            signed_in: true,
            has_capability: false,
            busy: true,
        };
        let reasons = blockers(&operation, &ctx, Some("请输入数值"));
        assert!(reasons.iter().any(|r| r.contains("writes_disabled")));
        assert!(reasons.iter().any(|r| r.contains("缺少权限：setpoint")));
        assert!(reasons.iter().any(|r| r.contains("正有操作")));
        assert!(reasons.iter().any(|r| r == "请输入数值"));
        assert!(blockers(&operation, &ready(), None).is_empty());
    }

    #[test]
    fn a_signed_out_user_is_told_to_log_in() {
        let ctx = OpContext {
            writes_enabled: true,
            signed_in: false,
            has_capability: false,
            busy: false,
        };
        let reasons = blockers(&op("start"), &ctx, None);
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("未登录"));
    }

    #[test]
    fn refusals_read_in_words_by_code() {
        let refused = |status, code: &str| ClientError::Api {
            status,
            code: code.to_owned(),
            message: "server says so".to_owned(),
            body: None,
        };
        assert!(explain(&refused(503, "writes_disabled"))
            .title
            .contains("写能力"));
        assert!(explain(&refused(403, "forbidden"))
            .title
            .contains("没有权限"));
        assert!(explain(&refused(409, "conflict")).title.contains("忙"));
        assert!(explain(&refused(410, "expired")).title.contains("过期"));
        let stale = explain(&refused(410, "expired"));
        assert_eq!(stale.detail, None);
        assert_eq!(
            explain(&refused(403, "forbidden")).detail.as_deref(),
            Some("server says so")
        );
    }

    #[test]
    fn a_failed_commit_keeps_its_step_report() {
        let body = json!({
            "error": {"code": "write_failed", "message": "reply timeout"},
            "op": {
                "op_id": "1", "target": "S0_A_1", "operation": "pulse", "ok": false,
                "state": "failed", "pulse_reset_failed": true, "error": "reply timeout",
                "steps": [{
                    "index": 1, "tag": "M_OP1", "pin": "OP1", "description": "write",
                    "value": 0.0, "state": "failed", "status": null, "detail": "",
                    "error": "timeout", "pulse_reset": true
                }]
            }
        });
        let error = ClientError::Api {
            status: 502,
            code: "write_failed".to_owned(),
            message: "reply timeout".to_owned(),
            body: Some(body),
        };
        let outcome = outcome_from_error("开启", &error, "10:00:00");
        assert!(!outcome.success);
        assert!(outcome.pulse_reset_failed);
        assert_eq!(outcome.steps.len(), 1);
        assert!(outcome.headline.contains("写出失败"));
    }

    #[test]
    fn a_successful_report_gives_a_plain_headline() {
        let report = CommitReport {
            op_id: "1".to_owned(),
            target: "S0_A_1".to_owned(),
            operation: "set_setpoint".to_owned(),
            ok: true,
            state: "done".to_owned(),
            steps: vec![StepReport {
                index: 1,
                tag: "M_SV".to_owned(),
                pin: Some("SV".to_owned()),
                description: "write".to_owned(),
                value: Some(12.5),
                state: "ok".to_owned(),
                status: Some(0),
                detail: String::new(),
                error: None,
                pulse_reset: false,
            }],
            pulse_reset_failed: false,
            error: None,
            audit_warning: None,
        };
        let outcome = outcome_from_report("设定", &report, "10:00:00");
        assert!(outcome.success);
        assert_eq!(outcome.headline, "执行完成");
        assert_eq!(step_state_label(&outcome.steps[0].state), "成功");
    }

    #[test]
    fn steps_are_described_in_words() {
        let step = PlannedStep {
            pin: Some("SV".to_owned()),
            tag: "M_SV".to_owned(),
            tag_id: crate::model::TagId {
                station: 0,
                index: 1,
            },
            action: StepAction::Write { value: 12.5 },
            delay_ms: 0,
            via: None,
            pulse_reset: false,
        };
        assert_eq!(describe_step(&step), "写 M_SV = 12.5（引脚 SV）");
        assert_eq!(step_target_text(&step).as_deref(), Some("12.5"));
    }

    #[test]
    fn requires_are_shown_as_preconditions() {
        let requires = vec![json!({"pin_equals": {"pin": "AM", "value": 0.0}})];
        assert_eq!(requires_text(&requires), vec!["前提：AM = 0".to_owned()]);
    }

    #[test]
    fn derived_operations_are_flagged() {
        assert!(is_derived(&json!("derived")));
        assert!(!is_derived(&json!("vendor_faceplate")));
        assert_eq!(origin_text(&json!("derived")), "按块文档推出");
    }
}
