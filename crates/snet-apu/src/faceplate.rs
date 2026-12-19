//! Operator faceplates: what the vendor's PID panel, drive panel and record-point panel bind to,
//! and exactly which writes they perform.
//!
//! **Model only.** Nothing here sends anything: every operation is a plain data description of
//! the writes an operator action stands for (target record point, value, pulse timing), so a
//! front end can show it, confirm it and hand it to the write service.
//!
//! Source of the facts (format analysis of the operator-station files and observed writes):
//!
//! * the three window widgets (PID panel, drive panel and record-point panel) only
//!   *display* and open the popup; the popup binds by the **struct-pin InfoID**
//!   of an algorithm block instance and accepts exactly two block types, `PID1` (168) and `MVDRV`
//!   (67) — `DVDRV` (169) and the project's own `MotorA` / `ValveD` function blocks have **no**
//!   vendor faceplate, their popup pictures write plain record points instead;
//! * every faceplate write ends in a value write on the **record point linked to the
//!   block pin** (the pin must be bound to a record point, otherwise the write is
//!   refused), attribute 0 (the real-time value), and logs an operation event.
//!
//! The full write-up (what is still unconfirmed) is in
//! local notes.

use super::analysis::TagMap;
use super::{ApuBlock, ApuDocument, ApuPin, ApuPinKind, ApuPou, ApuPouKind};
use serde::Serialize;

/// Library type ID used to recognize a `PID1` faceplate.
pub const PID1_TYPE_ID: u32 = 168;
/// Library type id of `DVDRV` (0xA9). The vendor faceplate does **not** accept it.
pub const DVDRV_TYPE_ID: u32 = 169;
/// Library type id of `MVDRV` (0x43), the only drive block the vendor faceplate accepts.
pub const MVDRV_TYPE_ID: u32 = 67;

/// `PID1` inputs after `EN`, in template order. The struct-pin number is the position in
/// `[EN, ..inputs, Q]`: `EN` 0, `SV` 1, `PV` 2, `PS` 3, `AM` 4, `MV` 5, `KP` 6, `TI` 7, `TD` 8,
/// `IS` 9, `HS` 10, `LS` 11, `DE` 12, `MH` 13, `ML` 14, `Q` 15.
pub const PID1_INPUTS: [&str; 14] = [
    "SV", "PV", "PS", "AM", "MV", "KP", "TI", "TD", "IS", "HS", "LS", "DE", "MH", "ML",
];
pub const PID1_OUTPUTS: [&str; 1] = ["Q"];

/// `MVDRV` inputs after `EN`; struct pins `OM` 1 … `DOT` 14, outputs `QOC` 15 … `DS` 18.
pub const MVDRV_INPUTS: [&str; 14] = [
    "OM", "DF", "OE", "ESD", "ESO", "STP", "AM", "OP1", "OP2", "CL1", "CL2", "OPF", "CLF", "DOT",
];
/// `DVDRV` inputs after `EN` (note the order differs from `MVDRV`: no `ESO`, `ESD` before `OE`).
pub const DVDRV_INPUTS: [&str; 13] = [
    "OM", "DF", "ESD", "OE", "AM", "STP", "OP1", "OP2", "CL1", "CL2", "OPF", "CLF", "DOT",
];
pub const DRIVE_OUTPUTS: [&str; 4] = ["QOC", "QOP", "QCL", "DS"];

// ------------------------------------------------------------------------------------------
// InfoIDs
// ------------------------------------------------------------------------------------------

/// Struct-pin InfoID the faceplate widgets store:
/// `((0x80 | station & 0x3F) << 16 | unit & 0xBFFF) << 6 | pin & 0x3F`.
///
/// `unit` is the *arithmetic unit id* of the block instance (the runtime numbering of
/// `ArithID.def`), not the block index inside its program; this module does not derive it.
pub fn struct_pin_info_id(station: u8, unit: u16, pin: u8) -> u32 {
    ((u32::from(0x80 | (station & 0x3F)) << 16 | u32::from(unit & 0xBFFF)) << 6)
        | u32::from(pin & 0x3F)
}

/// Inverse of [`struct_pin_info_id`]: `(station, unit, pin)`.
pub fn decode_struct_pin_info_id(info_id: u32) -> Option<(u8, u16, u8)> {
    // The top nibble classifies the family: bit 29 alone (`0x2…`) is the struct-pin family.
    if info_id >> 28 != 0x2 {
        return None;
    }
    Some((
        ((info_id >> 22) & 0x3F) as u8,
        ((info_id >> 6) & 0xBFFF) as u16,
        (info_id & 0x3F) as u8,
    ))
}

/// Record-point property InfoID:
/// `((attr & 0x3F) << 6 | station & 0x3F) << 16 | point & 0xFFFF`.
pub fn item_prop_info_id(attribute: u8, station: u8, point: u16) -> u32 {
    ((u32::from(attribute & 0x3F) << 6 | u32::from(station & 0x3F)) << 16) | u32::from(point)
}

/// Record-point property numbers (`Language/0/12.ini` `Public_Item_Property`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PointAttribute {
    /// 0 实时值 (`.AV`).
    Value,
    /// 2 工程上限. **Not writable** (the attribute write handler returns 0).
    EngineeringHigh,
    /// 3 工程下限. Not writable.
    EngineeringLow,
    /// 4 报警状态. Accepted as a no-op.
    AlarmState,
    /// 5 质量戳. Not writable.
    QualityStamp,
    /// 6 高高限值.
    HighHigh,
    /// 7 高报限值.
    High,
    /// 8 低报限值.
    Low,
    /// 9 低低限值.
    LowLow,
    /// 10 变差限值.
    Deviation,
    /// 15 死区限值 (a write handler exists; the panels do not expose it).
    Deadband,
    /// Any other number.
    Other(u8),
}

impl PointAttribute {
    pub fn from_number(number: u8) -> Self {
        match number {
            0 => Self::Value,
            2 => Self::EngineeringHigh,
            3 => Self::EngineeringLow,
            4 => Self::AlarmState,
            5 => Self::QualityStamp,
            6 => Self::HighHigh,
            7 => Self::High,
            8 => Self::Low,
            9 => Self::LowLow,
            10 => Self::Deviation,
            15 => Self::Deadband,
            other => Self::Other(other),
        }
    }

    pub fn number(self) -> u8 {
        match self {
            Self::Value => 0,
            Self::EngineeringHigh => 2,
            Self::EngineeringLow => 3,
            Self::AlarmState => 4,
            Self::QualityStamp => 5,
            Self::HighHigh => 6,
            Self::High => 7,
            Self::Low => 8,
            Self::LowLow => 9,
            Self::Deviation => 10,
            Self::Deadband => 15,
            Self::Other(number) => number,
        }
    }

    /// Whether the vendor's record-point write path accepts this attribute at all.
    pub fn writable(self) -> bool {
        matches!(
            self,
            Self::Value
                | Self::HighHigh
                | Self::High
                | Self::Low
                | Self::LowLow
                | Self::Deviation
                | Self::Deadband
        )
    }
}

// ------------------------------------------------------------------------------------------
// Pins and bindings
// ------------------------------------------------------------------------------------------

/// A record point a pin is bound to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PointRef {
    /// `ApuPin::reference`: a `base.db` packed index, or a full InfoID (`>= 0x0100_0000`).
    pub reference: u32,
    pub tag: Option<String>,
    pub comment: Option<String>,
    /// Property number (0 = real-time value). Packed indexes are always attribute 0.
    pub attribute: u8,
    pub station: u8,
    pub point: u16,
}

impl PointRef {
    fn from_pin(pin: &ApuPin, tags: Option<&TagMap>) -> Option<Self> {
        let reference = u32::try_from(pin.reference).ok()?;
        let (attribute, station, point) = if reference >= 0x0100_0000 {
            (
                ((reference >> 22) & 0x3F) as u8,
                ((reference >> 16) & 0x3F) as u8,
                (reference & 0xFFFF) as u16,
            )
        } else {
            (0, 0, (reference & 0xFFFF) as u16)
        };
        let info = tags.and_then(|map| map.get(&reference));
        Some(Self {
            reference,
            tag: info.map(|info| info.tag.clone()),
            comment: info
                .map(|info| info.comment.clone())
                .filter(|text| !text.is_empty()),
            attribute,
            station,
            point,
        })
    }

    pub fn attribute(&self) -> PointAttribute {
        PointAttribute::from_number(self.attribute)
    }
}

/// What a block pin is attached to.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PinBinding {
    /// Linked to a record point (vendor link type 2 "记录点属性"; the only kind a faceplate can write).
    Point(PointRef),
    Constant {
        value: Option<f64>,
    },
    /// Fed by another block's output (a drawn wire or a compiled block-output reference);
    /// `source_output` is 1-based.
    ///
    /// When the source is a `MOVE` (the usual way a project puts a setpoint record in front of a
    /// `PID1`'s `SV`), `origin` is the record point that `MOVE` copies and `via` names the relay
    /// (`MOVE#<block>`): writing `origin` reaches the pin one program cycle later, while a
    /// faceplate write straight to the pin is refused.
    Wire {
        source_block: u32,
        source_output: usize,
        origin: Option<PointRef>,
        via: Option<String>,
    },
    /// A variable local to the enclosing function block.
    Local {
        section: String,
        name: Option<String>,
    },
    Open,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PinInfo {
    /// Pin name (`SV`, `OP1`, …).
    pub name: String,
    /// Position among the block's inputs (0 = `EN`) or outputs.
    pub index: usize,
    pub output: bool,
    /// Vendor struct-pin number (inputs then outputs); `None` for function-block instances,
    /// which have no faceplate and therefore no panel numbering.
    pub struct_pin: Option<u8>,
    /// Pin has the 取反 flag: a faceplate writes the *inner* value, the record holds the inverse.
    pub negated: bool,
    pub binding: PinBinding,
}

impl PinInfo {
    /// Where a write meant for this pin can actually be delivered: the pin's own record point
    /// (the vendor faceplate path), or — for a pin fed by a `MOVE` — the record point in front of
    /// that `MOVE` (the path the sample popup pictures use), with the relay's name.
    pub fn delivery_point(&self) -> Result<(&PointRef, Option<&str>), String> {
        match self.writable_point() {
            Ok(point) => Ok((point, None)),
            Err(why) => match &self.binding {
                PinBinding::Wire {
                    origin: Some(origin),
                    via,
                    ..
                } if origin.attribute == 0 => Ok((origin, via.as_deref())),
                _ => Err(why),
            },
        }
    }

    /// The record point behind the pin when a faceplate write can reach it: bound to a point and
    /// addressing its real-time value. This mirrors the write-layer gate (link type 1).
    pub fn writable_point(&self) -> Result<&PointRef, String> {
        if self.output {
            return Err(format!("{} 是输出引脚，面板不写输出", self.name));
        }
        match &self.binding {
            PinBinding::Point(point) if point.attribute == 0 => Ok(point),
            PinBinding::Point(point) => Err(format!(
                "{} 绑定的是记录点属性 {}，不是实时值",
                self.name, point.attribute
            )),
            PinBinding::Constant { .. } => Err(format!(
                "{} 是常量，面板写入被拒（链接类型不是记录点）",
                self.name
            )),
            PinBinding::Wire { .. } => Err(format!(
                "{} 接在别的块输出上，面板写入被拒（链接类型不是记录点）",
                self.name
            )),
            PinBinding::Local { .. } | PinBinding::Open => {
                Err(format!("{} 没有链接到记录点", self.name))
            }
        }
    }
}

// ------------------------------------------------------------------------------------------
// Operations
// ------------------------------------------------------------------------------------------

/// Where an operation comes from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Implemented by the vendor faceplate, observed in the faceplate's behaviour.
    VendorFaceplate,
    /// The pattern the vendor popup *pictures* of the sample projects use (event actions).
    VendorPopupPicture,
    /// Not offered by any vendor UI; follows from the block's documented behaviour.
    Derived,
}

/// The raw 延时 field of a picture action: units of 50 ms, clamped to 0..=100
/// (see `snet_protocol::picture_runtime::DELAY_UNIT_MS`; format analysis, not yet
/// timed on a running station). The sample popups use `40` (2 s) between the 1 and the 0 of a
/// command pulse.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ActionDelay(pub u32);

/// Delay the sample popup pictures put between the two halves of a command pulse.
pub const POPUP_PULSE_DELAY: ActionDelay = ActionDelay(40);

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepValue {
    Fixed(f64),
    /// Entered by the operator.
    Operand {
        name: &'static str,
        min: Option<f64>,
        max: Option<f64>,
    },
    /// Current value plus `delta` (the popup's 加/减预设值 buttons: read, add, write).
    Relative {
        delta: f64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WriteStep {
    /// The block pin being operated (`SV`, `OP1`, …).
    pub pin: String,
    /// The record point actually written (attribute 0 unless stated).
    pub point: PointRef,
    pub attribute: PointAttribute,
    pub value: StepValue,
    /// Wait this long (picture-action units) after the previous step before writing.
    pub delay_before: Option<ActionDelay>,
    /// The relay block between `point` and the pin (`MOVE#12`) when the write goes round the pin
    /// instead of onto it; the new value then reaches the block one program cycle later.
    pub via: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    SetSetpoint,
    SetManualOutput,
    AdjustManualOutput,
    SetAutoMode,
    SetManualMode,
    SetKp,
    SetTi,
    SetTd,
    SetActionDirection,
    /// 开 / 启 (a command rising edge).
    Open,
    /// 关.
    Close,
    /// 中停.
    Pause,
    /// Start a motor-like function block (`SR1` pulse).
    Start,
    /// Stop a motor-like function block (`SP1` pulse).
    Stop,
    /// Hand/auto switch of a drive block.
    SetDriveAuto,
    SetDriveManual,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Precondition {
    /// Block pin must read `value` for the write to have an effect (not enforced by the panel).
    PinEquals { pin: String, value: f64 },
    /// Operator user must hold the function zone (`USER_FUNCZONE_INDEX`), checked by the widget
    /// before the popup opens.
    FunctionZone { index: u8, name: &'static str },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Operation {
    pub kind: OperationKind,
    pub label: String,
    pub origin: Origin,
    /// Ordered writes. Empty when `blocked_by` is not.
    pub steps: Vec<WriteStep>,
    pub requires: Vec<Precondition>,
    /// Why the operation cannot be performed on this instance (pin not bound to a record point…).
    pub blocked_by: Vec<String>,
    pub notes: Vec<String>,
}

impl Operation {
    pub fn is_available(&self) -> bool {
        self.blocked_by.is_empty() && !self.steps.is_empty()
    }
}

// ------------------------------------------------------------------------------------------
// Targets
// ------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Pid1,
    Mvdrv,
    Dvdrv,
    /// A function-block instance with `SR1`/`SP1` command inputs (a `MotorA`-style block).
    MotorBlock,
    /// A function-block instance with `OP1`/`CL1` command inputs (a `ValveD`-style block).
    ValveBlock,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VendorFaceplate {
    /// The vendor popup accepts this block (`PID1`, `MVDRV`).
    pub supported: bool,
    /// Block type id the popup checked.
    pub template_id: Option<u32>,
    /// The popup would bind: for `PID1` the `SV`, `PV` and `Q` pins must all be record points.
    pub bindable: bool,
    pub issues: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FaceplateTarget {
    pub kind: TargetKind,
    pub program: String,
    pub program_number: u32,
    /// Block index inside the program.
    pub block: u32,
    /// Canvas label of the block (usually empty).
    pub label: String,
    /// Name of the function block for instances.
    pub function_block: Option<String>,
    /// Pin of the block carrying the loop / drive identity for display: `PV` of a PID, the first
    /// bound command or feedback point of a drive.
    pub primary_tag: Option<String>,
    pub pins: Vec<PinInfo>,
    pub faceplate: VendorFaceplate,
    pub operations: Vec<Operation>,
    /// Pins the mapper could not name or place (pin count / declaration mismatch).
    pub unmapped: Vec<String>,
}

impl FaceplateTarget {
    /// The symbol the popup pictures use for this block in their pin addresses — the block
    /// label of the vendor editor: `S0_<program number in hex>_<block index in hex>`, e.g.
    /// `S0_A_1.KP` = pin `KP` of block 1 of program 10, `S0_C_B` = block 11 of program 12.
    /// (Before 2026-11-19 the block index was printed in decimal, so every block ≥ 10 got a key
    /// the pictures never use.) The leading `S0` was `0` in every popup that matched a block;
    /// `S1_…` addresses belong to another station and are not resolved here.
    pub fn popup_symbol(&self) -> String {
        format!("S0_{:X}_{:X}", self.program_number, self.block)
    }

    pub fn pin(&self, name: &str) -> Option<&PinInfo> {
        self.pins.iter().find(|pin| pin.name == name)
    }

    pub fn operation(&self, kind: OperationKind) -> Option<&Operation> {
        self.operations
            .iter()
            .find(|operation| operation.kind == kind)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct FaceplateInventory {
    pub targets: Vec<FaceplateTarget>,
    /// Function-block instances that look neither like a motor nor like a valve driver.
    pub unclassified_instances: Vec<String>,
}

impl FaceplateInventory {
    pub fn count(&self, kind: TargetKind) -> usize {
        self.targets
            .iter()
            .filter(|target| target.kind == kind)
            .count()
    }

    /// All pins that could not be mapped, as `program#block: text`.
    pub fn unmapped(&self) -> Vec<String> {
        self.targets
            .iter()
            .flat_map(|target| {
                target
                    .unmapped
                    .iter()
                    .map(move |text| format!("{}#{}: {text}", target.program, target.block))
            })
            .collect()
    }
}

/// Enumerate the faceplate-relevant blocks of every PROGRAM of `document`.
///
/// `tags` names the record points (`base.db` packed index → tag); without it the points are
/// still reported by number.
pub fn enumerate(document: &ApuDocument, tags: Option<&TagMap>) -> FaceplateInventory {
    let mut inventory = FaceplateInventory::default();
    for pou in &document.pous {
        if pou.kind != ApuPouKind::Program {
            continue;
        }
        for block in &pou.blocks {
            if let Some(name) = block.instance_of.as_deref() {
                let declaration = document
                    .pous
                    .iter()
                    .find(|fb| fb.kind == ApuPouKind::FunctionBlock && fb.name == name);
                match declaration.and_then(|fb| function_block_target(pou, block, fb, tags)) {
                    Some(target) => inventory.targets.push(target),
                    None => inventory
                        .unclassified_instances
                        .push(format!("{}#{}: {name}", pou.name, block.index)),
                }
                continue;
            }
            if block.instance_number.is_some() {
                continue;
            }
            let kind = match block.type_id {
                PID1_TYPE_ID => TargetKind::Pid1,
                MVDRV_TYPE_ID => TargetKind::Mvdrv,
                DVDRV_TYPE_ID => TargetKind::Dvdrv,
                _ => continue,
            };
            inventory
                .targets
                .push(library_target(pou, block, kind, tags));
        }
    }
    inventory
}

fn section_names(pou: &ApuPou, kind: &str) -> Vec<String> {
    pou.variables
        .iter()
        .find(|section| section.kind == kind)
        .map(|section| section.variables.iter().map(|v| v.name.clone()).collect())
        .unwrap_or_default()
}

/// Library type id of `MOVE` (the relay in front of most setpoint pins).
const MOVE_TYPE_ID: u32 = 22;
/// How many `MOVE` hops are followed when looking for the record point behind a wire.
const MAX_RELAY_HOPS: usize = 4;

/// The wire feeding input `index` of `block`: a drawn link first, then a compiled reference.
fn input_wire(pou: &ApuPou, block: &ApuBlock, index: usize, pin: &ApuPin) -> Option<(u32, usize)> {
    if let Some(link) = pou
        .links
        .iter()
        .find(|l| l.target_block == block.index && usize::from(l.target_pin) == index)
    {
        return Some((
            link.source_block,
            usize::try_from(link.kind_code.max(0)).unwrap_or(0) + 1,
        ));
    }
    pin.block_output()
        .map(|(source_block, slot)| (source_block, slot + 1))
}

/// Follow a wire through `MOVE` blocks (output `k` copies input `k`, `EN` being input 0) to the
/// record point that starts the chain.
fn relay_origin(
    pou: &ApuPou,
    source_block: u32,
    source_output: usize,
    hops: usize,
    tags: Option<&TagMap>,
) -> Option<(PointRef, String)> {
    if hops >= MAX_RELAY_HOPS {
        return None;
    }
    let source = pou.blocks.iter().find(|b| b.index == source_block)?;
    if source.type_id != MOVE_TYPE_ID
        || source.instance_of.is_some()
        || source.instance_number.is_some()
    {
        return None;
    }
    let pin = source.inputs.get(source_output)?;
    if let Some((next, next_output)) = input_wire(pou, source, source_output, pin) {
        return relay_origin(pou, next, next_output, hops + 1, tags);
    }
    match pin.kind {
        ApuPinKind::RecordPoint => {
            PointRef::from_pin(pin, tags).map(|point| (point, format!("MOVE#{}", source.index)))
        }
        _ => None,
    }
}

fn bind_pin(
    pou: &ApuPou,
    block: &ApuBlock,
    pin: &ApuPin,
    index: usize,
    input: bool,
    tags: Option<&TagMap>,
) -> PinBinding {
    if input {
        if let Some((source_block, source_output)) = input_wire(pou, block, index, pin) {
            let relay = relay_origin(pou, source_block, source_output, 0, tags);
            let (origin, via) = match relay {
                Some((point, via)) => (Some(point), Some(via)),
                None => (None, None),
            };
            return PinBinding::Wire {
                source_block,
                source_output,
                origin,
                via,
            };
        }
    }
    match pin.kind {
        ApuPinKind::RecordPoint => match PointRef::from_pin(pin, tags) {
            Some(point) => PinBinding::Point(point),
            None => PinBinding::Open,
        },
        ApuPinKind::Constant => PinBinding::Constant { value: pin.value },
        ApuPinKind::BlockOutput => PinBinding::Open,
        ApuPinKind::LocalVariable => PinBinding::Local {
            section: match pin.kind_code {
                4 => "VAR_INPUT",
                5 => "VAR_OUTPUT",
                6 => "VAR_TEMP",
                _ => "?",
            }
            .to_owned(),
            name: pou
                .local_variable(pin)
                .map(|local| local.variable.name.clone()),
        },
        ApuPinKind::Unconnected | ApuPinKind::Unknown => PinBinding::Open,
    }
}

/// Name every pin of `block`. `inputs` / `outputs` exclude `EN`. Returns the pins plus the
/// problems found when the declared names do not fit the block.
fn map_pins(
    pou: &ApuPou,
    block: &ApuBlock,
    inputs: &[String],
    outputs: &[String],
    numbered: bool,
    tags: Option<&TagMap>,
) -> (Vec<PinInfo>, Vec<String>) {
    let mut problems = Vec::new();
    if inputs.len() + 1 != block.inputs.len() {
        problems.push(format!(
            "expected {} inputs (EN + {}), block has {}",
            inputs.len() + 1,
            inputs.len(),
            block.inputs.len()
        ));
    }
    if outputs.len() != block.outputs.len() {
        problems.push(format!(
            "expected {} outputs, block has {}",
            outputs.len(),
            block.outputs.len()
        ));
    }
    let mut pins = Vec::new();
    for (index, pin) in block.inputs.iter().enumerate() {
        let name = if index == 0 {
            "EN".to_owned()
        } else {
            match inputs.get(index - 1) {
                Some(name) => name.clone(),
                None => {
                    problems.push(format!("input {index} has no name"));
                    format!("IN{index}")
                }
            }
        };
        pins.push(PinInfo {
            name,
            index,
            output: false,
            struct_pin: numbered.then(|| u8::try_from(index).unwrap_or(u8::MAX)),
            negated: pin.negated,
            binding: bind_pin(pou, block, pin, index, true, tags),
        });
    }
    for (index, pin) in block.outputs.iter().enumerate() {
        let name = match outputs.get(index) {
            Some(name) => name.clone(),
            None => {
                problems.push(format!("output {} has no name", index + 1));
                format!("Q{}", index + 1)
            }
        };
        pins.push(PinInfo {
            name,
            index,
            output: true,
            struct_pin: numbered
                .then(|| u8::try_from(block.inputs.len() + index).unwrap_or(u8::MAX)),
            negated: pin.negated,
            binding: bind_pin(pou, block, pin, index, false, tags),
        });
    }
    (pins, problems)
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn library_target(
    pou: &ApuPou,
    block: &ApuBlock,
    kind: TargetKind,
    tags: Option<&TagMap>,
) -> FaceplateTarget {
    let (inputs, outputs, template) = match kind {
        TargetKind::Pid1 => (names(&PID1_INPUTS), names(&PID1_OUTPUTS), PID1_TYPE_ID),
        TargetKind::Mvdrv => (names(&MVDRV_INPUTS), names(&DRIVE_OUTPUTS), MVDRV_TYPE_ID),
        _ => (names(&DVDRV_INPUTS), names(&DRIVE_OUTPUTS), DVDRV_TYPE_ID),
    };
    let (pins, unmapped) = map_pins(pou, block, &inputs, &outputs, true, tags);
    let mut target = FaceplateTarget {
        kind,
        program: pou.name.clone(),
        program_number: pou.number,
        block: block.index,
        label: block.label.clone(),
        function_block: None,
        primary_tag: None,
        faceplate: VendorFaceplate {
            supported: matches!(kind, TargetKind::Pid1 | TargetKind::Mvdrv),
            template_id: Some(template),
            bindable: true,
            issues: Vec::new(),
        },
        pins,
        operations: Vec::new(),
        unmapped,
    };
    if !target.unmapped.is_empty() {
        target.faceplate.bindable = false;
        target
            .faceplate
            .issues
            .push("pin layout differs from the library template".to_owned());
    }
    match kind {
        TargetKind::Pid1 => finish_pid(&mut target),
        TargetKind::Mvdrv | TargetKind::Dvdrv => finish_drive(&mut target),
        _ => {}
    }
    target
}

fn point_tag(pin: Option<&PinInfo>) -> Option<String> {
    match &pin?.binding {
        PinBinding::Point(point) => point
            .tag
            .clone()
            .or_else(|| Some(format!("点#{}", point.reference))),
        _ => None,
    }
}

fn constant(pin: Option<&PinInfo>) -> Option<f64> {
    match pin?.binding {
        PinBinding::Constant { value } => value,
        _ => None,
    }
}

// ---- operation builders ----------------------------------------------------------------------

fn step(
    pin: &PinInfo,
    point: &PointRef,
    via: Option<&str>,
    value: StepValue,
    delay: Option<ActionDelay>,
) -> WriteStep {
    WriteStep {
        pin: pin.name.clone(),
        point: point.clone(),
        attribute: PointAttribute::Value,
        value,
        delay_before: delay,
        via: via.map(str::to_owned),
    }
}

/// Note added when a write goes round a relay block instead of onto the pin.
fn relay_note(pin: &str, via: &str) -> String {
    format!(
        "{pin} 由 {via} 供给：写 {via} 前面的记录点，下一个程序周期到达；厂商面板直接写引脚会被拒，\
         这是厂商弹窗画面的做法"
    )
}

fn blocked(kind: OperationKind, label: &str, origin: Origin, why: Vec<String>) -> Operation {
    Operation {
        kind,
        label: label.to_owned(),
        origin,
        steps: Vec::new(),
        requires: Vec::new(),
        blocked_by: why,
        notes: Vec::new(),
    }
}

/// A single write of `value` to `pin`.
fn set_pin(
    target: &FaceplateTarget,
    pin: &str,
    kind: OperationKind,
    label: &str,
    origin: Origin,
    value: StepValue,
) -> Operation {
    let Some(info) = target.pin(pin) else {
        return blocked(kind, label, origin, vec![format!("块上没有 {pin} 引脚")]);
    };
    match info.delivery_point() {
        Ok((point, via)) => {
            let mut notes = Vec::new();
            if info.negated {
                notes.push(format!(
                    "{pin} 取反：面板写块内侧的值，记录点里存的是取反后的值（见 normalize_pin_value）"
                ));
            }
            // Going round the pin is the popup pictures' way, never the faceplate's.
            let mut origin = origin;
            if let Some(via) = via {
                notes.push(relay_note(pin, via));
                origin = Origin::VendorPopupPicture;
            }
            Operation {
                kind,
                label: label.to_owned(),
                origin,
                steps: vec![step(info, point, via, value, None)],
                requires: Vec::new(),
                blocked_by: Vec::new(),
                notes,
            }
        }
        Err(why) => blocked(kind, label, origin, vec![why]),
    }
}

/// Command pulse as the sample popup pictures do it: write 1, then 0 after [`POPUP_PULSE_DELAY`].
fn pulse(
    target: &FaceplateTarget,
    pin: &str,
    kind: OperationKind,
    label: &str,
    origin: Origin,
) -> Operation {
    let Some(info) = target.pin(pin) else {
        return blocked(kind, label, origin, vec![format!("块上没有 {pin} 引脚")]);
    };
    match info.delivery_point() {
        Ok((point, via)) => {
            let mut notes = vec![
                "两步写同一个点：先置 1，延时后置 0（厂商弹窗的做法；延时单位 50 ms，按样本弹窗推断）".to_owned(),
            ];
            if let Some(via) = via {
                notes.push(relay_note(pin, via));
            }
            Operation {
                kind,
                label: label.to_owned(),
                origin,
                steps: vec![
                    step(info, point, via, StepValue::Fixed(1.0), None),
                    step(
                        info,
                        point,
                        via,
                        StepValue::Fixed(0.0),
                        Some(POPUP_PULSE_DELAY),
                    ),
                ],
                requires: Vec::new(),
                blocked_by: Vec::new(),
                notes,
            }
        }
        Err(why) => blocked(kind, label, origin, vec![why]),
    }
}

fn zone(index: u8, name: &'static str) -> Precondition {
    Precondition::FunctionZone { index, name }
}

/// Function zones the widgets check before the popup opens.
fn faceplate_zones() -> Vec<Precondition> {
    vec![
        zone(23, "画面浏览器-浏览"),
        zone(2, "实时数据库管理器-登录浏览"),
    ]
}

fn finish_pid(target: &mut FaceplateTarget) {
    target.primary_tag = point_tag(target.pin("PV")).or_else(|| point_tag(target.pin("SV")));

    // Panel binding rule: SV, PV and Q must be record points.
    let mut issues = Vec::new();
    for name in ["SV", "PV", "Q"] {
        let linked = matches!(
            target.pin(name).map(|pin| &pin.binding),
            Some(PinBinding::Point(_))
        );
        if !linked {
            issues.push(format!("{name} 没有链接到记录点，厂商面板拒绝绑定"));
        }
    }
    if !issues.is_empty() {
        target.faceplate.bindable = false;
    }
    target.faceplate.issues.extend(issues);

    let hs = constant(target.pin("HS"));
    let ls = constant(target.pin("LS"));
    let mut ops = Vec::new();

    let mut sv = set_pin(
        target,
        "SV",
        OperationKind::SetSetpoint,
        "设定值 SV",
        Origin::VendorFaceplate,
        StepValue::Operand {
            name: "SV",
            min: ls,
            max: hs,
        },
    );
    sv.notes
        .push("自动时改 SV；手动时 SV 跟随 PV（切自动那一周期块把 PV 写回 SV 引脚）".to_owned());
    ops.push(sv);

    let mut mv = set_pin(
        target,
        "MV",
        OperationKind::SetManualOutput,
        "手动输出 MV（面板上的“输出”行）",
        Origin::VendorFaceplate,
        StepValue::Operand {
            name: "MV",
            min: Some(0.0),
            max: Some(100.0),
        },
    );
    mv.requires.push(Precondition::PinEquals {
        pin: "AM".to_owned(),
        value: 1.0,
    });
    mv.notes.push(
        "面板显示的是 Q（引脚 15），写的是 MV（引脚 5）；只有 AM=1（手动）时 Q 才等于 MV；\
         块把输出限在 [max(ML,0), min(MH,100)]"
            .to_owned(),
    );
    ops.push(mv);

    for (delta, label) in [
        (0.5, "MV +0.5"),
        (1.0, "MV +1"),
        (-0.5, "MV -0.5"),
        (-1.0, "MV -1"),
    ] {
        let mut op = set_pin(
            target,
            "MV",
            OperationKind::AdjustManualOutput,
            label,
            Origin::VendorPopupPicture,
            StepValue::Relative { delta },
        );
        op.requires.push(Precondition::PinEquals {
            pin: "AM".to_owned(),
            value: 1.0,
        });
        ops.push(op);
    }

    let mut auto = set_pin(
        target,
        "AM",
        OperationKind::SetAutoMode,
        "切自动（AM=0）",
        Origin::VendorFaceplate,
        StepValue::Fixed(0.0),
    );
    auto.notes.push(
        "PID1：0 自动、1 手动。手动→自动无扰（块把 PV 写回 SV 引脚）；写 AM 的函数在面板里没有定位到，\
         读取侧确认，写入侧见文档“未确认”一节"
            .to_owned(),
    );
    ops.push(auto);
    let mut manual = set_pin(
        target,
        "AM",
        OperationKind::SetManualMode,
        "切手动（AM=1）",
        Origin::VendorFaceplate,
        StepValue::Fixed(1.0),
    );
    manual
        .notes
        .push("自动→手动无扰（块把 Q 写回 MV 引脚），之后再写 MV".to_owned());
    ops.push(manual);

    for (pin, kind, label) in [
        ("KP", OperationKind::SetKp, "比例 KP"),
        ("TI", OperationKind::SetTi, "积分 TI（秒）"),
        ("TD", OperationKind::SetTd, "微分 TD（秒）"),
    ] {
        ops.push(set_pin(
            target,
            pin,
            kind,
            label,
            Origin::VendorFaceplate,
            StepValue::Operand {
                name: pin_static(pin),
                min: None,
                max: None,
            },
        ));
    }

    // 正反 is read-only in the vendor faceplate; the sample popups switch it with a two-label
    // (正作用 / 反作用) dialog on the PS point.
    ops.push(set_pin(
        target,
        "PS",
        OperationKind::SetActionDirection,
        "正反作用 PS（1 正作用、0 反作用）",
        Origin::VendorPopupPicture,
        StepValue::Operand {
            name: "PS",
            min: Some(0.0),
            max: Some(1.0),
        },
    ));

    for op in &mut ops {
        if op.origin == Origin::VendorFaceplate {
            op.requires.extend(faceplate_zones());
        }
    }
    target.operations = ops;
}

fn pin_static(name: &str) -> &'static str {
    match name {
        "KP" => "KP",
        "TI" => "TI",
        _ => "TD",
    }
}

fn finish_drive(target: &mut FaceplateTarget) {
    target.primary_tag = ["OPF", "CLF", "OP1", "CL1"]
        .iter()
        .find_map(|name| point_tag(target.pin(name)));
    let vendor = target.faceplate.supported;
    let origin = if vendor {
        Origin::VendorFaceplate
    } else {
        Origin::Derived
    };
    let mut ops = Vec::new();

    let mut open = set_pin(
        target,
        "OP1",
        OperationKind::Open,
        "开启（OP1）",
        origin,
        StepValue::Fixed(1.0),
    );
    open.requires.push(Precondition::PinEquals {
        pin: "AM".to_owned(),
        value: 0.0,
    });
    open.notes.push(
        "AM=0（手动）时用 OP1/CL1 的上升沿；面板只写 1，不会自己清回 0——再次开启前要先写 0"
            .to_owned(),
    );
    ops.push(open);
    let mut close = set_pin(
        target,
        "CL1",
        OperationKind::Close,
        "关闭（CL1）",
        origin,
        StepValue::Fixed(1.0),
    );
    close.requires.push(Precondition::PinEquals {
        pin: "AM".to_owned(),
        value: 0.0,
    });
    close
        .notes
        .push("同 OP1：写 1 触发，需要时手动写回 0".to_owned());
    ops.push(close);
    let mut stop = set_pin(
        target,
        "STP",
        OperationKind::Pause,
        "中停（STP）",
        origin,
        StepValue::Fixed(1.0),
    );
    stop.notes
        .push("MVDRV 说明：STP=1 全部输出 0，STP 清零后必须重新触发才会再动作".to_owned());
    ops.push(stop);
    // AM of the drive blocks: 0 手动, 1 自动 (the opposite of PID1).
    ops.push(set_pin(
        target,
        "AM",
        OperationKind::SetDriveAuto,
        "切自动（AM=1，命令改由 OP2/CL2 联锁给）",
        origin,
        StepValue::Fixed(1.0),
    ));
    ops.push(set_pin(
        target,
        "AM",
        OperationKind::SetDriveManual,
        "切手动（AM=0）",
        origin,
        StepValue::Fixed(0.0),
    ));
    if vendor {
        for op in &mut ops {
            op.requires.extend(faceplate_zones());
        }
    } else {
        for op in &mut ops {
            op.notes
                .push("厂商面板不支持 DVDRV（只认 PID1 与 MVDRV）；此操作按块文档推出".to_owned());
        }
    }
    target.operations = ops;
}

fn function_block_target(
    pou: &ApuPou,
    block: &ApuBlock,
    declaration: &ApuPou,
    tags: Option<&TagMap>,
) -> Option<FaceplateTarget> {
    let inputs = section_names(declaration, "VAR_INPUT");
    let outputs = section_names(declaration, "VAR_OUTPUT");
    let has = |name: &str| inputs.iter().any(|input| input == name);
    let kind = if has("SR1") && has("SP1") {
        TargetKind::MotorBlock
    } else if has("OP1") && has("CL1") {
        TargetKind::ValveBlock
    } else {
        return None;
    };
    let (pins, unmapped) = map_pins(pou, block, &inputs, &outputs, false, tags);
    let mut target = FaceplateTarget {
        kind,
        program: pou.name.clone(),
        program_number: pou.number,
        block: block.index,
        label: block.label.clone(),
        function_block: Some(declaration.name.clone()),
        primary_tag: None,
        faceplate: VendorFaceplate {
            supported: false,
            template_id: None,
            bindable: false,
            issues: vec![
                "厂商面板只认 PID1 与 MVDRV 的结构引脚；功能块实例的操作靠画面弹窗里的赋值动作"
                    .to_owned(),
            ],
        },
        pins,
        operations: Vec::new(),
        unmapped,
    };
    target.primary_tag = ["RF", "PF", "OPF", "CLF", "SR1", "OP1"]
        .iter()
        .find_map(|name| point_tag(target.pin(name)));
    let origin = Origin::VendorPopupPicture;
    let mut ops = Vec::new();
    match kind {
        TargetKind::MotorBlock => {
            let mut start = pulse(
                &target,
                "SR1",
                OperationKind::Start,
                "启动（SR1 脉冲）",
                origin,
            );
            start.notes.push(
                "新的启动命令会清掉锁存的开/关故障（DS 9/12、ERR）；脉冲要跨过至少一个程序周期"
                    .to_owned(),
            );
            ops.push(start);
            ops.push(pulse(
                &target,
                "SP1",
                OperationKind::Stop,
                "停止（SP1 脉冲）",
                origin,
            ));
        }
        _ => {
            ops.push(pulse(
                &target,
                "OP1",
                OperationKind::Open,
                "开（OP1 脉冲）",
                origin,
            ));
            ops.push(pulse(
                &target,
                "CL1",
                OperationKind::Close,
                "关（CL1 脉冲）",
                origin,
            ));
        }
    }
    ops.push(set_pin(
        &target,
        "AM",
        OperationKind::SetDriveAuto,
        "AM=1",
        Origin::Derived,
        StepValue::Fixed(1.0),
    ));
    ops.push(set_pin(
        &target,
        "AM",
        OperationKind::SetDriveManual,
        "AM=0",
        Origin::Derived,
        StepValue::Fixed(0.0),
    ));
    target.operations = ops;
    Some(target)
}

// ------------------------------------------------------------------------------------------
// Panel layout tables (what the popup shows)
// ------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct PanelRow {
    /// Row label (`Language/0/9.ini`).
    pub label: &'static str,
    /// Pin the row *reads*.
    pub read_pin: &'static str,
    pub read_struct_pin: u8,
    /// Pin a write to this row lands on, if the code has a write path for the row.
    pub write_pin: Option<&'static str>,
    /// The row can be selected for editing in the UI (the "=" rows).
    pub editable: bool,
}

/// `PID1` parameter page, read and write rows. Editable rows are those the
/// editor writes back; whether the UI also lets the operator select `PV` is unconfirmed.
pub const PID_PANEL_ROWS: [PanelRow; 11] = [
    row("测量", "PV", 2, Some("PV"), false),
    row("设定", "SV", 1, Some("SV"), true),
    row("输出", "Q", 15, Some("MV"), true),
    row("比例", "KP", 6, Some("KP"), true),
    row("积分", "TI", 7, Some("TI"), true),
    row("微分", "TD", 8, Some("TD"), true),
    row("积数", "IS", 9, None, false),
    row("滞区", "DE", 12, None, false),
    row("上限", "MH", 13, None, false),
    row("下限", "ML", 14, None, false),
    row("正反", "PS", 3, None, false),
];

/// `MVDRV` parameter page: rows 0..17 read pins 1..18; the UI lets the operator select only the
/// rows the panel marks as editable (`STP`, `AM`, `OP1`, `CL1`).
pub const MVDRV_PANEL_ROWS: [PanelRow; 18] = [
    row("远程", "OM", 1, Some("OM"), false),
    row("状况", "DF", 2, Some("DF"), false),
    row("允许", "OE", 3, Some("OE"), false),
    row("联关", "ESD", 4, Some("ESD"), false),
    row("联开", "ESO", 5, Some("ESO"), false),
    row("中停", "STP", 6, Some("STP"), true),
    row("自动", "AM", 7, Some("AM"), true),
    row("开启", "OP1", 8, Some("OP1"), true),
    row("自开", "OP2", 9, Some("OP2"), false),
    row("关闭", "CL1", 10, Some("CL1"), true),
    row("自关", "CL2", 11, Some("CL2"), false),
    row("开到", "OPF", 12, Some("OPF"), false),
    row("关到", "CLF", 13, Some("CLF"), false),
    row("时限", "DOT", 14, Some("DOT"), false),
    row("驱动", "QOC", 15, Some("QOC"), false),
    row("驱开", "QOP", 16, Some("QOP"), false),
    row("驱关", "QCL", 17, Some("QCL"), false),
    row("状态", "DS", 18, Some("DS"), false),
];

const fn row(
    label: &'static str,
    read_pin: &'static str,
    read_struct_pin: u8,
    write_pin: Option<&'static str>,
    editable: bool,
) -> PanelRow {
    PanelRow {
        label,
        read_pin,
        read_struct_pin,
        write_pin,
        editable,
    }
}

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

// ------------------------------------------------------------------------------------------
// Write rules (what the panel checks on the way down)
// ------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PinValueKind {
    /// Float pin (variable type 0).
    Analog,
    /// 32-bit unsigned integer pin (type 1).
    Integer,
    /// Boolean pin (type 2).
    Bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueRefusal {
    /// NaN, infinite or outside the float32 range: the write layer refuses the value.
    NotAFloat,
}

/// Smallest value the vendor faceplate still reads as boolean true (`1.1755e-38`).
pub const BOOL_THRESHOLD: f64 = 1.1755e-38;

/// What the write layer does to a value before it reaches the record point:
/// analog values must be finite float32; a 取反 pin
/// writes the logical inverse (`v <= 1.1755e-38` → 1, else 0); integer pins truncate and clamp to
/// `0..=4294967295`; boolean pins collapse to 0/1.
pub fn normalize_pin_value(
    kind: PinValueKind,
    negated: bool,
    value: f64,
) -> Result<f64, ValueRefusal> {
    if kind == PinValueKind::Analog && (!value.is_finite() || value.abs() > f64::from(f32::MAX)) {
        return Err(ValueRefusal::NotAFloat);
    }
    let value = if negated {
        if value <= BOOL_THRESHOLD {
            1.0
        } else {
            0.0
        }
    } else {
        value
    };
    Ok(match kind {
        PinValueKind::Analog => f64::from(value as f32),
        PinValueKind::Integer => {
            if value < 0.0 {
                0.0
            } else if value >= 4_294_967_295.0 {
                4_294_967_295.0
            } else {
                value.trunc()
            }
        }
        PinValueKind::Bool => {
            if value > BOOL_THRESHOLD {
                1.0
            } else {
                0.0
            }
        }
    })
}

/// Why the record-point write layer refuses a value.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetRangeRefusal {
    AboveMaximum,
    BelowMinimum,
    /// A switch point takes only 0 or 1.
    NotZeroOrOne,
}

/// The settable-range check the write layer applies when the point has its range check
/// switched on: analog `min <= v <= max`, digital exactly 0 or 1. `range` is `None` when the
/// point has no range check (every value passes).
pub fn check_set_range(
    range: Option<(f32, f32)>,
    digital: bool,
    value: f64,
) -> Result<(), SetRangeRefusal> {
    let Some((min, max)) = range else {
        return Ok(());
    };
    if digital {
        return if value == 0.0 || value == 1.0 {
            Ok(())
        } else {
            Err(SetRangeRefusal::NotZeroOrOne)
        };
    }
    let value = value as f32;
    if value > max {
        Err(SetRangeRefusal::AboveMaximum)
    } else if value < min {
        Err(SetRangeRefusal::BelowMinimum)
    } else {
        Ok(())
    }
}

/// Enabled alarm limits of an analog record point (`None` = that alarm is switched off).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AlarmLimits {
    pub high_high: Option<f32>,
    pub high: Option<f32>,
    pub low: Option<f32>,
    pub low_low: Option<f32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitRefusal {
    /// The alarm for this limit is not enabled on the point (the vendor box says 未启用).
    NotEnabled,
    /// Would break `HH > H > L > LL` among the enabled limits (equal is refused too).
    OrderViolation,
    /// Not an alarm-limit attribute.
    NotALimit,
}

/// The ordering rule of the record-point panel's limit edits.
/// The panel compares against the neighbouring enabled limit in the direction of the
/// change; for limits that were ordered to begin with this equals a full strict-order check.
pub fn check_limit_write(
    limits: AlarmLimits,
    attribute: PointAttribute,
    new: f32,
) -> Result<(), LimitRefusal> {
    let mut slots = [
        (PointAttribute::HighHigh, limits.high_high),
        (PointAttribute::High, limits.high),
        (PointAttribute::Low, limits.low),
        (PointAttribute::LowLow, limits.low_low),
    ];
    let Some(position) = slots.iter().position(|(attr, _)| *attr == attribute) else {
        return Err(LimitRefusal::NotALimit);
    };
    if slots[position].1.is_none() {
        return Err(LimitRefusal::NotEnabled);
    }
    slots[position].1 = Some(new);
    let enabled: Vec<f32> = slots.iter().filter_map(|(_, value)| *value).collect();
    if enabled.windows(2).all(|pair| pair[0] > pair[1]) {
        Ok(())
    } else {
        Err(LimitRefusal::OrderViolation)
    }
}

/// The record-point panel's editable attributes by row (from the panel's attribute write
/// handlers): analog points take the value and the five alarm limits (工程
/// 上限/下限 rows exist but the write handlers refuse them); switch points only the value.
pub fn record_point_writable_attributes(digital: bool) -> Vec<PointAttribute> {
    if digital {
        vec![PointAttribute::Value]
    } else {
        vec![
            PointAttribute::Value,
            PointAttribute::HighHigh,
            PointAttribute::High,
            PointAttribute::Low,
            PointAttribute::LowLow,
            PointAttribute::Deviation,
        ]
    }
}

// ------------------------------------------------------------------------------------------
// Tests
// ------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::TagInfo;
    use crate::{ApuLink, ApuPinDirection, ApuVariable, ApuVariableSection};

    fn pin(
        direction: ApuPinDirection,
        kind: ApuPinKind,
        reference: i64,
        value: Option<f64>,
    ) -> ApuPin {
        ApuPin {
            direction,
            negated: false,
            kind,
            kind_code: 0,
            reference,
            info_id: None,
            type_code: 0,
            value,
            comment: String::new(),
        }
    }

    fn input_point(reference: i64) -> ApuPin {
        pin(
            ApuPinDirection::Input,
            ApuPinKind::RecordPoint,
            reference,
            None,
        )
    }

    fn input_const(value: f64) -> ApuPin {
        pin(ApuPinDirection::Input, ApuPinKind::Constant, 0, Some(value))
    }

    fn input_open() -> ApuPin {
        pin(ApuPinDirection::Input, ApuPinKind::Unconnected, 0, None)
    }

    fn output_point(reference: i64) -> ApuPin {
        pin(
            ApuPinDirection::Output,
            ApuPinKind::RecordPoint,
            reference,
            None,
        )
    }

    fn output_open() -> ApuPin {
        pin(ApuPinDirection::Output, ApuPinKind::Unconnected, 0, None)
    }

    fn en() -> ApuPin {
        pin(ApuPinDirection::Input, ApuPinKind::Constant, -1, Some(1.0))
    }

    fn block(index: u32, type_id: u32, inputs: Vec<ApuPin>, outputs: Vec<ApuPin>) -> ApuBlock {
        ApuBlock {
            index,
            network: 0,
            type_id,
            type_name: None,
            type_name_zh: None,
            instance_of: None,
            instance_number: None,
            label: String::new(),
            x: 0,
            y: 0,
            inputs,
            outputs,
            condition: None,
        }
    }

    fn pou(name: &str, kind: ApuPouKind, number: u32, blocks: Vec<ApuBlock>) -> ApuPou {
        ApuPou {
            kind,
            name: name.to_owned(),
            number,
            header_id: 0x10001,
            version: None,
            cycle: Some(10),
            attribute_id: None,
            description: String::new(),
            blocks,
            links: Vec::new(),
            labels: Vec::new(),
            variable_slots: None,
            variables: Vec::new(),
            language: Some("FBD".to_owned()),
            st_source: None,
            execution_order: Vec::new(),
        }
    }

    fn document(pous: Vec<ApuPou>) -> ApuDocument {
        ApuDocument {
            format_version: "test".to_owned(),
            configuration: None,
            pous,
            unknown_records: Default::default(),
        }
    }

    fn tags(pairs: &[(u32, &str)]) -> TagMap {
        pairs
            .iter()
            .map(|(reference, tag)| {
                (
                    *reference,
                    TagInfo {
                        tag: (*tag).to_owned(),
                        comment: format!("{tag} comment"),
                        engineering_low: None,
                        engineering_high: None,
                    },
                )
            })
            .collect()
    }

    /// PID1 with SV/PV/AM/MV/KP bound to points, constants elsewhere, Q to a point.
    fn pid_block(index: u32) -> ApuBlock {
        let mut inputs = vec![en()];
        inputs.push(input_point(10)); // SV
        inputs.push(input_point(11)); // PV
        inputs.push(input_const(0.0)); // PS
        inputs.push(input_point(12)); // AM
        inputs.push(input_point(13)); // MV
        inputs.push(input_point(14)); // KP
        inputs.push(input_const(30.0)); // TI
        inputs.push(input_const(0.0)); // TD
        inputs.push(input_const(100.0)); // IS
        inputs.push(input_const(100.0)); // HS
        inputs.push(input_const(-20.0)); // LS
        inputs.push(input_const(0.0)); // DE
        inputs.push(input_const(100.0)); // MH
        inputs.push(input_const(0.0)); // ML
        block(index, PID1_TYPE_ID, inputs, vec![output_point(15)])
    }

    fn drive_inputs(names: &[&str], bound: &[(&str, i64)]) -> Vec<ApuPin> {
        let mut pins = vec![en()];
        for name in names {
            pins.push(match bound.iter().find(|(n, _)| n == name) {
                Some((_, reference)) => input_point(*reference),
                None => input_open(),
            });
        }
        pins
    }

    fn drive_outputs() -> Vec<ApuPin> {
        vec![
            output_open(),
            output_open(),
            output_open(),
            output_point(40),
        ]
    }

    #[test]
    fn struct_pin_info_id_round_trips() {
        let id = struct_pin_info_id(1, 0x123, 5);
        assert_eq!(id, ((0x81u32 << 16 | 0x123) << 6) | 5);
        assert_eq!(decode_struct_pin_info_id(id), Some((1, 0x123, 5)));
        assert_eq!(item_prop_info_id(5, 0, 0x71), 0x0140_0071);
    }

    #[test]
    fn point_attributes_follow_the_vendor_property_list() {
        assert_eq!(PointAttribute::from_number(6), PointAttribute::HighHigh);
        assert_eq!(PointAttribute::Deviation.number(), 10);
        assert!(PointAttribute::Value.writable());
        assert!(!PointAttribute::EngineeringHigh.writable());
        assert!(!PointAttribute::QualityStamp.writable());
        assert_eq!(
            record_point_writable_attributes(true),
            vec![PointAttribute::Value]
        );
        assert_eq!(record_point_writable_attributes(false).len(), 6);
    }

    #[test]
    fn enumerates_a_pid_loop_and_maps_every_pin() {
        let doc = document(vec![pou(
            "PRG001",
            ApuPouKind::Program,
            9,
            vec![pid_block(3)],
        )]);
        let tags = tags(&[
            (10, "TAG_SV"),
            (11, "TAG_PV"),
            (12, "TAG_AM"),
            (13, "TAG_MV"),
            (14, "TAG_KP"),
            (15, "TAG"),
        ]);
        let inventory = enumerate(&doc, Some(&tags));
        assert_eq!(inventory.count(TargetKind::Pid1), 1);
        assert!(inventory.unmapped().is_empty());
        let loop_ = &inventory.targets[0];
        assert_eq!(loop_.popup_symbol(), "S0_9_3");
        // The block index is hex too (the editor label), not decimal.
        let mut wide = loop_.clone();
        wide.block = 11;
        wide.program_number = 12;
        assert_eq!(wide.popup_symbol(), "S0_C_B");
        assert_eq!(loop_.primary_tag.as_deref(), Some("TAG_PV"));
        assert_eq!(loop_.pin("SV").unwrap().struct_pin, Some(1));
        assert_eq!(loop_.pin("PV").unwrap().struct_pin, Some(2));
        assert_eq!(loop_.pin("AM").unwrap().struct_pin, Some(4));
        assert_eq!(loop_.pin("ML").unwrap().struct_pin, Some(14));
        assert_eq!(loop_.pin("Q").unwrap().struct_pin, Some(15));
        // SV, PV and Q are record points: the vendor popup would bind.
        assert!(loop_.faceplate.supported);
        assert!(loop_.faceplate.bindable, "{:?}", loop_.faceplate.issues);
        match &loop_.pin("SV").unwrap().binding {
            PinBinding::Point(point) => {
                assert_eq!(point.tag.as_deref(), Some("TAG_SV"));
                assert_eq!(point.attribute, 0);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pid_operations_write_the_linked_points_in_order() {
        let doc = document(vec![pou("P", ApuPouKind::Program, 9, vec![pid_block(1)])]);
        let tags = tags(&[
            (10, "TAG_SV"),
            (12, "TAG_AM"),
            (13, "TAG_MV"),
            (14, "TAG_KP"),
        ]);
        let inventory = enumerate(&doc, Some(&tags));
        let target = &inventory.targets[0];

        let sv = target.operation(OperationKind::SetSetpoint).unwrap();
        assert!(sv.is_available());
        assert_eq!(sv.origin, Origin::VendorFaceplate);
        assert_eq!(sv.steps.len(), 1);
        assert_eq!(sv.steps[0].point.tag.as_deref(), Some("TAG_SV"));
        assert_eq!(sv.steps[0].attribute, PointAttribute::Value);
        // Operand range comes from the constant HS / LS pins.
        assert_eq!(
            sv.steps[0].value,
            StepValue::Operand {
                name: "SV",
                min: Some(-20.0),
                max: Some(100.0)
            }
        );
        assert!(sv
            .requires
            .iter()
            .any(|r| matches!(r, Precondition::FunctionZone { index: 23, .. })));

        let manual = target.operation(OperationKind::SetManualMode).unwrap();
        assert_eq!(manual.steps[0].point.tag.as_deref(), Some("TAG_AM"));
        assert_eq!(manual.steps[0].value, StepValue::Fixed(1.0));
        let auto = target.operation(OperationKind::SetAutoMode).unwrap();
        assert_eq!(auto.steps[0].value, StepValue::Fixed(0.0));

        // MV is only meaningful in manual.
        let mv = target.operation(OperationKind::SetManualOutput).unwrap();
        assert!(mv.requires.contains(&Precondition::PinEquals {
            pin: "AM".to_owned(),
            value: 1.0
        }));
        // TI is a constant in this block: the panel write would be refused.
        let ti = target.operation(OperationKind::SetTi).unwrap();
        assert!(!ti.is_available());
        assert!(ti.blocked_by[0].contains("常量"));
        // KP is bound.
        assert!(target
            .operation(OperationKind::SetKp)
            .unwrap()
            .is_available());
    }

    #[test]
    fn pid_with_a_constant_sv_cannot_bind_to_the_vendor_panel() {
        let mut block = pid_block(1);
        block.inputs[1] = input_const(50.0); // SV
        let doc = document(vec![pou("P", ApuPouKind::Program, 9, vec![block])]);
        let inventory = enumerate(&doc, None);
        let target = &inventory.targets[0];
        assert!(!target.faceplate.bindable);
        assert!(target.faceplate.issues.iter().any(|i| i.starts_with("SV")));
        assert!(!target
            .operation(OperationKind::SetSetpoint)
            .unwrap()
            .is_available());
    }

    #[test]
    fn a_drawn_wire_into_a_pin_blocks_its_write() {
        let mut p = pou("P", ApuPouKind::Program, 9, vec![pid_block(1)]);
        p.links.push(ApuLink {
            id: 1,
            source_block: 7,
            target_block: 1,
            target_pin: 1, // SV
            kind_code: 0,
            points: Vec::new(),
        });
        let inventory = enumerate(&document(vec![p]), None);
        let target = &inventory.targets[0];
        assert_eq!(
            target.pin("SV").unwrap().binding,
            PinBinding::Wire {
                source_block: 7,
                source_output: 1,
                origin: None,
                via: None
            }
        );
        let sv = target.operation(OperationKind::SetSetpoint).unwrap();
        assert!(sv.blocked_by[0].contains("别的块输出"));
        assert!(!target.faceplate.bindable);
    }

    #[test]
    fn a_setpoint_fed_by_a_move_is_written_through_the_move_input() {
        // MOVE #7: IN1 <- record 80, IN2 <- record 81; its Q2 feeds the PID's SV.
        let relay = block(
            7,
            MOVE_TYPE_ID,
            vec![en(), input_point(80), input_point(81)],
            vec![output_open(), output_open()],
        );
        let mut p = pou("P", ApuPouKind::Program, 9, vec![pid_block(1), relay]);
        p.links.push(ApuLink {
            id: 1,
            source_block: 7,
            target_block: 1,
            target_pin: 1, // SV
            kind_code: 1,  // output slot 2 (0-based 1)
            points: Vec::new(),
        });
        let tags = tags(&[(80, "SP_A"), (81, "SP_B")]);
        let inventory = enumerate(&document(vec![p]), Some(&tags));
        let target = &inventory.targets[0];
        let sv = target.operation(OperationKind::SetSetpoint).unwrap();
        assert!(sv.is_available(), "{:?}", sv.blocked_by);
        assert_eq!(sv.steps[0].point.tag.as_deref(), Some("SP_B"));
        assert_eq!(sv.steps[0].via.as_deref(), Some("MOVE#7"));
        assert_eq!(sv.origin, Origin::VendorPopupPicture);
        assert!(sv.requires.is_empty(), "no faceplate, no widget zones");
        assert!(sv.notes.iter().any(|n| n.contains("MOVE#7")));
        // The vendor popup itself still cannot bind this loop.
        assert!(!target.faceplate.bindable);
    }

    #[test]
    fn a_relay_chain_ends_at_the_first_non_move_block() {
        // MOVE #8 <- MOVE #7 <- record 90, and one fed by a constant.
        let first = block(
            7,
            MOVE_TYPE_ID,
            vec![en(), input_point(90)],
            vec![output_open()],
        );
        let second = block(
            8,
            MOVE_TYPE_ID,
            vec![en(), input_open()],
            vec![output_open()],
        );
        let third = block(
            9,
            MOVE_TYPE_ID,
            vec![en(), input_const(5.0)],
            vec![output_open()],
        );
        let mut p = pou(
            "P",
            ApuPouKind::Program,
            9,
            vec![pid_block(1), first, second, third],
        );
        // 7 -> 8.IN1, 8 -> PID.SV
        for (id, source_block, target_block) in [(1, 7, 8), (2, 8, 1)] {
            p.links.push(ApuLink {
                id,
                source_block,
                target_block,
                target_pin: 1,
                kind_code: 0,
                points: Vec::new(),
            });
        }
        p.links.push(ApuLink {
            id: 3,
            source_block: 9,
            target_block: 1,
            target_pin: 11, // LS, constant source
            kind_code: 0,
            points: Vec::new(),
        });
        let inventory = enumerate(&document(vec![p]), Some(&tags(&[(90, "ROOT")])));
        let target = &inventory.targets[0];
        match &target.pin("SV").unwrap().binding {
            PinBinding::Wire { origin, via, .. } => {
                assert_eq!(origin.as_ref().unwrap().tag.as_deref(), Some("ROOT"));
                assert_eq!(via.as_deref(), Some("MOVE#7"));
            }
            other => panic!("{other:?}"),
        }
        match &target.pin("LS").unwrap().binding {
            PinBinding::Wire { origin, .. } => assert!(origin.is_none()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_pid_with_a_wrong_pin_count_is_reported_unmapped() {
        let mut block = pid_block(2);
        block.inputs.pop(); // 14 inputs instead of 15
        let inventory = enumerate(
            &document(vec![pou("P", ApuPouKind::Program, 9, vec![block])]),
            None,
        );
        assert_eq!(inventory.count(TargetKind::Pid1), 1);
        assert_eq!(inventory.unmapped().len(), 1);
        assert!(inventory.unmapped()[0].contains("P#2"));
        assert!(!inventory.targets[0].faceplate.bindable);
    }

    #[test]
    fn mvdrv_open_close_and_pause_write_op1_cl1_stp() {
        let b = block(
            4,
            MVDRV_TYPE_ID,
            drive_inputs(
                &MVDRV_INPUTS,
                &[
                    ("AM", 20),
                    ("STP", 21),
                    ("OP1", 22),
                    ("CL1", 23),
                    ("OPF", 24),
                ],
            ),
            drive_outputs(),
        );
        let tags = tags(&[
            (20, "V_AM"),
            (21, "V_STP"),
            (22, "V_OP1"),
            (23, "V_CL1"),
            (24, "V_OPF"),
        ]);
        let inventory = enumerate(
            &document(vec![pou("P", ApuPouKind::Program, 9, vec![b])]),
            Some(&tags),
        );
        let drive = &inventory.targets[0];
        assert_eq!(drive.kind, TargetKind::Mvdrv);
        assert!(drive.faceplate.supported);
        assert_eq!(drive.faceplate.template_id, Some(67));
        assert_eq!(drive.pin("OP1").unwrap().struct_pin, Some(8));
        assert_eq!(drive.pin("DS").unwrap().struct_pin, Some(18));
        assert_eq!(drive.primary_tag.as_deref(), Some("V_OPF"));
        let open = drive.operation(OperationKind::Open).unwrap();
        assert_eq!(open.steps.len(), 1);
        assert_eq!(open.steps[0].point.tag.as_deref(), Some("V_OP1"));
        assert_eq!(open.steps[0].value, StepValue::Fixed(1.0));
        assert!(open.requires.contains(&Precondition::PinEquals {
            pin: "AM".to_owned(),
            value: 0.0
        }));
        assert_eq!(
            drive.operation(OperationKind::Close).unwrap().steps[0]
                .point
                .tag
                .as_deref(),
            Some("V_CL1")
        );
        assert_eq!(
            drive.operation(OperationKind::Pause).unwrap().steps[0]
                .point
                .tag
                .as_deref(),
            Some("V_STP")
        );
        // MVDRV: 1 = auto (the opposite of PID1).
        assert_eq!(
            drive.operation(OperationKind::SetDriveAuto).unwrap().steps[0].value,
            StepValue::Fixed(1.0)
        );
    }

    #[test]
    fn dvdrv_has_no_vendor_faceplate_and_its_pin_order_differs() {
        let b = block(
            5,
            DVDRV_TYPE_ID,
            drive_inputs(&DVDRV_INPUTS, &[("OP1", 30), ("CL1", 31)]),
            drive_outputs(),
        );
        let inventory = enumerate(
            &document(vec![pou("P", ApuPouKind::Program, 9, vec![b])]),
            None,
        );
        let drive = &inventory.targets[0];
        assert_eq!(drive.kind, TargetKind::Dvdrv);
        assert!(!drive.faceplate.supported);
        // DVDRV: EN OM DF ESD OE AM STP OP1 ... -> OP1 is struct pin 7 (MVDRV: 8).
        assert_eq!(drive.pin("OP1").unwrap().struct_pin, Some(7));
        let open = drive.operation(OperationKind::Open).unwrap();
        assert_eq!(open.origin, Origin::Derived);
        assert!(open.is_available());
        assert!(open
            .requires
            .iter()
            .all(|r| !matches!(r, Precondition::FunctionZone { .. })));
    }

    fn fb_declaration(name: &str, number: u32, inputs: &[&str], outputs: &[&str]) -> ApuPou {
        let var = |n: &&str| ApuVariable {
            name: (*n).to_owned(),
            address: None,
            data_type: Some("BOOL".to_owned()),
            retain: false,
            initial: None,
            comment: None,
        };
        let mut fb = pou(name, ApuPouKind::FunctionBlock, number, Vec::new());
        fb.variables = vec![
            ApuVariableSection {
                kind: "VAR_INPUT".to_owned(),
                variables: inputs.iter().map(var).collect(),
            },
            ApuVariableSection {
                kind: "VAR_OUTPUT".to_owned(),
                variables: outputs.iter().map(var).collect(),
            },
        ];
        fb
    }

    fn instance(index: u32, fb: &str, inputs: Vec<ApuPin>, outputs: Vec<ApuPin>) -> ApuBlock {
        let mut b = block(index, 0, inputs, outputs);
        b.instance_of = Some(fb.to_owned());
        b.instance_number = Some(0);
        b
    }

    #[test]
    fn motor_function_block_instances_start_and_stop_with_a_pulse() {
        let inputs = [
            "SR1", "SR2", "SRP", "RF", "SP1", "SPP", "PF", "DF", "OM", "AM", "DOT",
        ];
        let outputs = ["DVDO", "SRDO", "SPDO", "DS", "ERR"];
        let mut pins = vec![en()];
        for name in inputs {
            pins.push(match name {
                "SR1" => input_point(50),
                "SP1" => input_point(51),
                "RF" => input_point(52),
                "AM" => input_const(1.0),
                _ => input_open(),
            });
        }
        let b = instance(
            1,
            "Motor",
            pins,
            vec![
                output_point(60),
                output_open(),
                output_open(),
                output_point(61),
                output_open(),
            ],
        );
        let doc = document(vec![
            fb_declaration("Motor", 0, &inputs, &outputs),
            pou("P", ApuPouKind::Program, 9, vec![b]),
        ]);
        let tags = tags(&[(50, "M_SR1"), (51, "M_SP1"), (52, "M_RF")]);
        let inventory = enumerate(&doc, Some(&tags));
        assert_eq!(inventory.count(TargetKind::MotorBlock), 1);
        let motor = &inventory.targets[0];
        assert!(!motor.faceplate.supported);
        assert_eq!(motor.function_block.as_deref(), Some("Motor"));
        assert_eq!(motor.primary_tag.as_deref(), Some("M_RF"));
        assert_eq!(motor.pin("SR1").unwrap().struct_pin, None);

        let start = motor.operation(OperationKind::Start).unwrap();
        assert!(start.is_available());
        assert_eq!(start.origin, Origin::VendorPopupPicture);
        assert_eq!(start.steps.len(), 2);
        assert_eq!(start.steps[0].point.tag.as_deref(), Some("M_SR1"));
        assert_eq!(start.steps[0].value, StepValue::Fixed(1.0));
        assert_eq!(start.steps[0].delay_before, None);
        assert_eq!(start.steps[1].value, StepValue::Fixed(0.0));
        assert_eq!(start.steps[1].delay_before, Some(POPUP_PULSE_DELAY));
        assert_eq!(
            motor.operation(OperationKind::Stop).unwrap().steps[0]
                .point
                .tag
                .as_deref(),
            Some("M_SP1")
        );
        // AM is a constant in this instance -> no write.
        assert!(!motor
            .operation(OperationKind::SetDriveAuto)
            .unwrap()
            .is_available());
    }

    #[test]
    fn valve_function_block_instances_pulse_op1_and_cl1() {
        let inputs = [
            "OP1", "OP2", "OPF", "CL1", "CL2", "CLF", "DF", "OM", "AM", "DOT",
        ];
        let outputs = ["DVDO", "DS", "ERR"];
        let mut pins = vec![en()];
        for name in inputs {
            pins.push(match name {
                "OP1" => input_point(70),
                "CL1" => input_point(71),
                _ => input_open(),
            });
        }
        let b = instance(
            2,
            "Valve",
            pins,
            vec![output_open(), output_open(), output_open()],
        );
        let doc = document(vec![
            fb_declaration("Valve", 1, &inputs, &outputs),
            pou("P", ApuPouKind::Program, 9, vec![b]),
        ]);
        let inventory = enumerate(&doc, None);
        let valve = &inventory.targets[0];
        assert_eq!(valve.kind, TargetKind::ValveBlock);
        let open = valve.operation(OperationKind::Open).unwrap();
        assert_eq!(open.steps.len(), 2);
        // No tag table: the point is still reported by number.
        assert_eq!(open.steps[0].point.reference, 70);
        assert_eq!(open.steps[0].point.tag, None);
        assert_eq!(valve.primary_tag.as_deref(), Some("点#70"));
    }

    #[test]
    fn unrelated_function_block_instances_are_listed_as_unclassified() {
        let b = instance(1, "Timer", vec![en(), input_open()], vec![output_open()]);
        let doc = document(vec![
            fb_declaration("Timer", 3, &["IN"], &["Q"]),
            pou("P", ApuPouKind::Program, 9, vec![b]),
        ]);
        let inventory = enumerate(&doc, None);
        assert!(inventory.targets.is_empty());
        assert_eq!(
            inventory.unclassified_instances,
            vec!["P#1: Timer".to_owned()]
        );
    }

    #[test]
    fn library_blocks_that_share_an_id_with_a_function_block_are_not_mistaken() {
        // A ValveD-like instance has type id 1 and `instance_number` set; a PID id on an
        // instance must not be taken for the library block either.
        let mut b = pid_block(1);
        b.instance_number = Some(168);
        let doc = document(vec![pou("P", ApuPouKind::Program, 9, vec![b])]);
        assert!(enumerate(&doc, None).targets.is_empty());
    }

    #[test]
    fn informational_info_id_pins_are_attribute_checked() {
        let mut b = pid_block(1);
        // SV bound to the quality stamp (attribute 5) of point 0x71: reading, not a value.
        b.inputs[1] = input_point(i64::from(item_prop_info_id(5, 0, 0x71)));
        let doc = document(vec![pou("P", ApuPouKind::Program, 9, vec![b])]);
        let inventory = enumerate(&doc, None);
        let sv = inventory.targets[0].pin("SV").unwrap();
        match &sv.binding {
            PinBinding::Point(point) => {
                assert_eq!(point.attribute, 5);
                assert_eq!(point.point, 0x71);
                assert_eq!(point.attribute(), PointAttribute::QualityStamp);
            }
            other => panic!("{other:?}"),
        }
        assert!(sv.writable_point().unwrap_err().contains("属性 5"));
    }

    #[test]
    fn pin_values_are_normalised_like_the_vendor_write_path() {
        use PinValueKind::*;
        assert_eq!(normalize_pin_value(Analog, false, 42.5), Ok(42.5));
        assert_eq!(
            normalize_pin_value(Analog, false, f64::NAN),
            Err(ValueRefusal::NotAFloat)
        );
        assert_eq!(
            normalize_pin_value(Analog, false, 1e39),
            Err(ValueRefusal::NotAFloat)
        );
        assert_eq!(normalize_pin_value(Bool, false, 0.3), Ok(1.0));
        assert_eq!(normalize_pin_value(Bool, false, 0.0), Ok(0.0));
        assert_eq!(normalize_pin_value(Bool, true, 1.0), Ok(0.0));
        assert_eq!(normalize_pin_value(Bool, true, 0.0), Ok(1.0));
        assert_eq!(normalize_pin_value(Integer, false, -5.0), Ok(0.0));
        assert_eq!(normalize_pin_value(Integer, false, 7.9), Ok(7.0));
        assert_eq!(
            normalize_pin_value(Integer, false, 9e9),
            Ok(4_294_967_295.0)
        );
    }

    #[test]
    fn set_range_and_limit_order_rules() {
        assert_eq!(check_set_range(None, false, 1e9), Ok(()));
        assert_eq!(
            check_set_range(Some((0.0, 100.0)), false, 100.5),
            Err(SetRangeRefusal::AboveMaximum)
        );
        assert_eq!(
            check_set_range(Some((0.0, 100.0)), false, -0.1),
            Err(SetRangeRefusal::BelowMinimum)
        );
        assert_eq!(check_set_range(Some((0.0, 100.0)), false, 100.0), Ok(()));
        assert_eq!(
            check_set_range(Some((0.0, 1.0)), true, 2.0),
            Err(SetRangeRefusal::NotZeroOrOne)
        );

        let limits = AlarmLimits {
            high_high: Some(90.0),
            high: Some(80.0),
            low: Some(20.0),
            low_low: None,
        };
        assert_eq!(
            check_limit_write(limits, PointAttribute::High, 85.0),
            Ok(())
        );
        assert_eq!(
            check_limit_write(limits, PointAttribute::High, 90.0),
            Err(LimitRefusal::OrderViolation)
        );
        assert_eq!(
            check_limit_write(limits, PointAttribute::Low, 80.0),
            Err(LimitRefusal::OrderViolation)
        );
        assert_eq!(
            check_limit_write(limits, PointAttribute::LowLow, 5.0),
            Err(LimitRefusal::NotEnabled)
        );
        assert_eq!(
            check_limit_write(limits, PointAttribute::Value, 5.0),
            Err(LimitRefusal::NotALimit)
        );
    }

    #[test]
    fn panel_tables_agree_with_the_pin_order() {
        for row in PID_PANEL_ROWS {
            let position = if row.read_pin == "Q" {
                15
            } else {
                1 + PID1_INPUTS.iter().position(|p| *p == row.read_pin).unwrap()
            };
            assert_eq!(usize::from(row.read_struct_pin), position, "{}", row.label);
        }
        for row in MVDRV_PANEL_ROWS {
            let position = MVDRV_INPUTS
                .iter()
                .position(|p| *p == row.read_pin)
                .map(|p| p + 1)
                .or_else(|| {
                    DRIVE_OUTPUTS
                        .iter()
                        .position(|p| *p == row.read_pin)
                        .map(|p| p + 15)
                })
                .unwrap();
            assert_eq!(usize::from(row.read_struct_pin), position, "{}", row.label);
        }
        let editable: Vec<&str> = MVDRV_PANEL_ROWS
            .iter()
            .filter(|row| row.editable)
            .map(|row| row.read_pin)
            .collect();
        assert_eq!(editable, ["STP", "AM", "OP1", "CL1"]);
        assert_eq!(drive_status_text(8), "开启成功");
        assert_eq!(drive_status_text(99), "非法状态");
    }
}
