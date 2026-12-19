//! Typed decoding of the picture runtime records inside a `.pic`: object events
//! (`<E>` with their `<A>` actions) and dynamic links (`<L>` with their `<r_*>` rule
//! blocks).
//!
//! [`crate::picture`] keeps these as raw lines (`PictureObject::events`,
//! `PictureProp::links`); this module turns them into enums so a renderer can animate a
//! picture and a front end can execute its buttons. Nothing here touches a controller or
//! a database: it only describes *what the vendor runtime would do*; the layout and the
//! semantics are written down in local notes
//! (derived from sample pictures and the vendor help).
//!
//! Record layout (the vendor writer prefixes every record with the number `n` of values
//! that follow it, so readers skip unknown trailing values):
//!
//! ```text
//! <E> n  event_id  event_para  event_mode          <As> <A>…</A> … </As> </E>
//! <A> n  type code "name" "comment" "script" "condition" "target"
//!        param_count (param_type param_value)*  delay  condition_type  </A>
//! <L> n  "expression" rule source_type "" script_type   [<r_l>|<r_st>|<r_f>|<r_dt> … ]  </L>
//! ```
//!
//! Expressions and scripts are kept as strings; evaluating them is the job of the
//! simple-expression evaluator.

use crate::picture::{PictureObject, PictureProp};

// ---------------------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------------------

/// One value of a record: a bare number/word, a quoted string (a quoted string may
/// contain line breaks) or a structural tag such as `<A>` or `</r_st>`.
#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Str(String),
    Tag(String),
}

fn tokenize(lines: &[String]) -> Vec<Tok> {
    let text = lines.join("\n");
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
        } else if chars[i] == '"' {
            // The closing quote is the first one followed by whitespace or the end, so a
            // quote inside an expression (`IF A == "x"`) does not end the string early.
            let mut j = i + 1;
            while j < chars.len()
                && !(chars[j] == '"' && chars.get(j + 1).is_none_or(|c| c.is_whitespace()))
            {
                j += 1;
            }
            out.push(Tok::Str(chars[i + 1..j.min(chars.len())].iter().collect()));
            i = j + 1;
        } else {
            let mut j = i;
            while j < chars.len() && !chars[j].is_whitespace() {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            if word.starts_with('<') && word.ends_with('>') {
                out.push(Tok::Tag(word));
            } else {
                out.push(Tok::Word(word));
            }
            i = j;
        }
    }
    out
}

impl Tok {
    fn text(&self) -> &str {
        match self {
            Tok::Word(s) | Tok::Str(s) | Tok::Tag(s) => s,
        }
    }
    fn int(&self) -> i64 {
        let s = self.text();
        s.parse::<i64>()
            .or_else(|_| s.parse::<f64>().map(|v| v as i64))
            .unwrap_or(0)
    }
    fn num(&self) -> f64 {
        self.text().parse().unwrap_or(0.0)
    }
}

/// A cursor over the values of one record.
struct Cursor<'a> {
    toks: &'a [Tok],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn next(&mut self) -> Option<&'a Tok> {
        let t = self.toks.get(self.at)?;
        self.at += 1;
        Some(t)
    }
    fn int(&mut self) -> i64 {
        self.next().map(Tok::int).unwrap_or(0)
    }
    fn num(&mut self) -> f64 {
        self.next().map(Tok::num).unwrap_or(0.0)
    }
    fn string(&mut self) -> String {
        self.next().map(|t| t.text().to_owned()).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------------------
// Parameters
// ---------------------------------------------------------------------------------------

/// A typed action parameter. The type numbers are the vendor value types
/// (`[ValTypeName]` in the vendor language file): 0 float, 3 integer, 4 text,
/// 5 switch, 9 double, 0x32 unsigned 64-bit.
#[derive(Clone, Debug, PartialEq)]
pub enum Param {
    Float(f64),
    Int(i64),
    Text(String),
    Bool(i64),
    Double(f64),
    U64(u64),
    /// A type number the writer never produces; the raw token is kept.
    Unknown {
        value_type: i64,
        raw: String,
    },
}

impl Param {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Param::Float(v) | Param::Double(v) => Some(*v),
            Param::Int(v) | Param::Bool(v) => Some(*v as f64),
            Param::U64(v) => Some(*v as f64),
            Param::Text(s) => s.trim().parse().ok(),
            Param::Unknown { .. } => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        self.as_f64().map(|v| v as i64)
    }
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Param::Text(s) => Some(s),
            _ => None,
        }
    }
    /// The vendor runtime reads a flag parameter with an integer cast.
    pub fn as_flag(&self) -> bool {
        self.as_i64().unwrap_or(0) != 0
    }
}

fn read_param(c: &mut Cursor) -> Param {
    let value_type = c.int();
    match value_type {
        0 => Param::Float(c.num()),
        3 => Param::Int(c.int()),
        5 => Param::Bool(c.int()),
        4 => Param::Text(c.string()),
        9 => Param::Double(c.num()),
        0x32 => Param::U64(c.string().parse().unwrap_or(0)),
        other => Param::Unknown {
            value_type: other,
            raw: c.string(),
        },
    }
}

// ---------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------

/// Event ids (`[Event]` in the vendor language file; ids 1, 2, 4, 5, 10 and 16 are the
/// ones the runtime dispatches).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    LeftDown,
    LeftClick,
    LeftDoubleClick,
    RightDown,
    RightClick,
    RightDoubleClick,
    MouseMove,
    MouseEnter,
    MouseLeave,
    KeyDown,
    KeyUp,
    Init,
    Destroy,
    Show,
    Hide,
    Timer,
    Unknown(i64),
}

impl EventKind {
    pub fn from_id(id: i64) -> Self {
        match id {
            1 => Self::LeftDown,
            2 => Self::LeftClick,
            3 => Self::LeftDoubleClick,
            4 => Self::RightDown,
            5 => Self::RightClick,
            6 => Self::RightDoubleClick,
            7 => Self::MouseMove,
            8 => Self::MouseEnter,
            9 => Self::MouseLeave,
            10 => Self::KeyDown,
            11 => Self::KeyUp,
            12 => Self::Init,
            13 => Self::Destroy,
            14 => Self::Show,
            15 => Self::Hide,
            16 => Self::Timer,
            other => Self::Unknown(other),
        }
    }
    pub fn id(self) -> i64 {
        match self {
            Self::LeftDown => 1,
            Self::LeftClick => 2,
            Self::LeftDoubleClick => 3,
            Self::RightDown => 4,
            Self::RightClick => 5,
            Self::RightDoubleClick => 6,
            Self::MouseMove => 7,
            Self::MouseEnter => 8,
            Self::MouseLeave => 9,
            Self::KeyDown => 10,
            Self::KeyUp => 11,
            Self::Init => 12,
            Self::Destroy => 13,
            Self::Show => 14,
            Self::Hide => 15,
            Self::Timer => 16,
            Self::Unknown(id) => id,
        }
    }
}

/// One `<E>`: when it fires and which actions run, in order.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub kind: EventKind,
    /// Key code for key events, interval in milliseconds for the timer event, else 0.
    pub para: i64,
    /// Modifier bits for key events (editor: Ctrl / Shift / Alt), else 0.
    pub mode: i64,
    pub actions: Vec<Action>,
}

// ---------------------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------------------

/// How an assignment (赋值) computes the value it writes. The numbers are the vendor
/// action codes; the dialogs list the
/// methods in this order.
#[derive(Clone, Debug, PartialEq)]
pub enum AssignMethod {
    /// Code 10: analog entry dialog. `use_target_limits` = "高低限由数据源决定".
    AnalogDialog {
        prompt: String,
        use_target_limits: bool,
        low: f64,
        high: f64,
    },
    /// Code 11: two-button switch dialog (`text_on` = button writing 1, `text_off` = 0).
    DigitalDialog {
        text_on: String,
        text_off: String,
    },
    /// Code 12: registered by the editor, never dispatched by the runtime (legacy slider).
    LegacySlider,
    /// Code 13: text entry dialog (string tag).
    TextDialog {
        prompt: String,
    },
    /// Code 18: write a constant (number or text).
    Preset(Param),
    /// Code 19: current value + operand.
    Add(Param),
    /// Code 20: current value - operand.
    Sub(Param),
    /// Code 21: current value * operand.
    Mul(Param),
    /// Code 22: current value / operand.
    Div(Param),
    /// Code 24 / 25 / 26: bitwise and / or / xor with an integer operand.
    And(Param),
    Or(Param),
    Xor(Param),
    /// Code 27: logical not of the current value.
    Not,
    /// Code 28: step the integer value by one, wrapping from `high` to `low`.
    Cycle {
        low: i64,
        high: i64,
    },
    /// Code 29: in-place edit box over the element (two integer parameters).
    EditBox {
        params: Vec<Param>,
    },
    /// Code 30: slider (five integer parameters).
    SliderBlock {
        params: Vec<Param>,
    },
}

/// What the action does, decoded from the action code.
#[derive(Clone, Debug, PartialEq)]
pub enum ActionOp {
    /// 赋值: write `target` (a point attribute such as `TAG.AV`, or an element property).
    /// `confirm` is "二次确认" (a yes/no box before writing); the cycle method has none.
    Assign {
        target: String,
        method: AssignMethod,
        confirm: bool,
    },
    /// Code 1: open a picture by name.
    OpenPicture { name: String },
    /// Code 2: close a picture (`current` = "关闭当前画面").
    ClosePicture { name: String, current: bool },
    /// Code 6: open a gallery-instance window.
    OpenGalleryWindow { name: String, params: Vec<Param> },
    /// Code 40 / 41: log in / log out (`confirm` only applies to the log-out).
    Logon { logoff: bool, confirm: bool },
    /// Code 60: start a program.
    ExecProgram {
        file: String,
        args: String,
        confirm: bool,
    },
    /// Code 70: run a script (text in the first parameter).
    RunScript { script: String },
    /// Code 71: run a simple expression (text in the first parameter).
    RunExpression { expression: String },
    /// Code 90..92: message box (`variant` 0..2 = code - 90).
    PopupMessage {
        variant: u8,
        text: String,
        params: Vec<Param>,
    },
    /// Code 100..102: variable-information box (`variant` = code - 100).
    PopupVariable { variant: u8, params: Vec<Param> },
    /// Code 50 / 51: alarm sound (acknowledge / configured sound).
    Sound { code: u32, params: Vec<Param> },
    /// Code 95: leave the runtime; `mode` is the first parameter (0 picture runtime,
    /// 1 power off, 2 reboot, 3 runtime incl. database, per the dialog's option order).
    Exit { mode: i64 },
    /// Code 9: safety operation (permission-checked write).
    SafetyOperation { params: Vec<Param> },
    /// A code the runtime has no helper for (or a registered-but-undispatched one).
    Other { code: u32, params: Vec<Param> },
}

/// One `<A>`.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    /// Header number 2 of the record: the action category (`[Action]`, 1 assign, 2 open
    /// picture, 9 log in, 12 popup variable, …). The behaviour follows `code`.
    pub category: i64,
    pub code: u32,
    pub name: String,
    pub comment: String,
    /// Stored script text (encoded by the vendor script API); empty for the common actions.
    pub script: String,
    /// "执行条件": an expression; the action is skipped when it evaluates to 0.
    pub condition: Option<String>,
    /// `1` = condition compiled as a script, `2` = as a simple expression.
    pub condition_type: i64,
    pub target: String,
    pub op: ActionOp,
    pub params: Vec<Param>,
    /// Raw "延时" value. Unit: 50 ms, clamped to 0..=100 (so at most 5 s). The runtime
    /// sleeps this long *before* every action that runs after another one in the same
    /// event; the delay of the first executed action is ignored.
    pub delay_units: i64,
}

/// Longest delay value the runtime honours (it clamps to 100).
pub const MAX_DELAY_UNITS: i64 = 100;
/// Milliseconds per delay unit.
pub const DELAY_UNIT_MS: u64 = 50;

impl Action {
    /// The pause before this action runs, in milliseconds (see [`Action::delay_units`]).
    pub fn delay_ms(&self) -> u64 {
        self.delay_units.clamp(0, MAX_DELAY_UNITS) as u64 * DELAY_UNIT_MS
    }
}

fn param_text(params: &[Param], at: usize) -> String {
    params
        .get(at)
        .map(|p| match p {
            Param::Text(s) => s.clone(),
            other => other.as_f64().map(|v| v.to_string()).unwrap_or_default(),
        })
        .unwrap_or_default()
}

fn param_int(params: &[Param], at: usize) -> i64 {
    params.get(at).and_then(Param::as_i64).unwrap_or(0)
}

fn param_flag(params: &[Param], at: usize) -> bool {
    params.get(at).is_some_and(Param::as_flag)
}

fn decode_op(code: u32, target: &str, params: &[Param]) -> ActionOp {
    let operand = || params.get(1).cloned().unwrap_or(Param::Int(0));
    let assign = |method: AssignMethod, confirm: bool| ActionOp::Assign {
        target: target.to_owned(),
        method,
        confirm,
    };
    let confirm = param_flag(params, 0);
    match code {
        10 => assign(
            AssignMethod::AnalogDialog {
                prompt: param_text(params, 1),
                use_target_limits: param_flag(params, 2),
                low: params.get(3).and_then(Param::as_f64).unwrap_or(0.0),
                high: params.get(4).and_then(Param::as_f64).unwrap_or(0.0),
            },
            confirm,
        ),
        11 => assign(
            AssignMethod::DigitalDialog {
                text_on: param_text(params, 1),
                text_off: param_text(params, 2),
            },
            confirm,
        ),
        12 => assign(AssignMethod::LegacySlider, confirm),
        13 => assign(
            AssignMethod::TextDialog {
                prompt: param_text(params, 1),
            },
            confirm,
        ),
        18 => assign(AssignMethod::Preset(operand()), confirm),
        19 => assign(AssignMethod::Add(operand()), confirm),
        20 => assign(AssignMethod::Sub(operand()), confirm),
        21 => assign(AssignMethod::Mul(operand()), confirm),
        22 => assign(AssignMethod::Div(operand()), confirm),
        24 => assign(AssignMethod::And(operand()), confirm),
        25 => assign(AssignMethod::Or(operand()), confirm),
        26 => assign(AssignMethod::Xor(operand()), confirm),
        27 => assign(AssignMethod::Not, confirm),
        28 => assign(
            AssignMethod::Cycle {
                low: param_int(params, 0),
                high: param_int(params, 1),
            },
            false,
        ),
        29 => assign(
            AssignMethod::EditBox {
                params: params.to_vec(),
            },
            false,
        ),
        30 => assign(
            AssignMethod::SliderBlock {
                params: params.to_vec(),
            },
            false,
        ),
        1 => ActionOp::OpenPicture {
            name: param_text(params, 0),
        },
        2 => ActionOp::ClosePicture {
            name: param_text(params, 1),
            current: param_flag(params, 0),
        },
        6 => ActionOp::OpenGalleryWindow {
            name: param_text(params, 0),
            params: params.get(1..).unwrap_or_default().to_vec(),
        },
        40 | 41 => ActionOp::Logon {
            logoff: code == 41,
            confirm,
        },
        60 => ActionOp::ExecProgram {
            file: param_text(params, 0),
            args: param_text(params, 1),
            confirm: param_flag(params, 2),
        },
        70 => ActionOp::RunScript {
            script: param_text(params, 0),
        },
        71 => ActionOp::RunExpression {
            expression: param_text(params, 0),
        },
        90..=92 => ActionOp::PopupMessage {
            variant: (code - 90) as u8,
            text: param_text(params, 0),
            params: params.get(1..).unwrap_or_default().to_vec(),
        },
        100..=102 => ActionOp::PopupVariable {
            variant: (code - 100) as u8,
            params: params.to_vec(),
        },
        50 | 51 => ActionOp::Sound {
            code,
            params: params.to_vec(),
        },
        95 => ActionOp::Exit {
            mode: param_int(params, 0),
        },
        9 => ActionOp::SafetyOperation {
            params: params.to_vec(),
        },
        other => ActionOp::Other {
            code: other,
            params: params.to_vec(),
        },
    }
}

fn parse_action(toks: &[Tok]) -> Action {
    let mut c = Cursor { toks, at: 0 };
    let n = c.int().max(0) as usize;
    let end = (1 + n).min(toks.len());
    // Only read the values the record declares (older writers stop early).
    let mut c = Cursor {
        toks: &toks[..end],
        at: 1,
    };
    let category = c.int();
    let code = c.int().max(0) as u32;
    let name = c.string();
    let comment = c.string();
    let script = c.string();
    let condition = c.string();
    let target = c.string();
    let count = c.int().max(0) as usize;
    let mut params = Vec::new();
    for _ in 0..count {
        if c.at >= end {
            break;
        }
        params.push(read_param(&mut c));
    }
    let delay_units = c.int();
    let condition_type = c.int();
    let op = decode_op(code, &target, &params);
    Action {
        category,
        code,
        name,
        comment,
        script,
        condition: (!condition.is_empty()).then_some(condition),
        condition_type,
        target,
        op,
        params,
        delay_units,
    }
}

/// Decode the raw `<Es>` lines of an object (`PictureObject::events`) into events.
pub fn parse_events(lines: &[String]) -> Vec<Event> {
    let toks = tokenize(lines);
    let mut events = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if toks[i] != Tok::Tag("<E>".into()) {
            i += 1;
            continue;
        }
        i += 1;
        let start = i;
        while i < toks.len() && !matches!(&toks[i], Tok::Tag(t) if t == "<As>" || t == "</E>") {
            i += 1;
        }
        let head = &toks[start..i];
        let n = head.first().map(Tok::int).unwrap_or(0).max(0) as usize;
        let mut c = Cursor {
            toks: &head[..(1 + n).min(head.len())],
            at: 1,
        };
        let kind = EventKind::from_id(c.int());
        let para = c.int();
        let mode = c.int();
        let mut actions = Vec::new();
        while i < toks.len() && toks[i] != Tok::Tag("</E>".into()) {
            if toks[i] == Tok::Tag("<A>".into()) {
                let from = i + 1;
                let mut to = from;
                while to < toks.len() && toks[to] != Tok::Tag("</A>".into()) {
                    to += 1;
                }
                actions.push(parse_action(&toks[from..to]));
                i = to;
            }
            i += 1;
        }
        i += 1;
        events.push(Event {
            kind,
            para,
            mode,
            actions,
        });
    }
    events
}

impl PictureObject {
    /// This object's events decoded into [`Event`]s.
    pub fn typed_events(&self) -> Vec<Event> {
        parse_events(&self.events)
    }
}

// ---------------------------------------------------------------------------------------
// Dynamic links
// ---------------------------------------------------------------------------------------

/// How the link's source expression is evaluated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptType {
    /// 0: a single point attribute (`TAG.AV`), resolved by name.
    SinglePoint,
    /// 1: an expression compiled by the script engine (the editor's default).
    Script,
    /// 2: a "simple expression" compiled by the expression engine.
    SimpleExpression,
    Unknown(i64),
}

impl ScriptType {
    fn from_id(id: i64) -> Self {
        match id {
            0 => Self::SinglePoint,
            1 => Self::Script,
            2 => Self::SimpleExpression,
            other => Self::Unknown(other),
        }
    }
}

/// How a table rule compares the source value with its entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableMode {
    /// 0 "范围比较": `min <= v < max`.
    Range,
    /// 1 "相等比较": `v == min` (to 1e-6).
    Equal,
}

/// One row of a table rule: `min`/`max` are the key range, `value` what the property gets.
#[derive(Clone, Debug, PartialEq)]
pub struct TableEntry {
    pub min: f64,
    pub max: f64,
    pub value: Param,
}

/// The value rule of a link.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkRule {
    /// 0 "直接": the expression value is the property value.
    Direct,
    /// 1 "线性": `<r_l>` maps `[src_min, src_max]` onto `[dst_min, dst_max]`.
    Linear {
        src_min: f64,
        src_max: f64,
        dst_min: f64,
        dst_max: f64,
    },
    /// 2 "分段线性": `<r_st>` value table (also used for bilingual labels and colours).
    Table {
        mode: TableMode,
        value_type: i64,
        entries: Vec<TableEntry>,
    },
    /// 3 "文本格式": `<r_f>` number to text.
    Format {
        /// 0 / 1 in the vendor files (template vs default conversion).
        format_type: i64,
        int_digits: i64,
        decimal_digits: i64,
        align: i64,
        template: String,
    },
    /// 5 "时间格式": `<r_dt>`.
    DateTime {
        format: i64,
        day_offset: i64,
        hour_offset: i64,
        min_offset: i64,
        sec_offset: i64,
    },
    /// Any other rule number (4 is the editor's "公式" page and carries no block).
    Other(i64),
}

/// One `<L>`.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub expression: String,
    pub rule: LinkRule,
    /// 0 plain point/expression, 1 expression over the element's own properties
    /// (`.WIRE_COLOR`), 3 gallery-instance point binding. Not used by the runtime itself.
    pub source_type: i64,
    pub script_type: ScriptType,
}

/// What a link produces for a source value.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkValue {
    Number(f64),
    Text(String),
}

impl Link {
    /// Decode one link of [`PictureProp::links`].
    pub fn parse(lines: &[String]) -> Link {
        let toks = tokenize(lines);
        let block_at = toks.iter().position(|t| matches!(t, Tok::Tag(_)));
        let head = &toks[..block_at.unwrap_or(toks.len())];
        let n = head.first().map(Tok::int).unwrap_or(0).max(0) as usize;
        let mut c = Cursor {
            toks: &head[..(1 + n).min(head.len())],
            at: 1,
        };
        let expression = c.string();
        let rule_id = c.int();
        let source_type = c.int();
        let _reserved = c.string();
        let script_type = ScriptType::from_id(c.int());
        // The block between `<r_x>` and `</r_x>`; its first value is again a count.
        let block: Vec<Tok> = block_at
            .map(|at| {
                toks[at + 1..]
                    .iter()
                    .take_while(|t| !matches!(t, Tok::Tag(tag) if tag.starts_with("</")))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut b = Cursor {
            toks: &block,
            at: 1,
        };
        let rule = match rule_id {
            0 => LinkRule::Direct,
            1 => LinkRule::Linear {
                src_min: b.num(),
                src_max: b.num(),
                dst_min: b.num(),
                dst_max: b.num(),
            },
            2 => {
                let mode = if b.int() == 0 {
                    TableMode::Range
                } else {
                    TableMode::Equal
                };
                let value_type = b.int();
                let count = b.int().max(0);
                let mut entries = Vec::new();
                for _ in 0..count {
                    if b.at >= block.len() {
                        break;
                    }
                    let min = b.num();
                    let max = b.num();
                    let value = match value_type {
                        0 => Param::Float(b.num()),
                        9 => Param::Double(b.num()),
                        3 => Param::Int(b.int()),
                        5 => Param::Bool(b.int()),
                        4 => Param::Text(b.string()),
                        other => Param::Unknown {
                            value_type: other,
                            raw: b.string(),
                        },
                    };
                    entries.push(TableEntry { min, max, value });
                }
                LinkRule::Table {
                    mode,
                    value_type,
                    entries,
                }
            }
            3 => LinkRule::Format {
                format_type: b.int(),
                int_digits: b.int(),
                decimal_digits: b.int(),
                align: b.int(),
                template: b.string(),
            },
            5 => LinkRule::DateTime {
                format: b.int(),
                day_offset: b.int(),
                hour_offset: b.int(),
                min_offset: b.int(),
                sec_offset: b.int(),
            },
            other => LinkRule::Other(other),
        };
        Link {
            expression,
            rule,
            source_type,
            script_type,
        }
    }

    /// First matching table row, without the runtime fallback to the first row.
    /// An offline preview can then distinguish a match from an unmodelled state.
    pub fn matched_entry(&self, value: f64) -> Option<&TableEntry> {
        let LinkRule::Table { mode, entries, .. } = &self.rule else { return None };
        entries.iter().find(|entry| table_hit(*mode, entry, value, 1e-6))
    }

    /// Apply the rule to a numeric source value the way the vendor runtime does for a
    /// numeric property (fill ratio, colour, flicker mode, visibility, position …).
    ///
    /// `Direct` passes the value through. Linear is plain interpolation without clamping
    /// (a zero-width source range gives 0). A table returns the first matching
    /// row's value, or the *first row* when nothing matches (and 0 for an empty table);
    /// text rows have no number.
    pub fn apply_number(&self, value: f64) -> Option<f64> {
        const EPS: f64 = 1e-6;
        match &self.rule {
            LinkRule::Direct => Some(value),
            LinkRule::Linear {
                src_min,
                src_max,
                dst_min,
                dst_max,
            } => {
                if src_max == src_min {
                    Some(0.0)
                } else {
                    Some(dst_min + (value - src_min) / (src_max - src_min) * (dst_max - dst_min))
                }
            }
            LinkRule::Table { mode, entries, .. } => {
                let hit = entries.iter().find(|e| table_hit(*mode, e, value, EPS));
                match hit.or(entries.first()) {
                    Some(entry) => entry.value.as_f64(),
                    None => Some(0.0),
                }
            }
            _ => None,
        }
    }

    /// Apply the rule to produce text (labels, formatted numbers). `Direct` yields an
    /// empty string for a text property in the vendor runtime, so it does here.
    pub fn apply_text(&self, value: f64) -> String {
        const EPS: f64 = 1e-6;
        match &self.rule {
            LinkRule::Table { mode, entries, .. } => {
                let hit = entries.iter().find(|e| table_hit(*mode, e, value, EPS));
                match hit.or(entries.first()) {
                    Some(entry) => match &entry.value {
                        Param::Text(text) => text.clone(),
                        other => other.as_f64().map(format_g).unwrap_or_default(),
                    },
                    None => String::new(),
                }
            }
            LinkRule::Format {
                template,
                int_digits,
                decimal_digits,
                format_type,
                ..
            } => format_number(template, *format_type, *int_digits, *decimal_digits, value),
            _ => String::new(),
        }
    }
}

fn table_hit(mode: TableMode, entry: &TableEntry, v: f64, eps: f64) -> bool {
    match mode {
        TableMode::Equal => (v - entry.min).abs() < eps,
        TableMode::Range => {
            if (entry.min - entry.max).abs() < eps {
                v - entry.min < eps
            } else if entry.max < entry.min {
                v <= entry.min && entry.max < v
            } else {
                entry.min <= v && v < entry.max
            }
        }
    }
}

/// `%g`-like rendering: no trailing zeros, no decimal point for whole numbers.
fn format_g(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// A small `printf` for the `<r_f>` templates (`%d`, `%f`, `%.Nf`, `%g`, `%s`, `%%`).
/// Format type 0 is the editor's "强制转换" (template), type 1 the "默认转换" (digit counts).
fn format_number(
    template: &str,
    format_type: i64,
    int_digits: i64,
    decimals: i64,
    v: f64,
) -> String {
    if format_type != 0 {
        // Default conversion: integer part zero-padded to `int_digits`, fraction with
        // `decimals` places; both absent means the truncated integer.
        let dec = decimals.clamp(0, 12) as usize;
        let width = int_digits.clamp(0, 30) as usize;
        return match (int_digits > 0, decimals > 0) {
            (false, false) => format!("{}", v.trunc() as i64),
            (false, true) => format!("{v:.dec$}"),
            (true, false) => format!("{:0width$}", v.trunc() as i64),
            (true, true) => {
                let rounded: f64 = format!("{v:.dec$}").parse().unwrap_or(v);
                let int = rounded.trunc();
                let frac = format!("{:.dec$}", rounded - int);
                let tail = frac.find('.').map(|at| &frac[at..]).unwrap_or("");
                format!("{:0width$}{tail}", int as i64)
            }
        };
    }
    if template.is_empty() {
        return format_g(v);
    }
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        i += 1;
        let mut spec = String::new();
        while i < chars.len() && !chars[i].is_ascii_alphabetic() && chars[i] != '%' {
            spec.push(chars[i]);
            i += 1;
        }
        let Some(&conv) = chars.get(i) else { break };
        i += 1;
        let precision = spec
            .split_once('.')
            .and_then(|(_, p)| p.parse::<usize>().ok());
        match conv {
            '%' => out.push('%'),
            'd' | 'i' => out.push_str(&format!("{}", v as i64)),
            'f' => out.push_str(&format!("{v:.prec$}", prec = precision.unwrap_or(6))),
            'g' => out.push_str(&format_g(v)),
            's' => out.push_str(&format_g(v)),
            _ => {}
        }
    }
    out
}

impl PictureProp {
    /// All links of this property, decoded.
    pub fn typed_links(&self) -> Vec<Link> {
        self.links.iter().map(|l| Link::parse(l)).collect()
    }
}

// ---------------------------------------------------------------------------------------
// Whole-picture summary (used by validation)
// ---------------------------------------------------------------------------------------

/// Counters over every object of a picture: how many records decoded, and which
/// variants the decoder had no name for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeCoverage {
    pub events: usize,
    pub actions: usize,
    pub links: usize,
    pub unknown_event_ids: Vec<i64>,
    pub unknown_action_codes: Vec<u32>,
    pub unknown_link_rules: Vec<i64>,
    pub unknown_param_types: Vec<i64>,
    pub unknown_script_types: Vec<i64>,
}

impl RuntimeCoverage {
    pub fn add_picture(&mut self, picture: &crate::picture::Picture) {
        fn walk(object: &PictureObject, cov: &mut RuntimeCoverage) {
            for event in object.typed_events() {
                cov.events += 1;
                if let EventKind::Unknown(id) = event.kind {
                    cov.unknown_event_ids.push(id);
                }
                for action in &event.actions {
                    cov.actions += 1;
                    if matches!(action.op, ActionOp::Other { .. }) {
                        cov.unknown_action_codes.push(action.code);
                    }
                    for p in &action.params {
                        if let Param::Unknown { value_type, .. } = p {
                            cov.unknown_param_types.push(*value_type);
                        }
                    }
                }
            }
            for prop in &object.props {
                for link in prop.typed_links() {
                    cov.links += 1;
                    if let LinkRule::Other(rule) = link.rule {
                        cov.unknown_link_rules.push(rule);
                    }
                    if let ScriptType::Unknown(t) = link.script_type {
                        cov.unknown_script_types.push(t);
                    }
                }
            }
            for child in &object.children {
                walk(child, cov);
            }
        }
        for root in &picture.roots {
            walk(root, self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::parse_picture;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(|l| l.trim().to_owned()).collect()
    }

    /// A press that sets a point to 1, then back to 0 after a delay (a pulse).
    const PULSE: &str = r#"<E>
3
1
0
0
<As>
<A>
14
1
18
"赋值"
""
""
""
"DEMO_TAG.AV"
2
3
0
0
1
0
2
</A>
<A>
14
1
18
"赋值"
""
""
""
"DEMO_TAG.AV"
2
3
0
0
0
40
2
</A>
</As>
</E>"#;

    #[test]
    fn decodes_a_press_pulse_with_delay() {
        let events = parse_events(&lines(PULSE));
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.kind, EventKind::LeftDown);
        assert_eq!(event.actions.len(), 2);
        let first = &event.actions[0];
        assert_eq!(first.category, 1);
        assert_eq!(first.code, 18);
        assert_eq!(first.target, "DEMO_TAG.AV");
        assert_eq!(first.delay_ms(), 0);
        assert_eq!(first.condition, None);
        match &first.op {
            ActionOp::Assign {
                target,
                method: AssignMethod::Preset(value),
                confirm,
            } => {
                assert_eq!(target, "DEMO_TAG.AV");
                assert_eq!(value.as_f64(), Some(1.0));
                assert!(!confirm);
            }
            other => panic!("unexpected {other:?}"),
        }
        let second = &event.actions[1];
        assert_eq!(second.delay_units, 40);
        assert_eq!(second.delay_ms(), 2000);
        assert!(matches!(
            &second.op,
            ActionOp::Assign { method: AssignMethod::Preset(v), .. } if v.as_f64() == Some(0.0)
        ));
    }

    #[test]
    fn delay_is_clamped_to_five_seconds() {
        let mut action = parse_events(&lines(PULSE)).remove(0).actions.remove(1);
        action.delay_units = 1000;
        assert_eq!(action.delay_ms(), 5000);
        action.delay_units = -3;
        assert_eq!(action.delay_ms(), 0);
    }

    #[test]
    fn decodes_dialog_methods_and_confirm() {
        let analog = lines(
            "<E>\n3\n2\n0\n0\n<As>\n<A>\n20\n1\n10\n\"赋值\"\n\"\"\n\"\"\n\"\"\n\"SP.AV\"\n5\n3\n1\n4\n\"输入值\"\n3\n0\n0\n5\n0\n100\n0\n2\n</A>\n</As>\n</E>",
        );
        let event = &parse_events(&analog)[0];
        assert_eq!(event.kind, EventKind::LeftClick);
        match &event.actions[0].op {
            ActionOp::Assign {
                method:
                    AssignMethod::AnalogDialog {
                        prompt,
                        use_target_limits,
                        low,
                        high,
                    },
                confirm,
                ..
            } => {
                assert_eq!(prompt, "输入值");
                assert!(!use_target_limits);
                assert_eq!((*low, *high), (5.0, 100.0));
                assert!(*confirm);
            }
            other => panic!("unexpected {other:?}"),
        }

        let digital = lines(
            "<E>\n3\n1\n0\n0\n<As>\n<A>\n16\n1\n11\n\"赋值\"\n\"\"\n\"\"\n\"\"\n\"M.AM\"\n3\n3\n0\n4\n\"Manual\"\n4\n\"Auto\"\n0\n2\n</A>\n</As>\n</E>",
        );
        match &parse_events(&digital)[0].actions[0].op {
            ActionOp::Assign {
                method: AssignMethod::DigitalDialog { text_on, text_off },
                confirm: false,
                ..
            } => assert_eq!((text_on.as_str(), text_off.as_str()), ("Manual", "Auto")),
            other => panic!("unexpected {other:?}"),
        }

        let cycle = lines(
            "<E>\n3\n1\n0\n0\n<As>\n<A>\n16\n1\n28\n\"赋值\"\n\"\"\n\"\"\n\"\"\n\"MODE.AV\"\n2\n3\n0\n3\n3\n0\n2\n</A>\n</As>\n</E>",
        );
        assert!(matches!(
            &parse_events(&cycle)[0].actions[0].op,
            ActionOp::Assign {
                method: AssignMethod::Cycle { low: 0, high: 3 },
                ..
            }
        ));
    }

    #[test]
    fn decodes_navigation_and_system_actions() {
        let record = |code: u32, category: u32, params: &str| {
            lines(&format!(
                "<E>\n3\n1\n0\n0\n<As>\n<A>\n20\n{category}\n{code}\n\"x\"\n\"\"\n\"\"\n\"IF A\nTHEN B\"\n\"\"\n{params}\n0\n2\n</A>\n</As>\n</E>"
            ))
        };
        let open = parse_events(&record(1, 2, "1\n4\n\"PIC_A\""));
        let action = &open[0].actions[0];
        assert_eq!(
            action.op,
            ActionOp::OpenPicture {
                name: "PIC_A".into()
            }
        );
        // The condition survives a line break inside the quoted text.
        assert_eq!(action.condition.as_deref(), Some("IF A\nTHEN B"));

        let close = parse_events(&record(2, 3, "2\n3\n1\n4\n\"\""));
        assert_eq!(
            close[0].actions[0].op,
            ActionOp::ClosePicture {
                name: String::new(),
                current: true
            }
        );
        let logon = parse_events(&record(40, 9, "1\n3\n1"));
        assert_eq!(
            logon[0].actions[0].op,
            ActionOp::Logon {
                logoff: false,
                confirm: true
            }
        );
        let exec = parse_events(&record(60, 5, "3\n4\n\"tool.exe\"\n4\n\"-x\"\n3\n1"));
        assert_eq!(
            exec[0].actions[0].op,
            ActionOp::ExecProgram {
                file: "tool.exe".into(),
                args: "-x".into(),
                confirm: true
            }
        );
        let odd = parse_events(&record(77, 99, "0"));
        assert!(matches!(
            odd[0].actions[0].op,
            ActionOp::Other { code: 77, .. }
        ));
    }

    #[test]
    fn event_kinds_round_trip() {
        for id in 1..=16 {
            assert_eq!(EventKind::from_id(id).id(), id);
            assert!(!matches!(EventKind::from_id(id), EventKind::Unknown(_)));
        }
        assert_eq!(EventKind::from_id(99), EventKind::Unknown(99));
    }

    #[test]
    fn tolerates_short_records() {
        // A writer that stopped after the target: no params, no delay, no condition type.
        let short =
            lines("<E>\n1\n2\n<As>\n<A>\n6\n1\n18\n\"x\"\n\"\"\n\"\"\n\"\"\n</A>\n</As>\n</E>");
        let events = parse_events(&short);
        assert_eq!(events[0].kind, EventKind::LeftClick);
        assert_eq!(events[0].actions[0].delay_units, 0);
        assert!(events[0].actions[0].params.is_empty());
    }

    fn link(text: &str) -> Link {
        Link::parse(&lines(text))
    }

    #[test]
    fn decodes_direct_and_linear_links() {
        let direct = link("5\n\"POINT.AV\"\n0\n0\n\"\"\n1");
        assert_eq!(direct.expression, "POINT.AV");
        assert_eq!(direct.rule, LinkRule::Direct);
        assert_eq!(direct.script_type, ScriptType::Script);
        assert_eq!(direct.apply_number(7.5), Some(7.5));
        assert_eq!(direct.apply_text(7.5), "");

        let linear = link("5\n\"POINT.AV\"\n1\n0\n\"\"\n1\n<r_l>\n4\n0\n50\n0\n100\n</r_l>");
        assert!(
            matches!(linear.rule, LinkRule::Linear { src_max, dst_max, .. } if src_max == 50.0 && dst_max == 100.0)
        );
        assert_eq!(linear.apply_number(25.0), Some(50.0));
    }

    #[test]
    fn decodes_value_tables() {
        // Bilingual label: CN_EN == 0 -> Chinese, 1 -> English; no match -> first row.
        let label = link(
            "5\n\"LANG.AV\"\n2\n0\n\"\"\n0\n<r_st>\n9\n1\n4\n2\n0\n10\n\"名称\"\n1\n20\n\"Name\"\n</r_st>",
        );
        let LinkRule::Table { mode, entries, .. } = &label.rule else {
            panic!("not a table");
        };
        assert_eq!(*mode, TableMode::Equal);
        assert_eq!(entries.len(), 2);
        assert_eq!(label.script_type, ScriptType::SinglePoint);
        assert_eq!(label.apply_text(0.0), "名称");
        assert_eq!(label.apply_text(1.0), "Name");
        assert_eq!(label.apply_text(5.0), "名称");

        // Range table of colours.
        let colour = link(
            "5\n\"X.AV\"\n2\n0\n\"\"\n1\n<r_st>\n9\n0\n3\n2\n0\n10\n255\n10\n20\n65280\n</r_st>",
        );
        assert_eq!(colour.apply_number(5.0), Some(255.0));
        assert_eq!(colour.apply_number(10.0), Some(65280.0));
    }

    #[test]
    fn decodes_text_formats() {
        let forced = link("5\n\"X.PV\"\n3\n0\n\"\"\n1\n<r_f>\n5\n0\n0\n2\n0\n\"%.2f\"\n</r_f>");
        assert!(matches!(&forced.rule, LinkRule::Format { template, .. } if template == "%.2f"));
        assert_eq!(forced.apply_text(23.4567), "23.46");
        let default = link("5\n\"X.PV\"\n3\n0\n\"\"\n1\n<r_f>\n5\n1\n0\n1\n0\n\"%d\"\n</r_f>");
        assert_eq!(default.apply_text(1.26), "1.3");
        let padded = link("5\n\"X.PV\"\n3\n0\n\"\"\n1\n<r_f>\n5\n1\n2\n1\n0\n\"%d\"\n</r_f>");
        assert_eq!(padded.apply_text(3.24), "03.2");
        let value = link("5\n\"X.PV\"\n3\n0\n\"\"\n1\n<r_f>\n5\n0\n0\n0\n0\n\"v=%d%%\"\n</r_f>");
        assert_eq!(value.apply_text(3.9), "v=3%");
    }

    #[test]
    fn multi_line_expression_stays_one_value() {
        let l = link(
            "5\n\"IF A.TA == 0 THEN\nA.DS\nELSE\n14\nEND IF\"\n2\n0\n\"\"\n1\n<r_st>\n9\n1\n4\n1\n0\n42\n\"x\"\n</r_st>",
        );
        assert!(l.expression.starts_with("IF A.TA == 0 THEN\nA.DS"));
        assert!(matches!(l.rule, LinkRule::Table { .. }));
    }

    #[test]
    fn typed_views_on_a_parsed_picture() {
        let text = "<O>\n11\n<Ps>\n<P>\n7  \n120\n7\n5\n0\n30\n0\n1\n<L>\n5\n\"POINT.AV\"\n0\n0\n\"\"\n0\n</L>\n</P>\n</Ps>\n<Es>\n<E>\n3\n1\n0\n0\n<As>\n<A>\n12\n9\n40\n\"login\"\n\"\"\n\"\"\n\"\"\n\"\"\n1\n3\n1\n0\n1\n</A>\n</As>\n</E>\n</Es>\n</O>\n";
        let picture = parse_picture(text).unwrap();
        let object = &picture.roots[0];
        let events = object.typed_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0].actions[0].op,
            ActionOp::Logon {
                logoff: false,
                confirm: true
            }
        ));
        let links = object.prop(120).unwrap().typed_links();
        assert_eq!(links[0].expression, "POINT.AV");
        let mut coverage = RuntimeCoverage::default();
        coverage.add_picture(&picture);
        assert_eq!(
            (coverage.events, coverage.actions, coverage.links),
            (1, 1, 1)
        );
        assert!(coverage.unknown_action_codes.is_empty());
    }
}
