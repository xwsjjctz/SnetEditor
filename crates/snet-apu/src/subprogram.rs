//! Offline editing of the project subprogram library (工程子程序库, `Cfg/apu/CtrlPrjSrc.iec`):
//! create an ST subprogram, declare its variables, write its ST code — the steps of
//! 工程管理器 → 全局模块 → 工程子程序管理器 → 新建程序 (文本语言(ST)) → 局部变量 → 编辑.
//!
//! What the editor saves for one new, not yet compiled ST subprogram (CS01, 2026-11-15,
//! `LPF`; compared with the library before it existed):
//!
//! * `CtrlPrjSrc.iec` — the new `FUNCTION_BLOCK <NAME> ` after the last one, with record 11
//!   `{11|0x200008|<number>|0|0|1.0000|10|-1|-1|0|0|0}` (`0x200008` = ST subprogram), the fixed
//!   uncompiled records 12/15/16, the `VAR_INPUT` / `VAR_TEMP` / `VAR_OUTPUT` sections
//!   (`NAME AT %1: REAL := 0.0000;(**)`) and the ST text as record 20; record 6 field 3 = the
//!   highest POU number, fields 6/7 = save time.
//! * `ArithID.def` of the library: unchanged. `eng0000*.prj*`: rewritten by the editor with
//!   uninitialised buffer bytes and left stale until the subprogram is compiled; the editor
//!   tolerates them (the library's `eng00002.prj` stayed at 2023 while its source changed).
//!
//! Compiling the subprogram in the library adds the compiled blocks (`31|6` with a `条件功能`
//! scope, see [`super::iec::ApuBlock::condition`]) and fills records 15/16. An edit made here
//! drops those again — they would no longer match the source — so the result is always the
//! uncompiled form, and the editor must compile it (and the stations re-activate it) before use.
//! Station copies (`DataNN/apu`) are never touched.
use super::edit::{
    block_info, block_templates, format_constant, fresh_block, input_at, link_record, output_at,
    pou_views, read_hashed, render, set, text, tokenize as tokenize_iec, BlockSpec, PinSource,
    Segment,
};
use super::iec::{parse_document, pou_language};
use super::library::parse_dodef;
use super::ApuPouKind;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use snet_protocol::{
    blackbox::reencode_project_file_resized,
    crc32, decode_project_file,
    project_mapping::{manifest, publish_copy, ProjectEdit},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

const IEC_HEADER: usize = 32;
/// Record 11 field 1 of an ST subprogram (low byte 8 = ST, 0x200000 = function block).
const ST_SUBPROGRAM: u32 = 0x0020_0008;
const SEP: char = '\u{1}';

/// Words the editor rejects as names: the IEC 61131-3 keyword table compiled into
/// the UWinTechPro 1.07a editor. `IN` is in it — the editor refuses a
/// variable called `IN`.
pub const RESERVED_WORDS: &[&str] = &[
    "ACTION",
    "ADD",
    "AND",
    "ANDN",
    "AT",
    "BOOL",
    "BY",
    "BYTE",
    "CAL",
    "CASE",
    "CONFIGURATION",
    "DATE",
    "DATEANDTIME",
    "DIV",
    "DO",
    "DWORD",
    "ELSE",
    "ELSIF",
    "END_ACTION",
    "END_CASE",
    "END_CONFIGURATION",
    "END_FOR",
    "END_FUNCTION",
    "END_FUNCTION_BLOCK",
    "END_IF",
    "END_PROGRAM",
    "END_REPEAT",
    "END_RESOURCE",
    "END_STEP",
    "END_STRUCT",
    "END_TRANSITION",
    "END_TYPE",
    "END_VAR",
    "END_WHILE",
    "EQ",
    "EXIT",
    "FALSE",
    "F_EDGE",
    "F_TRIG",
    "FIND",
    "FOR",
    "FROM",
    "FUNCTION",
    "FUNCTION_BLOCK",
    "GE",
    "GT",
    "IF",
    "IN",
    "INITIAL_STEP",
    "INSERT",
    "INT",
    "INTERVAL",
    "JMP",
    "JMPC",
    "JMPCN",
    "JMPN",
    "LD",
    "LDN",
    "LE",
    // Not in the editor's keyword table, but the editor refused it for an FBD subprogram variable
    // (2026-11-15, FBT sample).
    "LO",
    "LT",
    "MOD",
    "MOVE",
    "MUL",
    "NE",
    "NOT",
    "OF",
    "ON",
    "OR",
    "ORN",
    "PRIORITY",
    "PROGRAM",
    "R_TRIG",
    "READ_ONLY",
    "READ_WRITE",
    "REAL",
    "REPEAT",
    "RESOURCE",
    "RET",
    "RETAIN",
    "RETC",
    "RETN",
    "RETCN",
    "RETURN",
    "SINGLE",
    "ST",
    "STEP",
    "STN",
    "STRUCT",
    "SUB",
    "TASK",
    "THEN",
    "TIME",
    "TO",
    "TRANSITION",
    "TRUE",
    "TYPE",
    "UINT",
    "UNTIL",
    "VAR",
    "VAR_ACCESS",
    "VAR_CONST",
    "VAR_EXTERNAL",
    "VAR_GLOBAL",
    "VAR_INPUT",
    "VAR_IN_OUT",
    "VAR_OUTPUT",
    "VAR_TEMP",
    "WHILE",
    "WITH",
    "XOR",
    "XORN",
    "R",
    "S",
];

// ---------------------------------------------------------------------------------------
// Spec
// ---------------------------------------------------------------------------------------

/// `snet apu subprogram --spec`: one subprogram of the library.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SubprogramSpec {
    pub name: String,
    /// Create the subprogram (`"ST"`; FBD subprograms have to be created in the editor). Omit to
    /// edit an existing ST subprogram.
    #[serde(default)]
    pub create: Option<String>,
    /// Each list given replaces that whole section (editor order = pin order); omitted lists stay.
    #[serde(default)]
    pub inputs: Option<Vec<VariableSpec>>,
    #[serde(default)]
    pub outputs: Option<Vec<VariableSpec>>,
    #[serde(default)]
    pub temps: Option<Vec<VariableSpec>>,
    /// FBD subprograms (`"create": "FBD"`): the blocks inside, written in this order — which is
    /// also their execution order inside an instance (`--fb-order file`, vendor-verified), so a
    /// block should come after the blocks it reads from. Pins as in `apu add-blocks`, with
    /// `"$NAME"` for a variable of this subprogram (inputs/temps on input pins, outputs/temps on
    /// output pins); record points and links to blocks outside are not supported.
    #[serde(default)]
    pub blocks: Vec<BlockSpec>,
    /// ST code (record 20). The CLI also accepts `"source_file"` and fills this in.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default, skip_serializing)]
    pub source_file: Option<PathBuf>,
    /// The subprogram's 注释 (what the algorithm editor shows when the mouse rests on an
    /// instance; `\n` starts a new line). Given alone with `name` it changes only the comment,
    /// in the library and in every station that activated the subprogram — no re-activation,
    /// instances stay as they are.
    #[serde(default)]
    pub comment: Option<String>,
    /// Move blocks inside an existing subprogram: block number → `[x, y]` (x = block centre,
    /// y = top, as `apu inspect` prints them); every link of the subprogram is redrawn. Like
    /// `comment`, given without other changes it edits the library and every activated copy.
    #[serde(default)]
    pub layout: Option<BTreeMap<u32, [i32; 2]>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VariableSpec {
    pub name: String,
    /// `REAL`/`模拟量`, `INT`/`整型量`, `BOOL`/`开关量`.
    #[serde(rename = "type")]
    pub data_type: String,
    #[serde(default)]
    pub initial: f64,
    /// 保持 (掉电保持).
    #[serde(default)]
    pub retain: bool,
    #[serde(default)]
    pub comment: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum VarType {
    Real,
    Int,
    Bool,
}

impl VarType {
    fn parse(text: &str) -> Result<Self> {
        Ok(match text.trim().to_uppercase().as_str() {
            "REAL" | "模拟量" | "FLOAT" => Self::Real,
            "INT" | "整型量" => Self::Int,
            "BOOL" | "开关量" => Self::Bool,
            other => bail!(
                "unknown variable type {other:?}; use REAL (模拟量), INT (整型量) or BOOL (开关量)"
            ),
        })
    }

    fn keyword(self) -> &'static str {
        match self {
            Self::Real => "REAL",
            Self::Int => "INT",
            Self::Bool => "BOOL",
        }
    }
}

// ---------------------------------------------------------------------------------------
// ST checks
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct StFinding {
    /// `error` (the editor will refuse it) or `warn`.
    pub level: &'static str,
    pub message: String,
}

#[derive(Clone, Debug)]
struct Token {
    text: String,
    line: usize,
}

fn tokenize(source: &str) -> Result<Vec<Token>> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let (mut i, mut line) = (0usize, 1usize);
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '(' && chars.get(i + 1) == Some(&'*') {
            let start = line;
            i += 2;
            loop {
                ensure!(
                    i + 1 < chars.len(),
                    "line {start}: comment (* … not closed with *)"
                );
                if chars[i] == '\n' {
                    line += 1;
                }
                if chars[i] == '*' && chars[i + 1] == ')' {
                    i += 2;
                    break;
                }
                i += 1;
            }
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push(Token {
                text: chars[start..i].iter().collect(),
                line,
            });
        } else if c.is_ascii_digit() {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '#')
            {
                i += 1;
            }
            tokens.push(Token {
                text: chars[start..i].iter().collect(),
                line,
            });
        } else {
            let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
            let op = if [":=", "<>", "<=", ">=", "=>", "**"].contains(&two.as_str()) {
                two
            } else {
                c.to_string()
            };
            i += op.chars().count();
            tokens.push(Token { text: op, line });
        }
    }
    Ok(tokens)
}

/// Static checks of an ST subprogram body against its declarations — the mistakes the vendor
/// compiler reports one at a time (`输出变量不可读`, undeclared names, an `IF` without `END_IF`).
/// Pure text analysis; passing it does not mean the editor will compile the code.
pub fn check_st(
    source: &str,
    inputs: &[String],
    outputs: &[String],
    temps: &[String],
) -> Vec<StFinding> {
    let mut findings = Vec::new();
    let mut error = |m: String| {
        findings.push(StFinding {
            level: "error",
            message: m,
        })
    };
    if source.contains('"') {
        error("ST code cannot contain a double quote (\"): the source is stored inside one".into());
    }
    let tokens = match tokenize(source) {
        Ok(tokens) => tokens,
        Err(e) => {
            error(e.to_string());
            return findings;
        }
    };
    let upper = |s: &str| s.to_ascii_uppercase();
    let declared: HashSet<String> = inputs
        .iter()
        .chain(outputs)
        .chain(temps)
        .map(|n| upper(n))
        .collect();
    let input_set: HashSet<String> = inputs.iter().map(|n| upper(n)).collect();
    let output_set: HashSet<String> = outputs.iter().map(|n| upper(n)).collect();
    const LANGUAGE: &[&str] = &[
        "IF", "THEN", "ELSIF", "ELSEIF", "ELSE", "END_IF", "CASE", "OF", "END_CASE", "AND", "OR",
        "XOR", "NOT", "MOD", "TRUE", "FALSE",
    ];
    let (mut ifs, mut end_ifs, mut cases, mut end_cases) = (0, 0, 0, 0);
    let mut warned_elseif = false;
    let mut warned_loop = false;
    let mut warn = Vec::new();
    for (k, token) in tokens.iter().enumerate() {
        let word = upper(&token.text);
        let next = tokens.get(k + 1).map(|t| t.text.as_str());
        let prev = k.checked_sub(1).map(|p| tokens[p].text.as_str());
        match word.as_str() {
            "IF" => ifs += 1,
            "END_IF" => end_ifs += 1,
            "CASE" => cases += 1,
            "END_CASE" => end_cases += 1,
            "ELSEIF" | "ELSIF" if !warned_elseif => {
                warned_elseif = true;
                warn.push(format!(
                    "line {}: {} — the vendor manual (4.7) writes ELSEIF, the editor's keyword table has ELSIF; neither is confirmed to compile, two separate IF blocks are safe",
                    token.line, token.text
                ));
            }
            "FOR" | "WHILE" | "REPEAT" if !warned_loop => {
                warned_loop = true;
                warn.push(format!(
                    "line {}: {} — loops are not among the statements of the vendor manual (4.7: assignment, call, IF, CASE)",
                    token.line, token.text
                ));
            }
            _ => {}
        }
        let is_name = token
            .text
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
        if !is_name || LANGUAGE.contains(&word.as_str()) {
            continue;
        }
        // `TAG.AV` (record point) and the member after the dot, calls `FUN(…)`: not variables.
        if next == Some(".") || prev == Some(".") || next == Some("(") {
            continue;
        }
        let assigned = next == Some(":=");
        if !declared.contains(&word) {
            error(format!("line {}: {} is not declared (not a VAR_INPUT / VAR_OUTPUT / VAR_TEMP of this subprogram)", token.line, token.text));
        } else if output_set.contains(&word) && !assigned {
            error(format!("line {}: output {} is read — the editor refuses it (输出变量不可读); keep the value in a VAR_TEMP and assign the output from it", token.line, token.text));
        } else if input_set.contains(&word) && assigned {
            error(format!(
                "line {}: input {} is written (输入变量不可写)",
                token.line, token.text
            ));
        }
    }
    for line in mixed_nested_branches(&tokens) {
        error(format!(
            "line {line}: this IF/CASE branch holds a nested IF/CASE and other statements — the editor refuses it (嵌套的内层IF、CASE语句前后不能有其他普通语句); a branch may hold only plain statements or only IF/CASE statements: move the plain ones to the top level or into an IF of their own"
        ));
    }
    if ifs != end_ifs {
        error(format!(
            "{ifs} IF but {end_ifs} END_IF — every IF needs its own END_IF;"
        ));
    }
    if cases != end_cases {
        error(format!("{cases} CASE but {end_cases} END_CASE"));
    }
    for name in outputs {
        let assigned = tokens
            .windows(2)
            .any(|w| w[0].text.eq_ignore_ascii_case(name) && w[1].text == ":=");
        if !assigned {
            warn.push(format!("output {name} is never assigned"));
        }
    }
    for message in warn {
        findings.push(StFinding {
            level: "warn",
            message,
        });
    }
    findings
}

/// Lines of the IF/ELSIF/ELSE/CASE branches that mix a nested IF/CASE with plain statements.
/// A compilation check reported one error per mixed branch. The same
/// combination at the top level was accepted.
fn mixed_nested_branches(tokens: &[Token]) -> Vec<usize> {
    struct Branch {
        line: usize,
        case: bool,
        nested: bool,
        plain: bool,
    }
    fn close(branch: &Branch, out: &mut Vec<usize>) {
        if branch.nested && branch.plain {
            out.push(branch.line);
        }
    }
    let mut stack: Vec<Branch> = Vec::new();
    let mut out = Vec::new();
    for token in tokens {
        let word = token.text.to_ascii_uppercase();
        match word.as_str() {
            "IF" | "CASE" => {
                if let Some(top) = stack.last_mut() {
                    top.nested = true;
                }
                stack.push(Branch {
                    line: token.line,
                    case: word == "CASE",
                    nested: false,
                    plain: false,
                });
            }
            "ELSIF" | "ELSEIF" | "ELSE" => {
                if let Some(top) = stack.last_mut() {
                    close(top, &mut out);
                    *top = Branch {
                        line: token.line,
                        case: top.case,
                        nested: false,
                        plain: false,
                    };
                }
            }
            "END_IF" | "END_CASE" => {
                if let Some(top) = stack.pop() {
                    close(&top, &mut out);
                }
            }
            // A CASE label (`1:` / `1, 2:`) starts the next branch.
            ":" => {
                if let Some(top) = stack.last_mut().filter(|b| b.case) {
                    close(top, &mut out);
                    top.line = token.line;
                    top.nested = false;
                    top.plain = false;
                }
            }
            ":=" => {
                if let Some(top) = stack.last_mut() {
                    top.plain = true;
                }
            }
            _ => {}
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn check_name(name: &str, what: &str) -> Result<()> {
    ensure!(
        name.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "{what} {name:?}: letters, digits and '_' only, not starting with a digit"
    );
    ensure!(
        !RESERVED_WORDS
            .iter()
            .any(|w| w.eq_ignore_ascii_case(name)),
        "{what} {name:?} is a reserved word of the editor (IEC keyword table); pick another name (e.g. IN → INPUT)"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Text generation
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct Variable {
    pub name: String,
    pub data_type: VarType,
    pub initial: f64,
    pub retain: bool,
    pub comment: String,
}

fn variable_line(v: &Variable) -> String {
    let value = match v.data_type {
        VarType::Real => format!("{:.4}", v.initial),
        VarType::Int | VarType::Bool => format!("{}", v.initial.round() as i64),
    };
    format!(
        "{} AT %1: {}{} := {value};(*{}*)",
        v.name,
        v.data_type.keyword(),
        if v.retain { " RETAIN" } else { "" },
        v.comment
    )
}

fn section(kind: &str, vars: &[Variable]) -> String {
    let mut out = format!("{kind}\r\n");
    for v in vars {
        out.push_str(&variable_line(v));
        out.push_str("\r\n");
    }
    out.push_str("END_VAR\r\n");
    out
}

/// The whole `FUNCTION_BLOCK … END_FUNCTION_BLOCK` text, uncompiled.
fn pou_text(
    name: &str,
    header: &str,
    attributes: &str,
    inputs: &[Variable],
    temps: &[Variable],
    outputs: &[Variable],
    source: &str,
) -> String {
    format!(
        "FUNCTION_BLOCK {name} \r\n{header}{attributes}{{15{SEP}0{SEP}1{SEP}1{SEP}1{SEP}1{SEP}-1{SEP}-1{SEP}-1{SEP}-1}}{{16{SEP}-1{SEP}-1{SEP}-1{SEP}0}}\r\n{}\r\n{}\r\n{}{{20{SEP}0{SEP}0{SEP}\"{source}\"}}\r\nEND_FUNCTION_BLOCK",
        section("VAR_INPUT", inputs),
        section("VAR_TEMP", temps),
        section("VAR_OUTPUT", outputs),
    )
}

/// Record 11 field 1 of an FBD subprogram (low byte 1 = FBD, 0x200000 = function block).
const FBD_SUBPROGRAM: u32 = 0x0020_0001;

/// A new FBD subprogram exactly as the editor saves one (CS01 FBT sample, 2026-11-15):
/// header 11/12/23, the network comment, each block and link record + CRLF, record 15 (block
/// slots newest first, `index|1|1` — the library allocates no arith ids), the variable sections
/// and an empty `VAR` section. No record 16: compiling it in the library changes nothing.
fn fbd_pou_text(
    name: &str,
    number: u32,
    body: &FbdBody,
    inputs: &[Variable],
    temps: &[Variable],
    outputs: &[Variable],
) -> String {
    let n = body.blocks.len();
    let mut slots = format!("{{15{SEP}{n}{SEP}1{SEP}1{SEP}1{SEP}1{SEP}-1{SEP}-1{SEP}-1{SEP}-1");
    for block in body.blocks.iter().rev() {
        slots.push_str(&format!("{SEP}{}{SEP}1{SEP}1", block.index));
    }
    slots.push('}');
    format!(
        "FUNCTION_BLOCK {name} \r\n\
         {{11{SEP}{FBD_SUBPROGRAM}{SEP}{number}{SEP}0{SEP}0{SEP}1.0000{SEP}10{SEP}-1{SEP}-1{SEP}0{SEP}0{SEP}0}}\
         {{12{SEP}{n}{SEP}0{SEP}\"\"{SEP}\"\"{SEP}0{SEP}0{SEP}0{SEP}0{SEP}\"\"{SEP}-1{SEP}0{SEP}\"FFFFFFFFFFFFFFFF\"{SEP}-1{SEP}0{SEP}0}}\
         {{23{SEP}0{SEP}\"\"{SEP}15{SEP}5{SEP}0{SEP}0{SEP}\"\"{SEP}15{SEP}11{SEP}130{SEP}18}}(*FBD_Network的序号、Label、注释*)\r\n\
         {}{slots}\r\n{}\r\n{}\r\n{}\r\nVAR\r\nEND_VAR\r\n\r\nEND_FUNCTION_BLOCK",
        body.records,
        section("VAR_INPUT", inputs),
        section("VAR_TEMP", temps),
        section("VAR_OUTPUT", outputs),
    )
}

#[derive(Clone, Debug, Serialize)]
pub struct FbdBlock {
    pub id: String,
    pub index: u32,
    pub type_name: String,
    pub x: i32,
    pub y: i32,
    /// Where the template record came from (`POU#index`).
    pub template: String,
}

/// The generated inside of an FBD subprogram.
struct FbdBody {
    /// Block then link records, each followed by CRLF (GBK-safe ASCII).
    records: String,
    blocks: Vec<FbdBlock>,
    links: usize,
}

/// Block records of a new FBD subprogram, cloned from blocks of the same type anywhere in the
/// project (library and stations), with pins bound to constants, the subprogram's variables
/// (`"$NAME"`: kind 4 = VAR_INPUT by 1-based position (EN is 0), kind 5 = VAR_OUTPUT, kind 6 =
/// VAR_TEMP, both 0-based — as the editor saved FBT and as the vendor's TPr is written) or links.
fn fbd_body(
    project: &Path,
    library_plain: &[u8],
    system_dir: Option<&Path>,
    specs: &[BlockSpec],
    (inputs, temps, outputs): (&[Variable], &[Variable], &[Variable]),
    findings: &mut Vec<StFinding>,
) -> Result<FbdBody> {
    ensure!(!specs.is_empty(), "an FBD subprogram needs \"blocks\"");
    let dir = system_dir
        .context("--system-dir (UWin System with Dodef_0.sfb) is needed for FBD blocks")?;
    let types = parse_dodef(&std::fs::read(dir.join("Dodef_0.sfb")).context("read Dodef_0.sfb")?)?;
    let by_name: std::collections::HashMap<String, (u32, String)> = types
        .types
        .values()
        .map(|t| (t.name.to_ascii_uppercase(), (t.id, t.name.clone())))
        .collect();
    // Templates: every station's algorithm source first (editor-placed program blocks carry the
    // pin defaults, e.g. AND6 inputs 1), then the library.
    let mut templates = std::collections::HashMap::new();
    let mut sources = Vec::new();
    for entry in std::fs::read_dir(project)? {
        let path = entry?.path().join("apu").join("CtrlPrjSrc.iec");
        let is_station = path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("Data"));
        if is_station && path.is_file() {
            sources.push(decode_project_file(&std::fs::read(&path)?)?);
        }
    }
    sources.push(library_plain.to_vec());
    // Program blocks first: blocks inside the vendor's function blocks (MotorA's AND6 has an
    // input set to 0) do not carry the plain defaults.
    for programs_only in [true, false] {
        for plain in &sources {
            let segments = tokenize_iec(&plain[IEC_HEADER.min(plain.len())..])?;
            let pous: Vec<_> = pou_views(&segments)?
                .into_iter()
                .filter(|p| !(programs_only && p.function_block))
                .collect();
            block_templates(&segments, &pous, "", &mut templates)?;
        }
    }
    let var = |name: &str| -> Option<(&'static str, usize)> {
        let find = |list: &[Variable]| list.iter().position(|v| v.name.eq_ignore_ascii_case(name));
        find(inputs)
            .map(|i| ("input", i))
            .or_else(|| find(outputs).map(|i| ("output", i)))
            .or_else(|| find(temps).map(|i| ("temp", i)))
    };

    let mut records: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut defaults = Vec::new();
    let mut infos = Vec::new();
    let mut blocks: Vec<FbdBlock> = Vec::new();
    for (n, spec) in specs.iter().enumerate() {
        ensure!(
            !blocks.iter().any(|b| b.id == spec.id),
            "block id {} is used twice",
            spec.id
        );
        ensure!(spec.x >= 0 && spec.y >= 0, "{}: negative position", spec.id);
        ensure!(
            spec.run_after.is_none(),
            "{}: run_after does not apply inside a subprogram (its blocks run in the order given)",
            spec.id
        );
        let (type_id, type_name) = match spec.block_type.trim().parse::<u32>() {
            Ok(id) => (
                id,
                types
                    .types
                    .get(&id)
                    .map(|t| t.name.clone())
                    .unwrap_or_default(),
            ),
            Err(_) => by_name
                .get(&spec.block_type.trim().to_ascii_uppercase())
                .cloned()
                .with_context(|| format!("{}: unknown block type {}", spec.id, spec.block_type))?,
        };
        let (template, origin) = templates.get(&type_id).cloned().with_context(|| {
            format!(
                "{}: no {} block exists anywhere in the project to clone; place one in the editor first",
                spec.id, spec.block_type
            )
        })?;
        let index = n as u32 + 1;
        let (mut record, mut pin_defaults) = fresh_block(template, index, spec.x, spec.y)?;
        // The template's value is a default only where that pin was not a constant; the help
        // pages give the real ones (算法管理器.chm: AND6 1, OR6/TON/LTCH 0, CMPR/ALGFX 0.0).
        for (pin, default) in pin_defaults.iter_mut().enumerate().skip(1) {
            let type_code = text(&record[input_at(pin) + 4]);
            *default = if type_code == "0" {
                b"0.0000".to_vec()
            } else if type_name.eq_ignore_ascii_case("AND6") {
                b"1".to_vec()
            } else if ["OR6", "TON", "LTCH", "CMPR", "ALGFX"]
                .iter()
                .any(|t| type_name.eq_ignore_ascii_case(t))
            {
                b"0".to_vec()
            } else {
                default.clone()
            };
        }
        // Inside a subprogram the editor writes every unset input as a constant holding the
        // pin's default (FBT: AND6 inputs `1|-1|5|1`, TON IN `1|-1|5|0`), not as unconnected.
        for (pin, default) in pin_defaults.iter().enumerate().skip(1) {
            let o = input_at(pin);
            if text(&record[o + 2]) == "3" {
                set(&mut record, o + 2, 1);
                record[o + 5] = default.clone();
            }
        }
        infos.push(block_info(&record)?);
        records.push(record);
        defaults.push(pin_defaults);
        blocks.push(FbdBlock {
            id: spec.id.clone(),
            index,
            type_name,
            x: spec.x,
            y: spec.y,
            template: origin,
        });
    }

    let mut links = Vec::new();
    let mut written: Vec<Option<String>> = vec![None; outputs.len()];
    let mut read_inputs = vec![false; inputs.len()];
    for (n, spec) in specs.iter().enumerate() {
        let info = &infos[n];
        for (&pin, source) in &spec.inputs {
            ensure!(
                pin >= 1 && (pin as usize) <= info.nin,
                "{}: input {pin} out of range 1..={}",
                spec.id,
                info.nin
            );
            let o = input_at(pin as usize - 1);
            let type_code = text(&records[n][o + 4]);
            let default = if type_code == "0" {
                b"0.0000".to_vec()
            } else {
                defaults[n][pin as usize - 1].clone()
            };
            match source {
                PinSource::Constant(value) => {
                    ensure!(value.is_finite(), "{}: input {pin} is not finite", spec.id);
                    set(&mut records[n], o + 2, 1);
                    set(&mut records[n], o + 3, -1);
                    records[n][o + 5] = format_constant(*value, &type_code).into_bytes();
                }
                PinSource::Point(name) => {
                    let name = name.strip_prefix('$').with_context(|| {
                        format!(
                            "{}: input {pin}: inside a subprogram pins take \"$VARIABLE\" (record points are not supported)",
                            spec.id
                        )
                    })?;
                    let (kind, at) = var(name)
                        .with_context(|| format!("{}: input {pin}: ${name} is not declared", spec.id))?;
                    let (code, reference) = match kind {
                        "input" => {
                            read_inputs[at] = true;
                            (4, at + 1)
                        }
                        "temp" => (6, at),
                        _ => bail!(
                            "{}: input {pin}: ${name} is an output variable (输出变量不可读)",
                            spec.id
                        ),
                    };
                    set(&mut records[n], o + 2, code);
                    set(&mut records[n], o + 3, reference);
                    records[n][o + 5] = default;
                }
                PinSource::Link { from, out } => {
                    ensure!(pin >= 2, "{}: links into EN are not supported", spec.id);
                    let src = specs
                        .iter()
                        .position(|b| b.id == *from)
                        .with_context(|| format!("{}: input {pin}: unknown block id {from}", spec.id))?;
                    let src_info = &infos[src];
                    ensure!(
                        *out >= 1 && (*out as usize) <= src_info.nout,
                        "{}: input {pin}: {from} has outputs 1..={}",
                        spec.id,
                        src_info.nout
                    );
                    if src >= n {
                        findings.push(StFinding {
                            level: "warn",
                            message: format!(
                                "{} reads {from}, which comes later: blocks run in the order given, so {} sees {from}'s value from the previous cycle",
                                spec.id, spec.id
                            ),
                        });
                    }
                    let so = output_at(src_info.nin, *out as usize - 1);
                    set(&mut records[src], so + 2, 3);
                    set(&mut records[n], o + 2, 3);
                    set(&mut records[n], o + 3, -1);
                    records[n][o + 5] = defaults[n][pin as usize - 1].clone();
                    let id = 512 + links.len() as u32;
                    links.push(link_record(
                        id,
                        (blocks[src].index, specs[src].x, specs[src].y, *out),
                        (blocks[n].index, spec.x, spec.y, pin),
                    ));
                }
                PinSource::Existing { .. } => bail!(
                    "{}: input {pin}: {{\"block\": …}} links to a program block; inside a subprogram use {{\"from\": \"id\", \"out\": …}}",
                    spec.id
                ),
            }
        }
    }
    for (n, spec) in specs.iter().enumerate() {
        let info = &infos[n];
        for (&pin, target) in &spec.outputs {
            ensure!(
                pin >= 1 && (pin as usize) <= info.nout,
                "{}: output {pin} out of range 1..={}",
                spec.id,
                info.nout
            );
            let name = target.strip_prefix('$').with_context(|| {
                format!(
                    "{}: output {pin}: inside a subprogram outputs take \"$VARIABLE\"",
                    spec.id
                )
            })?;
            let (kind, at) = var(name)
                .with_context(|| format!("{}: output {pin}: ${name} is not declared", spec.id))?;
            let o = output_at(info.nin, pin as usize - 1);
            ensure!(
                text(&records[n][o + 2]) != "3",
                "{}: output {pin} is both linked and written to ${name}; not supported",
                spec.id
            );
            let (code, reference) = match kind {
                "output" => {
                    if let Some(other) = &written[at] {
                        bail!("${name} is written by both {other} and {}", spec.id);
                    }
                    written[at] = Some(spec.id.clone());
                    (5, at)
                }
                "temp" => (6, at),
                _ => bail!(
                    "{}: output {pin}: ${name} is an input variable (输入变量不可写)",
                    spec.id
                ),
            };
            set(&mut records[n], o + 2, code);
            set(&mut records[n], o + 3, reference);
        }
    }
    for (v, w) in outputs.iter().zip(&written) {
        if w.is_none() {
            findings.push(StFinding {
                level: "warn",
                message: format!("output {} is never written by a block", v.name),
            });
        }
    }
    for (v, r) in inputs.iter().zip(&read_inputs) {
        if !r {
            findings.push(StFinding {
                level: "warn",
                message: format!("input {} is not used by any block", v.name),
            });
        }
    }
    let mut text_out = String::new();
    for record in records.iter().chain(&links) {
        let bytes = render(&[], &[Segment::Record(record.clone())]);
        text_out
            .push_str(std::str::from_utf8(&bytes).context("a cloned block record is not ASCII")?);
        text_out.push_str("\r\n");
    }
    Ok(FbdBody {
        records: text_out,
        blocks,
        links: links.len(),
    })
}

fn new_header(number: u32) -> String {
    format!("{{11{SEP}{ST_SUBPROGRAM}{SEP}{number}{SEP}0{SEP}0{SEP}1.0000{SEP}10{SEP}-1{SEP}-1{SEP}0{SEP}0{SEP}0}}")
}

fn new_attributes() -> String {
    format!(
        "{{12{SEP}0{SEP}0{SEP}\"\"{SEP}\"\"{SEP}0{SEP}0{SEP}0{SEP}0{SEP}\"\"{SEP}-1{SEP}0{SEP}\"FFFFFFFFFFFFFFFF\"{SEP}-1{SEP}0{SEP}-1}}"
    )
}

/// Record 12 of an existing subprogram with the compile marker (last field) reset to `-1`.
fn uncompiled_attributes(record: &str) -> Result<String> {
    let inner = record
        .strip_prefix('{')
        .and_then(|r| r.strip_suffix('}'))
        .context("record 12 is not a {…} record")?;
    let mut fields: Vec<&str> = inner.split(SEP).collect();
    ensure!(
        fields.len() >= 16 && fields[0] == "12",
        "unexpected record 12 layout"
    );
    let last = fields.len() - 1;
    fields[last] = "-1";
    Ok(format!("{{{}}}", fields.join(&SEP.to_string())))
}

// ---------------------------------------------------------------------------------------
// Byte-level edit of CtrlPrjSrc.iec
// ---------------------------------------------------------------------------------------

/// Byte range of one record `{<tag>…}` starting at or after `from` (records hold no nested braces
/// outside quotes; GBK trail bytes are ≥ 0x40, so `{` / `}` / `\x01` / `"` are never inside one).
fn record_range(body: &[u8], from: usize, tag: &str) -> Option<(usize, usize)> {
    let needle = [b"{".as_slice(), tag.as_bytes(), b"\x01"].concat();
    let start = from
        + body[from..]
            .windows(needle.len())
            .position(|w| w == needle)?;
    let mut quoted = false;
    for (k, &b) in body[start..].iter().enumerate() {
        match b {
            b'"' => quoted = !quoted,
            b'}' if !quoted => return Some((start, start + k + 1)),
            _ => {}
        }
    }
    None
}

fn gbk(text: &str, what: &str) -> Result<Vec<u8>> {
    let (bytes, _, bad) = encoding_rs::GBK.encode(text);
    ensure!(!bad, "{what} has characters outside GBK");
    Ok(bytes.into_owned())
}

/// Record 6 field 3: the highest POU number handed out (3 → 4 when the editor created `LPF`).
fn configured_highest(body: &[u8]) -> Result<u32> {
    let (start, end) = record_range(body, 0, "6").context("no CONFIGURATION record 6")?;
    let text = std::str::from_utf8(&body[start + 1..end - 1]).context("record 6 is not ASCII")?;
    text.split(SEP)
        .nth(3)
        .and_then(|f| f.trim().parse().ok())
        .context("record 6 field 3 is not a number")
}

/// Record 6: field 3 = highest POU number (when given), fields 6/7 = save time.
fn touch_configuration(
    body: &mut Vec<u8>,
    highest: Option<u32>,
    saved_at: (i64, &str),
) -> Result<()> {
    let (start, end) = record_range(body, 0, "6").context("no CONFIGURATION record 6")?;
    let text =
        String::from_utf8(body[start + 1..end - 1].to_vec()).context("record 6 is not ASCII")?;
    let mut fields: Vec<String> = text.split(SEP).map(str::to_owned).collect();
    ensure!(fields.len() >= 8, "record 6 is too short");
    if let Some(n) = highest {
        fields[3] = n.to_string();
    }
    fields[6] = saved_at.0.to_string();
    fields[7] = format!("\"{}\"", saved_at.1);
    let new = format!("{{{}}}", fields.join(&SEP.to_string()));
    body.splice(start..end, new.into_bytes());
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct SubprogramReport {
    pub source: PathBuf,
    pub library: String,
    pub output: Option<PathBuf>,
    pub name: String,
    pub created: bool,
    pub number: u32,
    pub inputs: Vec<Variable>,
    pub outputs: Vec<Variable>,
    pub temps: Vec<Variable>,
    pub source_lines: usize,
    /// `ST` or `FBD`.
    pub language: &'static str,
    /// FBD: the blocks generated inside, and the number of links between them.
    pub blocks: Vec<FbdBlock>,
    pub links: usize,
    /// Compiled blocks of the old version that were dropped (0 when it was never compiled).
    pub dropped_compiled_blocks: usize,
    pub findings: Vec<StFinding>,
    pub written_files: Vec<String>,
    pub next_steps: &'static str,
    /// Only the comment changed (library + stations).
    pub comment_only: bool,
    pub comment: Option<String>,
}

fn to_variables(specs: &[VariableSpec]) -> Result<Vec<Variable>> {
    specs
        .iter()
        .map(|s| {
            check_name(&s.name, "variable")?;
            let data_type =
                VarType::parse(&s.data_type).with_context(|| format!("variable {}", s.name))?;
            if data_type == VarType::Bool {
                ensure!(
                    s.initial == 0.0 || s.initial == 1.0,
                    "variable {}: BOOL initial must be 0 or 1",
                    s.name
                );
            }
            ensure!(
                !s.comment.contains("*)") && !s.comment.contains(['\r', '\n', '"']),
                "variable {}: comment must be one line without *) or \"",
                s.name
            );
            Ok(Variable {
                name: s.name.clone(),
                data_type,
                initial: s.initial,
                retain: s.retain,
                comment: s.comment.clone(),
            })
        })
        .collect()
}

fn from_declared(section: Option<&super::iec::ApuVariableSection>) -> Result<Vec<Variable>> {
    let Some(section) = section else {
        return Ok(Vec::new());
    };
    section
        .variables
        .iter()
        .map(|v| {
            let data_type = VarType::parse(v.data_type.as_deref().unwrap_or("REAL"))?;
            Ok(Variable {
                name: v.name.clone(),
                data_type,
                initial: v
                    .initial
                    .as_deref()
                    .and_then(|i| i.trim().parse().ok())
                    .unwrap_or(0.0),
                retain: v.retain,
                comment: v.comment.clone().unwrap_or_default(),
            })
        })
        .collect()
}

/// Create or edit one ST subprogram in `Cfg/apu`. Preview unless `output` is given; the copy is
/// refused while the ST checks report an error.
/// The POU comment as the editor stores it: GBK, CRLF line ends, quoted.
fn comment_field(text: &str) -> Result<Vec<u8>> {
    let text = text.replace("\r\n", "\n");
    ensure!(
        !text.contains(['"', '{', '}', '\u{1}']),
        "comment: \" {{ }} are not allowed"
    );
    let mut field = b"\"".to_vec();
    field.extend(gbk(&text.replace('\n', "\r\n"), "comment")?);
    field.push(b'"');
    Ok(field)
}

/// Size of the network comment box (record 23 fields 10/11) the editor gives a comment:
/// longest line ≈ 12 px per CJK / 6 px per ASCII character + 25, at least 130 wide; 19 high for
/// one line, 36 for more (CALC 19 CJK → 253×19; PRG005 → 130×19; MotorA/ValveD/TPr → ×36).
fn comment_box(text: &str) -> (i64, i64) {
    let lines: Vec<&str> = text.lines().collect();
    let width = lines
        .iter()
        .map(|l| {
            l.chars()
                .map(|c| if c.is_ascii() { 6 } else { 12 })
                .sum::<i64>()
                + 25
        })
        .max()
        .unwrap_or(0)
        .max(130);
    (width, if lines.len() > 1 { 36 } else { 19 })
}

/// Set the comment of FUNCTION_BLOCK `name` in a CtrlPrjSrc.iec body: record 12 field 4 and,
/// for an FBD one, the network comment (record 23 field 7 + box size) — both, the way
/// the vendor editor saves them (MotorA/ValveD/TPr were saved that way).
fn set_pou_comment(body: &mut Vec<u8>, name: &str, text: &str) -> Result<()> {
    let field = comment_field(text)?;
    let (start, end) = function_block_range(body, name)?;
    let delta = edit_record(body, start, end, "12", |f| {
        ensure!(f.len() > 4, "record 12 is too short");
        f[4] = field.clone();
        Ok(())
    })?;
    let end = (end as isize + delta) as usize;
    if record_range(&body[..end], start, "23").is_some() {
        let (w, h) = comment_box(&text.replace("\r\n", "\n"));
        edit_record(body, start, end, "23", |f| {
            ensure!(
                f.len() == 12,
                "record 23 has {} fields, expected 12",
                f.len()
            );
            f[7] = field.clone();
            f[10] = w.to_string().into_bytes();
            f[11] = h.to_string().into_bytes();
            Ok(())
        })?;
    }
    Ok(())
}

/// Move blocks of FUNCTION_BLOCK `name` and redraw all its links (right – vertical – right like
/// the editor), each with its own vertical channel so parallel wires do not lie on each other.
fn apply_layout(body: &[u8], name: &str, layout: &BTreeMap<u32, [i32; 2]>) -> Result<Vec<u8>> {
    use super::edit::int;
    let mut segments = tokenize_iec(body)?;
    ensure!(
        render(&[], &segments) == body,
        "CtrlPrjSrc.iec does not round-trip; refusing to edit"
    );
    let pou = pou_views(&segments)?
        .into_iter()
        .find(|p| p.function_block && p.name == name)
        .with_context(|| format!("FUNCTION_BLOCK {name} not found"))?;
    let record_of = |segments: &[Segment], n: usize, sub: &[u8]| -> Option<Vec<Vec<u8>>> {
        match &segments[n] {
            Segment::Record(f) if f.len() > 1 && f[0] == b"31" && f[1] == sub => Some(f.clone()),
            _ => None,
        }
    };
    let mut seg_of = HashMap::new();
    for &n in &pou.records {
        if let Some(f) = record_of(&segments, n, b"6") {
            seg_of.insert(int(&f[6], "block index")? as u32, n);
        }
    }
    for (block, [x, y]) in layout {
        ensure!(
            *x >= 0 && *y >= 0,
            "layout: block #{block} at a negative position"
        );
        let n = *seg_of
            .get(block)
            .with_context(|| format!("layout: {name} has no block #{block}"))?;
        if let Segment::Record(f) = &mut segments[n] {
            set(f, 10, x);
            set(f, 11, y);
        }
    }
    let mut pos = HashMap::new();
    for (&block, &n) in &seg_of {
        if let Some(f) = record_of(&segments, n, b"6") {
            pos.insert(block, (int(&f[10], "block x")?, int(&f[11], "block y")?));
        }
    }
    // (segment, source pin xy, target pin xy) of every link.
    let mut links = Vec::new();
    for &n in &pou.records {
        if let Some(f) = record_of(&segments, n, b"7") {
            let src = int(&f[5], "link source")? as u32;
            let out0 = int(&f[6], "link source output")?;
            let dst = int(&f[7], "link target")? as u32;
            let pin0 = int(&f[8], "link target pin")?;
            let (sx, sy) = pos
                .get(&src)
                .copied()
                .context("link from a missing block")?;
            let (dx, dy) = pos.get(&dst).copied().context("link to a missing block")?;
            links.push((
                n,
                (sx + 41, sy + 9 + 18 * out0),
                (dx - 40, dy + 9 + 18 * pin0),
            ));
        }
    }
    // Vertical runs just right of the source column (left of a target they would cross the
    // variable names drawn beside its inputs), one 10 px channel per link leaving that column,
    // the link to the highest target row innermost.
    let mut columns: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, l) in links.iter().enumerate() {
        columns.entry(l.1 .0).or_default().push(i);
    }
    for members in columns.values_mut() {
        members.sort_by_key(|&i| (links[i].2 .1, links[i].1 .1));
        for (rank, &i) in members.iter().enumerate() {
            let (n, (sx, sy), (dx, dy)) = links[i];
            let vx = (sx + 10 + 10 * rank as i64).min(dx - 2);
            if let Segment::Record(f) = &mut segments[n] {
                f.truncate(9);
                f.push(b"5".to_vec());
                for (px, py) in [(sx, sy), (sx, sy), (vx, sy), (vx, dy), (dx, dy)] {
                    for v in [px, py, 0] {
                        f.push(v.to_string().into_bytes());
                    }
                }
                f.push(b"-1".to_vec());
            }
        }
    }
    Ok(render(&[], &segments))
}

/// `apu subprogram` with only `name` + `comment` and/or `layout`: change the comment / block
/// positions in the library and in every station holding an activated copy, nothing else
/// (compiled blocks, ArithID, instances untouched).
fn retouch_subprogram(
    source: &Path,
    name: &str,
    comment: Option<&str>,
    layout: Option<&BTreeMap<u32, [i32; 2]>>,
    saved_at: (i64, &str),
    output: Option<&Path>,
) -> Result<SubprogramReport> {
    let mut edits: Vec<ProjectEdit> = Vec::new();
    let mut targets = Vec::new();
    let mut dirs = vec![PathBuf::from("Cfg")];
    let mut stations: Vec<PathBuf> = std::fs::read_dir(source)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name())
        .filter(|n| n.to_string_lossy().starts_with("Data"))
        .map(PathBuf::from)
        .filter(|d| source.join(d).join("apu").join("CtrlPrjSrc.iec").is_file())
        .collect();
    stations.sort();
    dirs.extend(stations);
    let mut found = None;
    for dir in &dirs {
        let rel = dir.join("apu");
        let path = source.join(&rel).join("CtrlPrjSrc.iec");
        let file = read_hashed(&path)?;
        let plain = decode_project_file(&file)?;
        let document =
            parse_document(&plain).with_context(|| format!("{} does not parse", rel.display()))?;
        let Some(pou) = document
            .pous
            .iter()
            .find(|p| p.kind == ApuPouKind::FunctionBlock && p.name.eq_ignore_ascii_case(name))
        else {
            ensure!(
                dir != Path::new("Cfg"),
                "no subprogram {name:?} in the library"
            );
            continue;
        };
        let real = pou.name.clone();
        if found.is_none() {
            found = Some((real.clone(), pou.number, pou.language.clone()));
        }
        let mut body = plain[IEC_HEADER..].to_vec();
        if let Some(comment) = comment {
            set_pou_comment(&mut body, &real, comment)?;
        }
        if let Some(layout) = layout {
            body = apply_layout(&body, &real, layout)?;
        }
        touch_configuration(&mut body, None, saved_at)?;
        let mut new_plain = plain[..IEC_HEADER].to_vec();
        new_plain.extend(body);
        let check = parse_document(&new_plain).context("edited CtrlPrjSrc.iec does not parse")?;
        let after = check
            .pous
            .iter()
            .find(|p| p.name == real)
            .context("subprogram missing after the edit")?;
        let comment_ok = comment
            .is_none_or(|c| after.description.replace("\r\n", "\n") == c.replace("\r\n", "\n"));
        let layout_ok = layout.is_none_or(|l| {
            l.iter().all(|(b, [x, y])| {
                after
                    .blocks
                    .iter()
                    .any(|k| k.index == *b && k.x == *x && k.y == *y)
            })
        });
        ensure!(
            comment_ok
                && layout_ok
                && after.blocks.len() == pou.blocks.len()
                && after.links.len() == pou.links.len(),
            "{}: the edit does not read back as written",
            rel.display()
        );
        let encoded = reencode_project_file_resized(&file, &new_plain)?;
        let old_hash = std::fs::read(source.join(&rel).join("CtrlPrjSrc.iec.hash"))?;
        edits.push((rel.join("CtrlPrjSrc.iec"), file, encoded.clone()));
        edits.push((
            rel.join("CtrlPrjSrc.iec.hash"),
            old_hash,
            crc32::ieee(&encoded).to_le_bytes().to_vec(),
        ));
        targets.push(rel.display().to_string());
    }
    let (name, number, language) = found.context("subprogram not found")?;
    let mut report = SubprogramReport {
        source: source.to_path_buf(),
        library: targets.join(", "),
        output: None,
        name,
        created: false,
        number,
        inputs: Vec::new(),
        outputs: Vec::new(),
        temps: Vec::new(),
        source_lines: 0,
        language: if language.as_deref() == Some("FBD") { "FBD" } else { "ST" },
        blocks: Vec::new(),
        links: 0,
        dropped_compiled_blocks: 0,
        findings: Vec::new(),
        written_files: edits
            .iter()
            .map(|e| e.0.to_string_lossy().into_owned())
            .collect(),
        next_steps: "comment / layout only: no re-activation or re-insertion needed; open the copy in the editor to look at it",
        comment_only: true,
        comment: comment.map(|c| c.replace("\r\n", "\n")),
    };
    if let Some(output) = output {
        let source_manifest = manifest(source)?;
        report.output = Some(publish_copy(source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

pub fn edit_subprogram(
    source: &Path,
    spec: &SubprogramSpec,
    system_dir: Option<&Path>,
    saved_at: (i64, &str),
    output: Option<&Path>,
) -> Result<SubprogramReport> {
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    if (spec.comment.is_some() || spec.layout.is_some())
        && spec.create.is_none()
        && spec.inputs.is_none()
        && spec.outputs.is_none()
        && spec.temps.is_none()
        && spec.source.is_none()
        && spec.blocks.is_empty()
    {
        return retouch_subprogram(
            &source,
            &spec.name,
            spec.comment.as_deref(),
            spec.layout.as_ref(),
            saved_at,
            output,
        );
    }
    ensure!(
        spec.layout.is_none(),
        "\"layout\" moves blocks of an existing subprogram and goes alone (with \"comment\" at most); for a new FBD subprogram give the positions in \"blocks\""
    );
    let library = "Cfg";
    let apu = source.join(library).join("apu");
    let iec_file = read_hashed(&apu.join("CtrlPrjSrc.iec"))?;
    let plain = decode_project_file(&iec_file)?;
    ensure!(plain.len() > IEC_HEADER, "CtrlPrjSrc.iec is truncated");
    let document = parse_document(&plain).context("Cfg/apu/CtrlPrjSrc.iec does not parse")?;
    check_name(&spec.name, "subprogram name")?;

    let existing = document
        .pous
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(&spec.name));
    let created = match (&spec.create, existing) {
        (Some(language), None) => {
            ensure!(
                language.eq_ignore_ascii_case("ST") || language.eq_ignore_ascii_case("FBD"),
                "\"create\" takes \"ST\" or \"FBD\", not {language:?}"
            );
            true
        }
        (Some(_), Some(pou)) => bail!("{} already exists in the subprogram library", pou.name),
        (None, None) => bail!(
            "no subprogram {:?} in the library (add \"create\": \"ST\" or \"FBD\" to create it); have: {}",
            spec.name,
            document
                .pous
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        (None, Some(pou)) => {
            ensure!(
                pou.kind == ApuPouKind::FunctionBlock && pou_language(pou.header_id) == Some("ST"),
                "{} is not an ST subprogram; an existing FBD subprogram is edited in the editor (snet only creates new ones)",
                pou.name
            );
            false
        }
    };
    let name = existing.map_or_else(|| spec.name.clone(), |p| p.name.clone());
    let declared = |kind: &str| existing.and_then(|p| p.variables.iter().find(|s| s.kind == kind));
    let inputs = match &spec.inputs {
        Some(list) => to_variables(list)?,
        None => from_declared(declared("VAR_INPUT"))?,
    };
    let outputs = match &spec.outputs {
        Some(list) => to_variables(list)?,
        None => from_declared(declared("VAR_OUTPUT"))?,
    };
    let temps = match &spec.temps {
        Some(list) => to_variables(list)?,
        None => from_declared(declared("VAR_TEMP"))?,
    };
    let mut seen = HashSet::new();
    for v in inputs.iter().chain(&outputs).chain(&temps) {
        ensure!(
            seen.insert(v.name.to_ascii_uppercase()),
            "variable {} is declared twice",
            v.name
        );
        ensure!(
            !v.name.eq_ignore_ascii_case(&name),
            "variable {} has the subprogram's name",
            v.name
        );
    }
    let st = match &spec.source {
        Some(text) => text.replace("\r\n", "\n"),
        None => existing
            .and_then(|p| p.st_source.clone())
            .unwrap_or_default(),
    };
    let fbd = created
        && spec
            .create
            .as_deref()
            .is_some_and(|l| l.eq_ignore_ascii_case("FBD"));
    ensure!(
        fbd || spec.blocks.is_empty(),
        "\"blocks\" are for a new FBD subprogram (\"create\": \"FBD\")"
    );
    ensure!(
        !fbd || spec.source.is_none(),
        "an FBD subprogram has no ST \"source\"; give its \"blocks\""
    );
    let names = |vars: &[Variable]| vars.iter().map(|v| v.name.clone()).collect::<Vec<_>>();
    let mut findings = if fbd {
        Vec::new()
    } else {
        check_st(&st, &names(&inputs), &names(&outputs), &names(&temps))
    };
    let fbd_inside = if fbd {
        Some(fbd_body(
            &source,
            &plain,
            system_dir,
            &spec.blocks,
            (&inputs, &temps, &outputs),
            &mut findings,
        )?)
    } else {
        None
    };
    if outputs.is_empty() {
        findings.push(StFinding {
            level: "error",
            message: "no VAR_OUTPUT: the editor cannot call it (子程序没有输出，不能被调用)".into(),
        });
    }

    // Splice the new POU text into the body (bytes after the 32-byte header).
    let mut body = plain[IEC_HEADER..].to_vec();
    let highest = document.pous.iter().map(|p| p.number).max().unwrap_or(0);
    let (number, dropped) = if created {
        // Numbers are never reused: also stay above record 6 field 3 (the highest one handed out).
        let number = highest.max(configured_highest(&body)?) + 1;
        let text = match &fbd_inside {
            Some(inside) => fbd_pou_text(&name, number, inside, &inputs, &temps, &outputs),
            None => pou_text(
                &name,
                &new_header(number),
                &new_attributes(),
                &inputs,
                &temps,
                &outputs,
                &st,
            ),
        };
        // After the last END_FUNCTION_BLOCK / END_PROGRAM (the library holds only blocks).
        let marker = b"\r\nEND_FUNCTION_BLOCK";
        let at = body
            .windows(marker.len())
            .rposition(|w| w == marker)
            .map(|p| p + marker.len())
            .context("the library has no FUNCTION_BLOCK to append after")?;
        let mut insert = b"\r\n".to_vec();
        insert.extend(gbk(&text, "the new subprogram")?);
        body.splice(at..at, insert);
        touch_configuration(&mut body, Some(number), saved_at)?;
        (number, 0)
    } else {
        let pou = existing.expect("checked");
        let head = format!("FUNCTION_BLOCK {name} \r\n");
        let start = body
            .windows(head.len() + 2)
            .position(|w| w == [b"\r\n".as_slice(), head.as_bytes()].concat())
            .map(|p| p + 2)
            .with_context(|| format!("FUNCTION_BLOCK {name} not found as text"))?;
        let marker = b"\r\nEND_FUNCTION_BLOCK";
        let end = start
            + body[start..]
                .windows(marker.len())
                .position(|w| w == marker)
                .context("END_FUNCTION_BLOCK not found")?
            + marker.len();
        let (h0, h1) = record_range(&body[..end], start, "11").context("record 11 missing")?;
        let (a0, a1) = record_range(&body[..end], start, "12").context("record 12 missing")?;
        let header = String::from_utf8(body[h0..h1].to_vec()).context("record 11 not ASCII")?;
        let attributes = uncompiled_attributes(&encoding_rs::GBK.decode(&body[a0..a1]).0)?;
        let text = pou_text(&name, &header, &attributes, &inputs, &temps, &outputs, &st);
        body.splice(start..end, gbk(&text, "the subprogram")?);
        touch_configuration(&mut body, None, saved_at)?;
        (pou.number, pou.blocks.len())
    };
    if let Some(comment) = &spec.comment {
        set_pou_comment(&mut body, &name, comment)?;
    }
    let mut new_plain = plain[..IEC_HEADER].to_vec();
    new_plain.extend(body);
    let check = parse_document(&new_plain).context("edited CtrlPrjSrc.iec does not parse")?;
    let parsed = check
        .pous
        .iter()
        .find(|p| p.name == name)
        .context("the edited subprogram is missing after the edit")?;
    match &fbd_inside {
        Some(inside) => ensure!(
            parsed.language.as_deref() == Some("FBD")
                && parsed.st_source.is_none()
                && parsed.blocks.len() == inside.blocks.len()
                && parsed.links.len() == inside.links,
            "the new FBD subprogram does not read back as written"
        ),
        None => ensure!(
            parsed.st_source.as_deref() == Some(st.as_str())
                && parsed.language.as_deref() == Some("ST")
                && parsed.blocks.is_empty(),
            "the edited subprogram does not read back as written"
        ),
    }

    let encoded = reencode_project_file_resized(&iec_file, &new_plain)?;
    let rel = PathBuf::from(library).join("apu");
    let old_hash = std::fs::read(apu.join("CtrlPrjSrc.iec.hash"))?;
    let edits: Vec<ProjectEdit> = vec![
        (
            rel.join("CtrlPrjSrc.iec"),
            iec_file.clone(),
            encoded.clone(),
        ),
        (
            rel.join("CtrlPrjSrc.iec.hash"),
            old_hash,
            crc32::ieee(&encoded).to_le_bytes().to_vec(),
        ),
    ];
    let mut report = SubprogramReport {
        source: source.clone(),
        library: format!("{library}/apu"),
        output: None,
        name,
        created,
        number,
        inputs,
        outputs,
        temps,
        source_lines: st.lines().count(),
        language: if fbd_inside.is_some() { "FBD" } else { "ST" },
        links: fbd_inside.as_ref().map_or(0, |b| b.links),
        blocks: fbd_inside.map(|b| b.blocks).unwrap_or_default(),
        dropped_compiled_blocks: dropped,
        comment_only: false,
        comment: spec.comment.as_ref().map(|c| c.replace("\r\n", "\n")),
        findings,
        written_files: edits
            .iter()
            .map(|e| e.0.to_string_lossy().into_owned())
            .collect(),
        next_steps: if fbd {
            "activate it with `snet apu activate` (an FBD subprogram needs no library compile: the editor's compile changed nothing in its source), insert instances with `apu add-blocks`, wire them with `apu edit`, then open the copy in the editor and compile (F9)"
        } else {
            "open the copy, 工程管理器 → 全局模块 → 工程子程序管理器: compile the subprogram; then in each station's 算法管理器 activate (激活子程序) or update it, compile (F9), and only then insert/download"
        },
    };
    if let Some(output) = output {
        let errors: Vec<&str> = report
            .findings
            .iter()
            .filter(|f| f.level == "error")
            .map(|f| f.message.as_str())
            .collect();
        ensure!(
            errors.is_empty(),
            "not written — fix these first:\n  {}",
            errors.join("\n  ")
        );
        let source_manifest = manifest(&source)?;
        report.output = Some(publish_copy(&source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------
// Activation (算法管理器 → 子程序 → 激活子程序)
// ---------------------------------------------------------------------------------------
//
// What the editor saves when a compiled library subprogram is activated in a station
// (CS01 01, 2026-11-15, LPF; snapshots s0 → s1 of the `apu` folders):
//
// * `DataNN/apu/CtrlPrjSrc.iec` — the library definition copied byte for byte, inserted before
//   the first `PROGRAM` (after the last `END_FUNCTION_BLOCK\r\n`), except: record 11 field 2 =
//   a new station POU number (record 6 field 3 + 1, never reused: LPF was 4 in the library, 19
//   in an earlier activation, 20 now); record 12's last three fields = library number, new arith
//   id, new arith id (`4|2688|2688`; the station's MotorA/ValveD/TPr carry `0|1|1`, `1|2|2`,
//   `3|972|972`); record 15 = the four header values and every `(block, a, b)` slot set to the
//   new arith id. Record 6: field 2 (arith ids) + 1, field 3 = the new number, field 12
//   (entries) + 1, fields 6/7 = save time.
// * `DataNN/apu/ArithID.def` — only the header counters: `+0x18` ids + 1, `+0x1C` entries + 1
//   (the editor also re-sorts its lists, which carries no meaning). Run units come with the
//   first instance (`apu add-blocks`).
// * `structctl.db` / `eng0000*.prj*` — compiler output, regenerated by F9.

/// Fields of one `{…}` record as raw bytes (`\x01`-separated; GBK-safe, see [`record_range`]).
fn record_fields(record: &[u8]) -> Result<Vec<Vec<u8>>> {
    ensure!(
        record.first() == Some(&b'{') && record.last() == Some(&b'}'),
        "not a {{…}} record"
    );
    Ok(record[1..record.len() - 1]
        .split(|b| *b == 1)
        .map(<[u8]>::to_vec)
        .collect())
}

fn join_record(fields: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"{".to_vec();
    out.extend(fields.join(&1u8));
    out.push(b'}');
    out
}

fn field_int(fields: &[Vec<u8>], at: usize, what: &str) -> Result<i64> {
    std::str::from_utf8(fields.get(at).with_context(|| format!("{what}: missing"))?)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .with_context(|| format!("{what}: not a number"))
}

/// Byte range `[start, end)` of `FUNCTION_BLOCK <name> … END_FUNCTION_BLOCK` in a body.
fn function_block_range(body: &[u8], name: &str) -> Result<(usize, usize)> {
    let head = format!("\r\nFUNCTION_BLOCK {name} \r\n");
    let start = body
        .windows(head.len())
        .position(|w| w == head.as_bytes())
        .map(|p| p + 2)
        .with_context(|| format!("FUNCTION_BLOCK {name} not found"))?;
    let marker = b"\r\nEND_FUNCTION_BLOCK";
    let end = start
        + body[start..]
            .windows(marker.len())
            .position(|w| w == marker)
            .context("END_FUNCTION_BLOCK not found")?
        + marker.len();
    Ok((start, end))
}

/// Replace record `tag` inside `body[from..to]`; returns the length change.
fn edit_record(
    body: &mut Vec<u8>,
    from: usize,
    to: usize,
    tag: &str,
    edit: impl FnOnce(&mut Vec<Vec<u8>>) -> Result<()>,
) -> Result<isize> {
    let (s, e) =
        record_range(&body[..to], from, tag).with_context(|| format!("record {tag} not found"))?;
    let mut fields = record_fields(&body[s..e])?;
    edit(&mut fields)?;
    let new = join_record(&fields);
    let delta = new.len() as isize - (e - s) as isize;
    body.splice(s..e, new);
    Ok(delta)
}

#[derive(Debug, Serialize)]
pub struct ActivateReport {
    pub source: PathBuf,
    pub data_directory: String,
    pub output: Option<PathBuf>,
    pub name: String,
    pub language: Option<String>,
    /// Number in the library (`Cfg/apu`) and the new number in the station.
    pub library_number: u32,
    pub number: u32,
    pub arith_id: u32,
    pub blocks: usize,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub warnings: Vec<String>,
    pub written_files: Vec<String>,
    pub next_steps: &'static str,
}

/// Activate (激活子程序) a compiled library subprogram in station `data_directory`. Preview unless
/// `output` is given.
pub fn activate_subprogram(
    source: &Path,
    data_directory: &str,
    name: &str,
    saved_at: (i64, &str),
    output: Option<&Path>,
) -> Result<ActivateReport> {
    ensure!(
        data_directory
            .strip_prefix("Data")
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())),
        "expected DataNN directory"
    );
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    // The library definition.
    let lib_plain = decode_project_file(&read_hashed(
        &source.join("Cfg").join("apu").join("CtrlPrjSrc.iec"),
    )?)?;
    let library = parse_document(&lib_plain).context("Cfg/apu/CtrlPrjSrc.iec does not parse")?;
    let lib_pou = library
        .pous
        .iter()
        .find(|p| p.kind == ApuPouKind::FunctionBlock && p.name.eq_ignore_ascii_case(name))
        .with_context(|| {
            format!(
                "no subprogram {name:?} in the library (Cfg/apu); have: {}",
                library
                    .pous
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    let name = lib_pou.name.clone();
    ensure!(
        !lib_pou.blocks.is_empty(),
        "{name} has no blocks in the library: an ST subprogram must be compiled in 工程子程序管理器 first (the station gets the compiled blocks); an FBD one needs blocks drawn"
    );
    let mut warnings = Vec::new();
    // Verified against editor saves for an ST (LPF) and an FBD (FBT) subprogram, 2026-11-15.
    if !matches!(lib_pou.language.as_deref(), Some("ST") | Some("FBD")) {
        warnings.push(format!(
            "{name} is neither ST nor FBD; activation was verified against the editor for ST (LPF) and FBD (FBT) only"
        ));
    }
    let (ls, le) = function_block_range(&lib_plain[IEC_HEADER..], &name)?;
    let mut pou_bytes = lib_plain[IEC_HEADER + ls..IEC_HEADER + le].to_vec();

    // The station.
    let apu = source.join(data_directory).join("apu");
    let iec_file = read_hashed(&apu.join("CtrlPrjSrc.iec"))?;
    let arith_file = read_hashed(&apu.join("ArithID.def"))?;
    let plain = decode_project_file(&iec_file)?;
    let station = parse_document(&plain).context("station CtrlPrjSrc.iec does not parse")?;
    ensure!(
        !station
            .pous
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&name)),
        "{name} is already active in {data_directory}"
    );
    let mut body = plain[IEC_HEADER..].to_vec();
    let (r6s, r6e) = record_range(&body, 0, "6").context("no record 6")?;
    let r6 = record_fields(&body[r6s..r6e])?;
    let arith_ids = field_int(&r6, 2, "record 6 arith ids")? as u32;
    let highest = (field_int(&r6, 3, "record 6 highest POU number")? as u32)
        .max(station.pous.iter().map(|p| p.number).max().unwrap_or(0));
    let number = highest + 1;
    let arith_id = arith_ids + 1;
    ensure!(
        arith_file.len() >= 0x40
            && u32::from_le_bytes(arith_file[0x18..0x1C].try_into()?) == arith_ids,
        "ArithID.def id count disagrees with record 6"
    );

    // Records 11 / 12 / 15 of the copied definition.
    let a = arith_id.to_string().into_bytes();
    let end = pou_bytes.len();
    let mut d = edit_record(&mut pou_bytes, 0, end, "11", |f| {
        ensure!(f.len() > 2, "short record 11");
        f[2] = number.to_string().into_bytes();
        Ok(())
    })?;
    let end = (end as isize + d) as usize;
    d = edit_record(&mut pou_bytes, 0, end, "12", |f| {
        ensure!(f.len() >= 16, "short record 12");
        let n = f.len();
        f[n - 3] = lib_pou.number.to_string().into_bytes();
        f[n - 2] = a.clone();
        f[n - 1] = a.clone();
        Ok(())
    })?;
    let end = (end as isize + d) as usize;
    edit_record(&mut pou_bytes, 0, end, "15", |f| {
        let count = field_int(f, 1, "record 15 count")? as usize;
        ensure!(
            f.len() == 10 + 3 * count && count == lib_pou.blocks.len(),
            "record 15 does not list every compiled block"
        );
        for v in &mut f[2..6] {
            *v = a.clone();
        }
        for k in 0..count {
            f[10 + 3 * k + 1] = a.clone();
            f[10 + 3 * k + 2] = a.clone();
        }
        Ok(())
    })?;

    // Insert before the first PROGRAM (or at the end), followed by CRLF.
    let program = b"\r\nPROGRAM ";
    let at = body
        .windows(program.len())
        .position(|w| w == program)
        .map(|p| p + 2)
        .unwrap_or(body.len());
    let mut insert = pou_bytes;
    insert.extend_from_slice(b"\r\n");
    body.splice(at..at, insert);
    edit_record(&mut body, 0, at, "6", |f| {
        ensure!(f.len() > 12, "short record 6");
        let entries = field_int(f, 12, "record 6 entries")?;
        f[2] = a.clone();
        f[3] = number.to_string().into_bytes();
        f[6] = saved_at.0.to_string().into_bytes();
        f[7] = format!("\"{}\"", saved_at.1).into_bytes();
        f[12] = (entries + 1).to_string().into_bytes();
        Ok(())
    })?;
    let mut new_plain = plain[..IEC_HEADER].to_vec();
    new_plain.extend(body);

    let mut new_arith = arith_file.clone();
    let entries = u32::from_le_bytes(new_arith[0x1C..0x20].try_into()?);
    new_arith[0x18..0x1C].copy_from_slice(&arith_id.to_le_bytes());
    new_arith[0x1C..0x20].copy_from_slice(&(entries + 1).to_le_bytes());

    // Read back.
    let check = parse_document(&new_plain).context("activated CtrlPrjSrc.iec does not parse")?;
    let active = check
        .pous
        .iter()
        .find(|p| p.name == name)
        .context("the subprogram is missing after activation")?;
    ensure!(
        active.number == number
            && active.blocks.len() == lib_pou.blocks.len()
            && active.execution_order == lib_pou.execution_order
            && active.st_source == lib_pou.st_source
            && check.pous.len() == station.pous.len() + 1,
        "the activated subprogram does not read back as the library one"
    );
    let configuration = check.configuration.as_ref().context("no configuration")?;
    ensure!(
        configuration.arith_id_count == arith_id && configuration.arith_entry_count == entries + 1,
        "record 6 counters disagree with ArithID.def after activation"
    );

    let edits = super::edit::apu_file_edits(
        &apu,
        data_directory,
        &iec_file,
        &new_plain,
        &arith_file,
        &new_arith,
    )?;
    let names = |kind: &str| -> Vec<String> {
        lib_pou
            .variables
            .iter()
            .find(|s| s.kind == kind)
            .map(|s| s.variables.iter().map(|v| v.name.clone()).collect())
            .unwrap_or_default()
    };
    let mut report = ActivateReport {
        source: source.clone(),
        data_directory: data_directory.into(),
        output: None,
        name,
        language: lib_pou.language.clone(),
        library_number: lib_pou.number,
        number,
        arith_id,
        blocks: lib_pou.blocks.len(),
        inputs: names("VAR_INPUT"),
        outputs: names("VAR_OUTPUT"),
        warnings,
        written_files: edits
            .iter()
            .map(|e| e.0.to_string_lossy().into_owned())
            .collect(),
        next_steps: "insert an instance with `apu add-blocks` (\"type\": the subprogram name), link it with `apu edit`, then open the copy in the algorithm editor and compile (F9)",
    };
    if let Some(output) = output {
        let source_manifest = manifest(&source)?;
        report.output = Some(publish_copy(&source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn errors(source: &str) -> Vec<String> {
        check_st(
            source,
            &names(&["INPUT", "A"]),
            &names(&["Y"]),
            &names(&["AK", "INIT", "YM"]),
        )
        .into_iter()
        .filter(|f| f.level == "error")
        .map(|f| f.message)
        .collect()
    }

    #[test]
    fn the_final_lpf_passes() {
        let lpf = "(* LPF *)\nAK := A;\nIF AK > 1.0 THEN\n    AK := 1.0;\nEND_IF;\nIF AK < 0.0 THEN\n    AK := 0.0;\nEND_IF;\nIF INIT = 0 THEN\n    YM := INPUT;\n    INIT := 1;\nELSE\n    YM := AK * INPUT + (1.0 - AK) * YM;\nEND_IF;\nY := YM;";
        assert!(errors(lpf).is_empty(), "{:?}", errors(lpf));
    }

    #[test]
    fn the_mistakes_met_on_the_way_are_caught() {
        // Reading the output (输出变量不可读).
        assert!(errors("Y := AK * INPUT + (1.0 - AK) * Y;")
            .iter()
            .any(|e| e.contains("输出变量不可读")));
        // A name that is not declared (X after the input was renamed INPUT).
        assert!(errors("Y := X;")
            .iter()
            .any(|e| e.contains("X is not declared")));
        // A missing END_IF.
        assert!(errors(
            "IF AK > 1.0 THEN\nAK := 1.0;\nIF AK < 0.0 THEN\nAK := 0.0;\nEND_IF;\nY := AK;"
        )
        .iter()
        .any(|e| e.contains("END_IF")));
        // Writing an input.
        assert!(errors("INPUT := 1; Y := 0;")
            .iter()
            .any(|e| e.contains("输入变量不可写")));
        // Reserved name.
        assert!(check_name("IN", "variable").is_err());
        assert!(check_name("INPUT", "variable").is_ok());
    }

    #[test]
    fn a_branch_mixing_a_nested_if_with_statements_is_refused() {
        // THALM's first version: the editor reported this twice (once per counter block).
        let mixed = "IF A > 0.5 THEN\n    AK := AK + 1.0;\n    IF AK > INPUT THEN\n        AK := INPUT;\n    END_IF;\nELSE\n    AK := 0.0;\nEND_IF;\nY := AK;";
        let found = errors(mixed);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("line 1:") && found[0].contains("嵌套的内层IF"));
        // Only IFs inside a branch (THALM's ENA / INC part, compiled fine), and plain
        // statements mixed with IFs at the top level (LPF), are both accepted.
        let only_ifs = "IF A > 0.5 THEN\n    IF INPUT > 1.0 THEN\n        AK := 1.0;\n    END_IF;\n    IF INPUT < 0.0 THEN\n        AK := 0.0;\n    END_IF;\nELSE\n    AK := 2.0;\nEND_IF;\nY := AK;";
        assert!(errors(only_ifs).is_empty(), "{:?}", errors(only_ifs));
        // The same rule inside a CASE branch; the next label starts a clean branch.
        let case = "CASE INIT OF\n1: AK := 1.0;\n   IF A > 0.0 THEN\n      AK := 2.0;\n   END_IF;\n2: AK := 3.0;\nEND_CASE;\nY := AK;";
        let found = errors(case);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("line 2:"), "{found:?}");
    }

    #[test]
    fn comments_record_points_and_calls_are_not_variables() {
        assert!(errors("(* X is not real *)\nY := ABS(INPUT) + TAG0205.AV;").is_empty());
    }

    #[test]
    fn variable_lines_match_the_editor() {
        let v = |name: &str, t, initial, retain| Variable {
            name: name.into(),
            data_type: t,
            initial,
            retain,
            comment: String::new(),
        };
        assert_eq!(
            variable_line(&v("A", VarType::Real, 0.0476, false)),
            "A AT %1: REAL := 0.0476;(**)"
        );
        assert_eq!(
            variable_line(&v("INIT", VarType::Int, 0.0, false)),
            "INIT AT %1: INT := 0;(**)"
        );
        assert_eq!(
            variable_line(&v("TE", VarType::Bool, 0.0, true)),
            "TE AT %1: BOOL RETAIN := 0;(**)"
        );
    }

    #[test]
    fn a_new_subprogram_reads_back() {
        let text = pou_text(
            "LPF",
            &new_header(4),
            &new_attributes(),
            &[Variable {
                name: "INPUT".into(),
                data_type: VarType::Real,
                initial: 0.0,
                retain: false,
                comment: String::new(),
            }],
            &[],
            &[Variable {
                name: "Y".into(),
                data_type: VarType::Real,
                initial: 0.0,
                retain: false,
                comment: String::new(),
            }],
            "Y := INPUT;",
        );
        // Same skeleton as the editor's save of LPF before compiling (CS01, 2026-11-15).
        assert!(text.starts_with("FUNCTION_BLOCK LPF \r\n{11\u{1}2097160\u{1}4\u{1}0\u{1}0\u{1}1.0000\u{1}10\u{1}-1\u{1}-1\u{1}0\u{1}0\u{1}0}{12\u{1}0\u{1}0\u{1}\"\"\u{1}\"\"\u{1}0\u{1}0\u{1}0\u{1}0\u{1}\"\"\u{1}-1\u{1}0\u{1}\"FFFFFFFFFFFFFFFF\"\u{1}-1\u{1}0\u{1}-1}{15\u{1}0\u{1}1\u{1}1\u{1}1\u{1}1\u{1}-1\u{1}-1\u{1}-1\u{1}-1}{16\u{1}-1\u{1}-1\u{1}-1\u{1}0}\r\nVAR_INPUT\r\nINPUT AT %1: REAL := 0.0000;(**)\r\nEND_VAR\r\n\r\nVAR_TEMP\r\nEND_VAR\r\n\r\nVAR_OUTPUT\r\nY AT %1: REAL := 0.0000;(**)\r\nEND_VAR\r\n{20\u{1}0\u{1}0\u{1}\"Y := INPUT;\"}\r\nEND_FUNCTION_BLOCK"));
    }

    #[test]
    fn a_comment_goes_to_record_12_and_the_fbd_network_comment() {
        // Box sizes the editor saved: CALC (19 CJK, one line) 253×19, PRG005 130×19.
        assert_eq!(
            comment_box("甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申"),
            (253, 19)
        );
        assert_eq!(comment_box("01甲乙丙丁戊A"), (130, 19));
        assert_eq!(comment_box("a\nb").1, 36);
        let var = |name: &str| Variable {
            name: name.into(),
            data_type: VarType::Real,
            initial: 0.0,
            retain: false,
            comment: String::new(),
        };
        let empty = FbdBody {
            records: String::new(),
            blocks: Vec::new(),
            links: 0,
        };
        let fbd = fbd_pou_text("FBT", 5, &empty, &[var("X")], &[], &[var("Q")]);
        let mut body = format!("\r\n{fbd}\r\n").into_bytes();
        set_pou_comment(&mut body, "FBT", "阈值报警\nX 输入").unwrap();
        let text = encoding_rs::GBK.decode(&body).0.into_owned();
        assert!(text.contains("{12\u{1}0\u{1}0\u{1}\"\"\u{1}\"阈值报警\r\nX 输入\"\u{1}"));
        assert!(text.contains("\u{1}\"阈值报警\r\nX 输入\"\u{1}15\u{1}11\u{1}130\u{1}36}"));
        assert!(set_pou_comment(&mut body, "FBT", "bad \" quote").is_err());
    }

    #[test]
    fn an_fbd_subprogram_matches_the_editors_fbt() {
        let var = |name: &str, data_type, initial| Variable {
            name: name.into(),
            data_type,
            initial,
            retain: false,
            comment: String::new(),
        };
        let inputs = [
            var("X", VarType::Real, 0.0),
            var("LOT", VarType::Real, 0.0),
            var("N", VarType::Real, 20.0),
            var("ENA", VarType::Bool, 1.0),
        ];
        let outputs = [var("Q", VarType::Bool, 0.0)];
        // FBT right after its variables were declared (no blocks yet), saved by the editor.
        let empty = FbdBody {
            records: String::new(),
            blocks: Vec::new(),
            links: 0,
        };
        assert_eq!(
            fbd_pou_text("FBT", 5, &empty, &inputs, &[], &outputs),
            "FUNCTION_BLOCK FBT \r\n{11\u{1}2097153\u{1}5\u{1}0\u{1}0\u{1}1.0000\u{1}10\u{1}-1\u{1}-1\u{1}0\u{1}0\u{1}0}{12\u{1}0\u{1}0\u{1}\"\"\u{1}\"\"\u{1}0\u{1}0\u{1}0\u{1}0\u{1}\"\"\u{1}-1\u{1}0\u{1}\"FFFFFFFFFFFFFFFF\"\u{1}-1\u{1}0\u{1}0}{23\u{1}0\u{1}\"\"\u{1}15\u{1}5\u{1}0\u{1}0\u{1}\"\"\u{1}15\u{1}11\u{1}130\u{1}18}(*FBD_Network的序号、Label、注释*)\r\n{15\u{1}0\u{1}1\u{1}1\u{1}1\u{1}1\u{1}-1\u{1}-1\u{1}-1\u{1}-1}\r\nVAR_INPUT\r\nX AT %1: REAL := 0.0000;(**)\r\nLOT AT %1: REAL := 0.0000;(**)\r\nN AT %1: REAL := 20.0000;(**)\r\nENA AT %1: BOOL := 1;(**)\r\nEND_VAR\r\n\r\nVAR_TEMP\r\nEND_VAR\r\n\r\nVAR_OUTPUT\r\nQ AT %1: BOOL := 0;(**)\r\nEND_VAR\r\n\r\nVAR\r\nEND_VAR\r\n\r\nEND_FUNCTION_BLOCK"
        );
        // With three blocks: record 12 counts them, record 15 lists them newest first.
        let block = |index| FbdBlock {
            id: format!("b{index}"),
            index,
            type_name: String::new(),
            x: 0,
            y: 0,
            template: String::new(),
        };
        let three = FbdBody {
            records: "{31}\r\n".into(),
            blocks: vec![block(1), block(2), block(3)],
            links: 0,
        };
        let text = fbd_pou_text("FBT", 5, &three, &inputs, &[], &outputs);
        assert!(text.contains("{12\u{1}3\u{1}0\u{1}"));
        assert!(text.contains("注释*)\r\n{31}\r\n{15\u{1}3\u{1}1\u{1}1\u{1}1\u{1}1\u{1}-1\u{1}-1\u{1}-1\u{1}-1\u{1}3\u{1}1\u{1}1\u{1}2\u{1}1\u{1}1\u{1}1\u{1}1\u{1}1}\r\nVAR_INPUT"));
    }
}
