//! Parser for `DataNN/apu/CtrlPrjSrc.iec`, the UWin algorithm-manager source.
//!
//! The file is a UWin BlackBox container on disk. After decoding it is GBK text
//! with a 32-byte format header (`4.1.20220317`) followed by a keyword skeleton
//! (`CONFIGURATION`, `FUNCTION_BLOCK`, `PROGRAM`, `VAR_*`) and flat records of
//! the form `{type|field|field}` separated by `0x01`.
//!
//! Only record types that have been confirmed against real projects are
//! interpreted; anything else is counted and preserved as unknown so a newer
//! project format degrades to "not understood" instead of failing or guessing.
//!
//! Confirmed record layouts (CS02 2026-10-31 and CS01
//! 2026-05-23, both parsed field-by-field):
//!
//! ```text
//! 6   configuration: base cycle, ArithID counts, save time, project ID hi/lo
//! 7    configuration option: (code, "")
//! 11  POU header: header id (0x10001 program / 0x200001 function block),
//!                 POU number, version string, cycle multiplier
//! 12  POU attributes: attribute id, description, opaque tail
//! 23  POU comment block: description repeated with layout fields
//! 15  per-block variable slots: count + 4 identical base fields, then
//!                 count × (block index, a, b)
//! 31  subtype 6: FBD algorithm block (see `parse_block`)
//! 31  subtype 7: FBD link (source block, target block, target pin, polyline)
//! 34  canvas label: (3, x, y, width, height, id, text, -1)
//! ```
//!
//! Block record geometry is exact for all 235 blocks in CS02:
//! `field_count = 22 + 7 × inputs + 5 × outputs`, because the trailer is always
//! `-1|0|0`. A mismatch is reported with the offending block index rather than
//! silently mis-splitting pins.

use encoding_rs::GBK;
use serde::Serialize;
use snet_protocol::{Error, Result};
use std::{borrow::Cow, collections::BTreeMap, fmt};

/// Plaintext header length: ASCII format version padded with NULs.
const HEADER_LEN: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApuPouKind {
    Program,
    FunctionBlock,
}

impl fmt::Display for ApuPouKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Program => f.write_str("program"),
            Self::FunctionBlock => f.write_str("function_block"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApuPinDirection {
    Input,
    Output,
}

/// How a pin is attached.
///
/// Codes 1/2/3/4/6 and the output-only 5 were observed in both sample
/// projects; the mapping below follows the values themselves, not the vendor
/// editor:
///
/// * `1` — constant written in the pin record;
/// * `2` — record point / global variable (can be a full InfoID such as
///   `0x01400085`, the class-5 space used for record-point property InfoIDs);
/// * `3` and output `0` — unconnected;
/// * `4`, `5`, `6` — variable local to the enclosing POU; the code names the variable
///   area and the reference indexes into it ([`ApuPou::local_variable`]):
///   `4` = `VAR_INPUT` (1-based), `5` = `VAR_OUTPUT` (0-based), `6` = `VAR_TEMP` (0-based).
///   Checked against MotorA / ValveD / TPr: `DVDRV`'s `QOC QOP QCL DS` write `DVDO SRDO SPDO DS`
///   (`5`, 0..3), the `OM` filter writes `_OM_` (`6`, 0).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApuPinKind {
    Constant,
    RecordPoint,
    LocalVariable,
    /// Kind code 11, written by the ST compiler: the pin reads another block's output directly
    /// (`reference = block index << 16 | output slot`, e.g. `0x80001` = block 8's 2nd output) instead
    /// of through a drawn link (record 31/7).
    BlockOutput,
    Unconnected,
    Unknown,
}

impl ApuPinKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Constant => "constant",
            Self::RecordPoint => "record_point",
            Self::LocalVariable => "local_variable",
            Self::BlockOutput => "block_output",
            Self::Unconnected => "unconnected",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuPin {
    pub direction: ApuPinDirection,
    pub negated: bool,
    pub kind: ApuPinKind,
    pub kind_code: i64,
    /// Third pin field: constant value is in `value`; variable pins carry
    /// their index or InfoID here.
    pub reference: i64,
    /// Set when `reference` is a full 32-bit InfoID (`0x0100_0000..=0x0FFF_FFFF`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info_id: Option<u32>,
    /// Fourth pin field. `0` = analog, `3` = BOOL, `5` = EN/control in every
    /// sample inspected; other values may exist on other platforms.
    pub type_code: i64,
    /// Constant value for `kind == Constant`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    pub comment: String,
}

impl ApuPin {
    pub fn is_connected(&self) -> bool {
        !matches!(self.kind, ApuPinKind::Unconnected | ApuPinKind::Unknown)
    }

    /// `(block index, output slot)` for a [`ApuPinKind::BlockOutput`] pin.
    pub fn block_output(&self) -> Option<(u32, usize)> {
        if self.kind != ApuPinKind::BlockOutput || self.reference < 0 {
            return None;
        }
        let reference = u32::try_from(self.reference).ok()?;
        Some((reference >> 16, (reference & 0xFFFF) as usize))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuPoint {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuBlock {
    /// Block index inside the POU (record field 6). Unique per POU.
    pub index: u32,
    /// Network/segment id (record field 3), 0..=2 in both sample projects.
    pub network: u32,
    /// Algorithm block type id (record field 4); resolves through
    /// `System/Dodef_*.sfb` when a `--system-dir` is supplied.
    pub type_id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_name_zh: Option<String>,
    /// Set for a block whose type id is 0: an instance of a FUNCTION_BLOCK
    /// defined in the same document. The match is made by pin signature
    /// (declared VAR_INPUT + EN, declared VAR_OUTPUT), which is exact for the
    /// 42 instances in CS02 (19 in / 6 out = MotorA).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_of: Option<String>,
    /// Record field 5: the POU number of the FUNCTION_BLOCK this block instantiates (`-1` = an
    /// ordinary library block). The type id then equals the same number — MotorA is POU 0, which
    /// is why its instances looked like "type 0"; `LPF` (POU 19) instances are type 19, and a
    /// ValveD (POU 1) instance would collide with library type 1 (AND6) if read by type id alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_number: Option<u32>,
    /// Canvas label (record field 8, usually empty).
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub inputs: Vec<ApuPin>,
    pub outputs: Vec<ApuPin>,
    /// Blocks the editor compiles out of ST code carry the index of the `条件功能` block (type 90,
    /// `IF`/`ELSE`) whose `Q` output gates them (first trailer field; `-1` = always runs). FBD blocks
    /// never have one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuLink {
    pub id: u32,
    pub source_block: u32,
    pub target_block: u32,
    /// 1-based destination input pin (`field 8`); verified against the target
    /// block's pin list on every link of both sample projects.
    pub target_pin: u16,
    /// Link flavour field (0..=3 observed); semantics not confirmed.
    pub kind_code: i64,
    pub points: Vec<ApuPoint>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuLabel {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub id: u32,
    pub text: String,
}

/// One `(block index, a, b)` entry of record 15.
///
/// The first element always matches a block index of the same POU and the entry
/// count always matches the POU's block count, which is why the parser checks
/// both. The meaning of `a`/`b` is not confirmed yet, so they are exposed raw.
#[derive(Clone, Debug, Serialize)]
pub struct ApuVariableSlot {
    pub block_index: u32,
    pub a: i64,
    pub b: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuVariableSlots {
    pub count: u32,
    /// First of the four identical header values (observed 1, 972, 1515, 2323…).
    pub base: i64,
    pub header: Vec<i64>,
    pub entries: Vec<ApuVariableSlot>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuVariable {
    pub name: String,
    /// `AT %<n>` resolved as a signed 32-bit address (`%4294967295` = -1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_type: Option<String>,
    pub retain: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuVariableSection {
    /// `VAR_INPUT`, `VAR_OUTPUT`, `VAR_TEMP` or `VAR`.
    pub kind: String,
    pub variables: Vec<ApuVariable>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuPou {
    pub kind: ApuPouKind,
    pub name: String,
    /// POU number from record 11 (0, 1, 8 for the blocks, 9..16 for programs).
    pub number: u32,
    /// Record 11 field 1: `0x10001` = program, `0x200001` = function block.
    pub header_id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Cycle multiplier; actual cycle = configuration `base_cycle_ms` × this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle: Option<u32>,
    /// Record 12 field 1. Matches no `Dodef` block id; kept raw.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribute_id: Option<u32>,
    pub description: String,
    pub blocks: Vec<ApuBlock>,
    pub links: Vec<ApuLink>,
    pub labels: Vec<ApuLabel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variable_slots: Option<ApuVariableSlots>,
    pub variables: Vec<ApuVariableSection>,
    /// Editing language from the low byte of `header_id`: `FBD` (1) or `ST` (8, seen on a
    /// subprogram created as 文本语言(ST)); other codes are left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// ST source text (record 20). In the 工程子程序库 (`Cfg/apu`) this is all an ST subprogram holds;
    /// once activated into a station the editor also compiles it into ordinary blocks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub st_source: Option<String>,
    /// Block run order from record 16 (`block, rank` pairs sorted by rank). Present only for code
    /// the editor compiled from ST, where the save order is not the run order; empty for FBD.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub execution_order: Vec<u32>,
}

/// Language code in the low byte of a POU header id (record 11 field 1).
pub fn pou_language(header_id: u32) -> Option<&'static str> {
    match header_id & 0xFF {
        1 => Some("FBD"),
        8 => Some("ST"),
        _ => None,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuConfiguration {
    pub name: String,
    /// Engineering base cycle in milliseconds (record 6 field 1; 50 in both
    /// sample projects and equal to `eng00001.prj` offset 0x38).
    pub base_cycle_ms: u32,
    /// Must equal `ArithID.def` offset 0x18.
    pub arith_id_count: u32,
    /// Must equal `ArithID.def` offset 0x1C.
    pub arith_entry_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_at_unix: Option<u64>,
    /// 64-bit project ID assembled from record 6 fields 15 (high) and 16 (low).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id_hex: Option<String>,
    pub options: Vec<ApuConfigurationOption>,
    /// Remaining fields, kept so an unknown field is visible instead of lost.
    pub extra: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuConfigurationOption {
    pub code: u32,
    pub value: String,
}

/// A variable of a POU that a pin refers to.
#[derive(Clone, Copy, Debug)]
pub struct LocalVariable<'a> {
    /// `VAR_INPUT`, `VAR_TEMP` or `VAR_OUTPUT`.
    pub section: &'static str,
    /// 0-based position inside that section.
    pub index: usize,
    pub variable: &'a ApuVariable,
}

impl ApuPou {
    /// The variable a pin of kind `local_variable` stands for, by its `kind_code` (4 `VAR_INPUT`
    /// 1-based, 5 `VAR_OUTPUT` 0-based, 6 `VAR_TEMP` 0-based). `None` for other pins or an index
    /// outside the declaration.
    pub fn local_variable(&self, pin: &ApuPin) -> Option<LocalVariable<'_>> {
        if pin.kind != ApuPinKind::LocalVariable {
            return None;
        }
        let (section, index) = match pin.kind_code {
            4 => (
                "VAR_INPUT",
                usize::try_from(pin.reference).ok()?.checked_sub(1)?,
            ),
            5 => ("VAR_OUTPUT", usize::try_from(pin.reference).ok()?),
            6 => ("VAR_TEMP", usize::try_from(pin.reference).ok()?),
            _ => return None,
        };
        let variable = self
            .variables
            .iter()
            .find(|s| s.kind == section)?
            .variables
            .get(index)?;
        Some(LocalVariable {
            section,
            index,
            variable,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ApuDocument {
    /// Plaintext header, e.g. `4.1.20220317`.
    pub format_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration: Option<ApuConfiguration>,
    pub pous: Vec<ApuPou>,
    /// Record types this parser does not interpret, with their occurrence count.
    pub unknown_records: BTreeMap<String, usize>,
}

impl ApuDocument {
    pub fn program_count(&self) -> usize {
        self.pous
            .iter()
            .filter(|pou| pou.kind == ApuPouKind::Program)
            .count()
    }

    pub fn function_block_count(&self) -> usize {
        self.pous
            .iter()
            .filter(|pou| pou.kind == ApuPouKind::FunctionBlock)
            .count()
    }
}

/// Parse a plaintext `CtrlPrjSrc.iec`.
pub fn parse_document(plaintext: &[u8]) -> Result<ApuDocument> {
    if plaintext.len() < HEADER_LEN {
        return Err(invalid(format!(
            "CtrlPrjSrc.iec is {} bytes; need at least {HEADER_LEN}",
            plaintext.len()
        )));
    }
    let format_version = parse_format_version(&plaintext[..HEADER_LEN])?;
    let body = &plaintext[HEADER_LEN..];
    let text = decode_text(body)?;

    let mut builder = Builder {
        format_version,
        configuration: None,
        config_options: Vec::new(),
        pous: Vec::new(),
        current: None,
        unknown_records: BTreeMap::new(),
    };
    let mut scanner = Scanner::new(&text, &mut builder);
    scanner.run()?;
    builder.finish()
}

fn parse_format_version(header: &[u8]) -> Result<String> {
    let end = header
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(header.len());
    let text = std::str::from_utf8(&header[..end])
        .map_err(|_| invalid("CtrlPrjSrc.iec header is not ASCII"))?
        .trim()
        .to_owned();
    let plausible = !text.is_empty()
        && text.starts_with(|c: char| c.is_ascii_digit())
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c.is_ascii_alphabetic());
    if !plausible {
        return Err(invalid(format!(
            "unsupported CtrlPrjSrc.iec header {text:?}; expected a dotted format version"
        )));
    }
    Ok(text)
}

fn decode_text(bytes: &[u8]) -> Result<Cow<'_, str>> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(Cow::Borrowed(text));
    }
    // Vendor descriptions occasionally end in a truncated GBK pair, so decode
    // with replacement instead of rejecting the whole algorithm source.
    let (text, _, _) = GBK.decode(bytes);
    Ok(Cow::Owned(text.into_owned()))
}

/// State machine over the decoded text: records are delimited by `{}` outside
/// quotes, everything else is the keyword/`VAR` skeleton.
struct Scanner<'a, 'b> {
    chars: Vec<char>,
    pos: usize,
    plain: String,
    builder: &'b mut Builder,
    _text: &'a str,
}

impl<'a, 'b> Scanner<'a, 'b> {
    fn new(text: &'a str, builder: &'b mut Builder) -> Self {
        Self {
            chars: text.chars().collect(),
            pos: 0,
            plain: String::new(),
            builder,
            _text: text,
        }
    }

    fn run(&mut self) -> Result<()> {
        while self.pos < self.chars.len() {
            if self.chars[self.pos] == '{' {
                self.builder
                    .handle_plain(&std::mem::take(&mut self.plain))?;
                self.read_record()?;
            } else {
                self.plain.push(self.chars[self.pos]);
                self.pos += 1;
            }
        }
        self.builder.handle_plain(&std::mem::take(&mut self.plain))
    }

    fn read_record(&mut self) -> Result<()> {
        self.pos += 1; // '{'
        let mut fields: Vec<String> = Vec::new();
        let mut field = String::new();
        let mut in_quote = false;
        while self.pos < self.chars.len() {
            let ch = self.chars[self.pos];
            self.pos += 1;
            match ch {
                '"' => {
                    in_quote = !in_quote;
                    field.push(ch);
                }
                '\u{1}' if !in_quote => {
                    fields.push(std::mem::take(&mut field));
                }
                '}' if !in_quote => {
                    fields.push(field);
                    return self.builder.handle_record(&fields);
                }
                other => field.push(other),
            }
        }
        Err(invalid(
            "CtrlPrjSrc.iec ends inside a record; the file is truncated",
        ))
    }
}

struct Builder {
    format_version: String,
    configuration: Option<ApuConfiguration>,
    config_options: Vec<ApuConfigurationOption>,
    pous: Vec<PouBuilder>,
    current: Option<usize>,
    unknown_records: BTreeMap<String, usize>,
}

struct PouBuilder {
    kind: ApuPouKind,
    name: String,
    number: Option<u32>,
    header_id: Option<u32>,
    version: Option<String>,
    cycle: Option<u32>,
    attribute_id: Option<u32>,
    description: Option<String>,
    blocks: Vec<ApuBlock>,
    links: Vec<ApuLink>,
    labels: Vec<ApuLabel>,
    slots: Option<ApuVariableSlots>,
    variables: Vec<ApuVariableSection>,
    open_section: Option<usize>,
    st_source: Option<String>,
    execution_order: Vec<u32>,
}

impl PouBuilder {
    fn new(kind: ApuPouKind, name: String) -> Self {
        Self {
            kind,
            name,
            number: None,
            header_id: None,
            version: None,
            cycle: None,
            attribute_id: None,
            description: None,
            blocks: Vec::new(),
            links: Vec::new(),
            labels: Vec::new(),
            slots: None,
            variables: Vec::new(),
            open_section: None,
            st_source: None,
            execution_order: Vec::new(),
        }
    }

    fn finish(self) -> ApuPou {
        let header_id = self.header_id.unwrap_or_default();
        ApuPou {
            language: pou_language(header_id).map(str::to_owned),
            st_source: self.st_source,
            execution_order: self.execution_order,
            kind: self.kind,
            name: self.name,
            number: self.number.unwrap_or_default(),
            header_id,
            version: self.version,
            cycle: self.cycle,
            attribute_id: self.attribute_id,
            description: self.description.unwrap_or_default(),
            blocks: self.blocks,
            links: self.links,
            labels: self.labels,
            variable_slots: self.slots,
            variables: self.variables,
        }
    }
}

impl Builder {
    fn finish(self) -> Result<ApuDocument> {
        let mut configuration = self
            .configuration
            .ok_or_else(|| invalid("CtrlPrjSrc.iec has no CONFIGURATION record (type 6)"))?;
        configuration.options = self.config_options;
        let pous = self
            .pous
            .into_iter()
            .map(PouBuilder::finish)
            .collect::<Vec<_>>();
        if pous.is_empty() {
            return Err(invalid(
                "CtrlPrjSrc.iec defines no PROGRAM or FUNCTION_BLOCK",
            ));
        }
        for pou in &pous {
            if pou.name.trim().is_empty() {
                return Err(invalid(format!(
                    "{} {} has an empty name",
                    pou.kind, pou.number
                )));
            }
            if let Some(slots) = &pou.variable_slots {
                if slots.entries.len() != slots.count as usize {
                    return Err(invalid(format!(
                        "{} {} declares {} variable slots but lists {}",
                        pou.kind,
                        pou.name,
                        slots.count,
                        slots.entries.len()
                    )));
                }
            }
        }
        Ok(ApuDocument {
            format_version: self.format_version,
            configuration: Some(configuration),
            pous,
            unknown_records: self.unknown_records,
        })
    }

    /// Keyword/`VAR` skeleton between records.
    fn handle_plain(&mut self, text: &str) -> Result<()> {
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let code = strip_comments(line);
            let code = code.trim();
            if code.is_empty() {
                continue;
            }
            if let Some(rest) = code.strip_prefix("FUNCTION_BLOCK") {
                self.open_pou(ApuPouKind::FunctionBlock, rest.trim())?;
            } else if let Some(rest) = code.strip_prefix("PROGRAM") {
                self.open_pou(ApuPouKind::Program, rest.trim())?;
            } else if code == "END_FUNCTION_BLOCK" || code == "END_PROGRAM" {
                self.current = None;
            } else if let Some(rest) = code.strip_prefix("CONFIGURATION") {
                let name = rest.trim().to_owned();
                // The record 6 configuration normally follows, but keep the
                // name even when a project has no record (defensive).
                match &mut self.configuration {
                    Some(configuration) if configuration.name.is_empty() => {
                        configuration.name = name;
                    }
                    Some(_) => {}
                    None => self.configuration = Some(empty_configuration(name)),
                }
            } else if code.starts_with("END_CONFIGURATION") {
                // nothing to close
            } else if matches!(code, "VAR_INPUT" | "VAR_OUTPUT" | "VAR_TEMP" | "VAR") {
                let section = code.to_owned();
                if let Some(index) = self.current {
                    let pou = &mut self.pous[index];
                    pou.variables.push(ApuVariableSection {
                        kind: section,
                        variables: Vec::new(),
                    });
                    pou.open_section = Some(pou.variables.len() - 1);
                }
            } else if code == "END_VAR" {
                if let Some(index) = self.current {
                    self.pous[index].open_section = None;
                }
            } else if let Some(index) = self.current {
                let pou = &mut self.pous[index];
                if let Some(section) = pou.open_section {
                    if let Some(variable) = parse_variable(line) {
                        pou.variables[section].variables.push(variable);
                    }
                }
            }
        }
        Ok(())
    }

    fn open_pou(&mut self, kind: ApuPouKind, name: &str) -> Result<()> {
        if name.is_empty() {
            return Err(invalid(format!("{kind} without a name")));
        }
        self.pous.push(PouBuilder::new(kind, name.to_owned()));
        self.current = Some(self.pous.len() - 1);
        Ok(())
    }

    fn handle_record(&mut self, fields: &[String]) -> Result<()> {
        let Some(kind) = fields.first().map(String::as_str) else {
            return Err(invalid("empty CtrlPrjSrc.iec record"));
        };
        match kind {
            "6" => {
                let mut configuration = parse_configuration(fields)?;
                // The CONFIGURATION keyword sets the name before record 6 is
                // reached; keep it instead of overwriting with an empty field.
                if let Some(existing) = &self.configuration {
                    if configuration.name.is_empty() {
                        configuration.name = existing.name.clone();
                    }
                }
                self.configuration = Some(configuration);
            }
            "7" => {
                self.config_options.push(ApuConfigurationOption {
                    code: parse_u32(fields, 1, "configuration option code")?,
                    value: parse_text(fields, 2),
                });
            }
            "11" => self.handle_pou_header(fields)?,
            "12" => {
                let pou = self.require_pou("POU attributes (record 12)")?;
                pou.attribute_id = Some(parse_u32(fields, 1, "POU attribute id")?);
                let description = parse_text(fields, 4);
                if !description.is_empty() {
                    pou.description.get_or_insert(description);
                }
            }
            "23" => {
                let pou = self.require_pou("POU comment (record 23)")?;
                let description = fields.get(7).map(|raw| unquote(raw)).unwrap_or_default();
                if !description.is_empty() && pou.description.is_none() {
                    pou.description = Some(description);
                }
            }
            "15" => {
                let slots = parse_variable_slots(fields)?;
                let pou = self.require_pou("variable slot table (record 15)")?;
                pou.slots = Some(slots);
            }
            "16" => {
                let order = parse_execution_order(fields)?;
                self.require_pou("execution order (record 16)")?
                    .execution_order = order;
            }
            "20" => {
                let source = fields.get(3).map(|raw| unquote(raw)).unwrap_or_default();
                self.require_pou("ST source (record 20)")?.st_source = Some(source);
            }
            "31" => match fields.get(1).map(String::as_str) {
                Some("6") => {
                    let block = parse_block(fields)?;
                    let pou = self.require_pou("algorithm block (record 31/6)")?;
                    if pou
                        .blocks
                        .iter()
                        .any(|existing| existing.index == block.index)
                    {
                        return Err(invalid(format!(
                            "POU {} has duplicate block index {}",
                            pou.name, block.index
                        )));
                    }
                    pou.blocks.push(block);
                }
                Some("7") => {
                    let link = parse_link(fields)?;
                    self.require_pou("FBD link (record 31/7)")?.links.push(link);
                }
                other => {
                    *self
                        .unknown_records
                        .entry(format!("31/{other}", other = other.unwrap_or("-")))
                        .or_default() += 1;
                }
            },
            "34" => {
                let label = parse_label(fields)?;
                self.require_pou("canvas label (record 34)")?
                    .labels
                    .push(label);
            }
            other => {
                // A new record type must not make an existing project unreadable.
                *self.unknown_records.entry(other.to_owned()).or_default() += 1;
            }
        }
        Ok(())
    }

    fn handle_pou_header(&mut self, fields: &[String]) -> Result<()> {
        let header_id = parse_u32(fields, 1, "POU header id")?;
        let number = parse_u32(fields, 2, "POU number")?;
        let version = fields.get(5).map(|raw| unquote(raw)).unwrap_or_default();
        let cycle = fields.get(6).and_then(|raw| raw.trim().parse::<u32>().ok());
        let inferred_kind = match header_id {
            0x0001_0001 => Some(ApuPouKind::Program),
            0x0020_0001 => Some(ApuPouKind::FunctionBlock),
            _ => None,
        };
        // A record 11 always opens a POU. When the keyword line was already
        // seen the current builder has no number yet; otherwise create one.
        let index = match self.current {
            Some(index) if self.pous[index].number.is_none() => index,
            _ => {
                let kind = inferred_kind.unwrap_or(ApuPouKind::Program);
                let name = format!("POU{number}");
                self.pous.push(PouBuilder::new(kind, name));
                self.current = Some(self.pous.len() - 1);
                self.pous.len() - 1
            }
        };
        let pou = &mut self.pous[index];
        if let Some(kind) = inferred_kind {
            if pou.kind != kind && pou.name.starts_with("POU") {
                pou.kind = kind;
            }
        }
        pou.header_id = Some(header_id);
        pou.number = Some(number);
        if !version.is_empty() {
            pou.version = Some(version);
        }
        pou.cycle = cycle;
        Ok(())
    }

    fn require_pou(&mut self, what: &str) -> Result<&mut PouBuilder> {
        let index = self
            .current
            .ok_or_else(|| invalid(format!("{what} appears outside a PROGRAM/FUNCTION_BLOCK")))?;
        Ok(&mut self.pous[index])
    }
}

fn empty_configuration(name: String) -> ApuConfiguration {
    ApuConfiguration {
        name,
        base_cycle_ms: 0,
        arith_id_count: 0,
        arith_entry_count: 0,
        saved_at: None,
        saved_at_unix: None,
        project_id: None,
        project_id_hex: None,
        options: Vec::new(),
        extra: Vec::new(),
    }
}

fn parse_configuration(fields: &[String]) -> Result<ApuConfiguration> {
    if fields.len() < 17 {
        return Err(invalid(format!(
            "configuration record has {} fields; need at least 17",
            fields.len()
        )));
    }
    let project_id = match (
        parse_i64(fields, 15, "project ID high word"),
        parse_i64(fields, 16, "project ID low word"),
    ) {
        (Ok(high), Ok(low))
            if (0..=i64::from(u32::MAX)).contains(&high)
                && (0..=i64::from(u32::MAX)).contains(&low) =>
        {
            Some(((high as u64) << 32) | (low as u64))
        }
        _ => None,
    };
    Ok(ApuConfiguration {
        name: String::new(),
        base_cycle_ms: parse_u32(fields, 1, "base cycle")?,
        arith_id_count: parse_u32(fields, 2, "ArithID id count")?,
        arith_entry_count: parse_u32(fields, 12, "ArithID entry count")?,
        saved_at: {
            let value = parse_text(fields, 7);
            (!value.is_empty()).then_some(value)
        },
        saved_at_unix: fields
            .get(6)
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|value| *value > 0),
        project_id,
        project_id_hex: project_id.map(|id| format!("0x{id:016X}")),
        options: Vec::new(),
        extra: fields
            .iter()
            .enumerate()
            .filter(|(index, _)| !matches!(index, 0..=17))
            .map(|(_, value)| unquote(value))
            .collect(),
    })
}

fn parse_block(fields: &[String]) -> Result<ApuBlock> {
    if fields.len() < 19 {
        return Err(invalid(format!(
            "algorithm block has {} fields; need at least 19",
            fields.len()
        )));
    }
    let input_count = parse_i64(fields, 17, "block input pin count")?;
    let output_count = parse_i64(fields, 18, "block output pin count")?;
    if !(0..=512).contains(&input_count) || !(0..=512).contains(&output_count) {
        return Err(invalid(format!(
            "algorithm block declares {input_count} inputs / {output_count} outputs"
        )));
    }
    let (inputs, outputs) = (input_count as usize, output_count as usize);
    let expected = 22 + 7 * inputs + 5 * outputs;
    if fields.len() != expected {
        return Err(invalid(format!(
            "algorithm block {} declares {inputs} inputs / {outputs} outputs, which needs {expected} fields, but the record has {}",
            fields.get(6).map(String::as_str).unwrap_or("?"),
            fields.len()
        )));
    }
    let mut cursor = 19;
    let mut input_pins = Vec::with_capacity(inputs);
    for _ in 0..inputs {
        input_pins.push(parse_pin(
            &fields[cursor..cursor + 7],
            ApuPinDirection::Input,
        )?);
        cursor += 7;
    }
    let mut output_pins = Vec::with_capacity(outputs);
    for _ in 0..outputs {
        output_pins.push(parse_pin(
            &fields[cursor..cursor + 5],
            ApuPinDirection::Output,
        )?);
        cursor += 5;
    }
    let trailer = &fields[cursor..];
    let condition = match trailer {
        [scope, a, b] if a == "0" && b == "0" => match scope.trim().parse::<i64>() {
            Ok(-1) => None,
            Ok(index) if (0..=i64::from(u32::MAX)).contains(&index) => Some(index as u32),
            _ => None,
        },
        _ => None,
    };
    let well_formed = matches!(trailer, [scope, a, b]
        if a == "0" && b == "0" && (scope == "-1" || condition.is_some()));
    if !well_formed {
        return Err(invalid(format!(
            "algorithm block {} has unexpected trailer {trailer:?}",
            fields.get(6).map(String::as_str).unwrap_or("?")
        )));
    }
    Ok(ApuBlock {
        index: parse_u32(fields, 6, "block index")?,
        network: parse_u32(fields, 3, "block network")?,
        type_id: parse_u32(fields, 4, "block type id")?,
        type_name: None,
        type_name_zh: None,
        instance_of: None,
        instance_number: fields
            .get(5)
            .and_then(|raw| raw.trim().parse::<i64>().ok())
            .and_then(|n| u32::try_from(n).ok()),
        label: parse_text(fields, 8),
        x: parse_i32(fields, 10, "block x")?,
        y: parse_i32(fields, 11, "block y")?,
        inputs: input_pins,
        outputs: output_pins,
        condition,
    })
}

fn parse_pin(fields: &[String], direction: ApuPinDirection) -> Result<ApuPin> {
    let negated = parse_i64(fields, 1, "pin negation flag")? == 1;
    let kind_code = parse_i64(fields, 2, "pin kind")?;
    let reference = parse_i64(fields, 3, "pin reference")?;
    let type_code = match direction {
        ApuPinDirection::Input => parse_i64(fields, 4, "pin type code")?,
        // Output pins carry only (0, negated, kind, reference, comment).
        ApuPinDirection::Output => 0,
    };
    let (value, comment) = match direction {
        ApuPinDirection::Input => (
            fields.get(5).and_then(|raw| raw.trim().parse::<f64>().ok()),
            fields.get(6).map(|raw| unquote(raw)).unwrap_or_default(),
        ),
        ApuPinDirection::Output => (
            None,
            fields.get(4).map(|raw| unquote(raw)).unwrap_or_default(),
        ),
    };
    let kind = match kind_code {
        1 => ApuPinKind::Constant,
        2 => ApuPinKind::RecordPoint,
        4..=6 => ApuPinKind::LocalVariable,
        11 => ApuPinKind::BlockOutput,
        0 | 3 => ApuPinKind::Unconnected,
        _ => ApuPinKind::Unknown,
    };
    let info_id = (kind == ApuPinKind::RecordPoint
        && (0x0100_0000..=0x0FFF_FFFF).contains(&reference))
    .then_some(reference as u32);
    Ok(ApuPin {
        direction,
        negated,
        kind,
        kind_code,
        reference,
        info_id,
        type_code,
        value,
        comment,
    })
}

fn parse_link(fields: &[String]) -> Result<ApuLink> {
    if fields.len() < 11 {
        return Err(invalid(format!(
            "FBD link has {} fields; need at least 11",
            fields.len()
        )));
    }
    let point_count = parse_i64(fields, 9, "link point count")?;
    if !(0..=4096).contains(&point_count) {
        return Err(invalid(format!("FBD link has {point_count} points")));
    }
    let expected = 10 + 3 * point_count as usize + 1;
    if fields.len() != expected {
        return Err(invalid(format!(
            "FBD link declares {point_count} points, which needs {expected} fields, but the record has {}",
            fields.len()
        )));
    }
    let mut points = Vec::with_capacity(point_count as usize);
    for index in 0..point_count as usize {
        let base = 10 + index * 3;
        points.push(ApuPoint {
            x: parse_i32(fields, base, "link point x")?,
            y: parse_i32(fields, base + 1, "link point y")?,
        });
    }
    Ok(ApuLink {
        id: parse_u32(fields, 3, "link id")?,
        source_block: parse_u32(fields, 5, "link source block")?,
        target_block: parse_u32(fields, 7, "link target block")?,
        target_pin: u16::try_from(parse_i64(fields, 8, "link target pin")?)
            .map_err(|_| invalid("FBD link target pin does not fit u16"))?,
        kind_code: parse_i64(fields, 6, "link kind")?,
        points,
    })
}

fn parse_label(fields: &[String]) -> Result<ApuLabel> {
    if fields.len() != 9 {
        return Err(invalid(format!(
            "canvas label has {} fields; expected 9",
            fields.len()
        )));
    }
    Ok(ApuLabel {
        x: parse_i32(fields, 2, "label x")?,
        y: parse_i32(fields, 3, "label y")?,
        width: parse_i32(fields, 4, "label width")?,
        height: parse_i32(fields, 5, "label height")?,
        id: parse_u32(fields, 6, "label id")?,
        text: parse_text(fields, 7),
    })
}

/// Record 16: `16, -1, -1, -1, count, (block, rank) × count`. FBD code saves `count = 0`; code the
/// editor compiled from ST lists every block with its run rank.
fn parse_execution_order(fields: &[String]) -> Result<Vec<u32>> {
    let count = parse_i64(fields, 4, "execution order count")?;
    if count <= 0 {
        return Ok(Vec::new());
    }
    let count = count as usize;
    if fields.len() < 5 + 2 * count {
        return Err(invalid(format!(
            "execution order (record 16) lists {count} blocks but has {} fields",
            fields.len()
        )));
    }
    let mut pairs = Vec::with_capacity(count);
    for k in 0..count {
        let block = parse_u32(fields, 5 + 2 * k, "execution order block")?;
        let rank = parse_i64(fields, 6 + 2 * k, "execution order rank")?;
        pairs.push((rank, block));
    }
    pairs.sort();
    Ok(pairs.into_iter().map(|(_, block)| block).collect())
}

fn parse_variable_slots(fields: &[String]) -> Result<ApuVariableSlots> {
    if fields.len() < 10 {
        return Err(invalid(format!(
            "variable slot table has {} fields; need at least 10",
            fields.len()
        )));
    }
    let count = parse_u32(fields, 1, "variable slot count")?;
    let expected = 10 + 3 * count as usize;
    if fields.len() != expected {
        return Err(invalid(format!(
            "variable slot table declares {count} entries, which needs {expected} fields, but the record has {}",
            fields.len()
        )));
    }
    let header = (2..=5)
        .map(|index| parse_i64(fields, index, "variable slot header"))
        .collect::<Result<Vec<_>>>()?;
    let mut entries = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let base = 10 + index * 3;
        entries.push(ApuVariableSlot {
            block_index: parse_u32(fields, base, "variable slot block index")?,
            a: parse_i64(fields, base + 1, "variable slot a")?,
            b: parse_i64(fields, base + 2, "variable slot b")?,
        });
    }
    Ok(ApuVariableSlots {
        count,
        base: header.first().copied().unwrap_or(0),
        header,
        entries,
    })
}

fn parse_variable(line: &str) -> Option<ApuVariable> {
    let comment = extract_comment(line);
    let code = strip_comments(line);
    let code = code.trim().trim_end_matches(';').trim();
    if code.is_empty() || code.starts_with("VAR") || code.starts_with("END_") {
        return None;
    }
    let (declaration, initial) = match code.split_once(":=") {
        Some((left, right)) => (left.trim(), Some(right.trim())),
        None => (code, None),
    };
    let (name_part, type_part) = declaration.split_once(':')?;
    let name_part = name_part.trim();
    let mut words = name_part.split_whitespace();
    let name = words.next()?.to_owned();
    if name.is_empty() {
        return None;
    }
    let address = name_part
        .split_once('%')
        .and_then(|(_, raw)| raw.trim().parse::<u32>().ok())
        .map(|value| i64::from(value as i32));
    let mut type_words = type_part.split_whitespace();
    let data_type = type_words.next().map(str::to_owned);
    let retain = type_words.any(|word| word.eq_ignore_ascii_case("RETAIN"));
    Some(ApuVariable {
        name,
        address,
        data_type,
        retain,
        initial: initial.map(unquote).filter(|value| !value.is_empty()),
        comment: comment.filter(|value| !value.is_empty()),
    })
}

/// Remove `(* … *)` comments, including the empty `(**)` form.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("(*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*)") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn extract_comment(text: &str) -> Option<String> {
    let start = text.find("(*")?;
    let end = text[start + 2..].find("*)")?;
    Some(text[start + 2..start + 2 + end].to_owned())
}

fn unquote(raw: &str) -> String {
    let text = raw.trim();
    if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        text[1..text.len() - 1].replace("\"\"", "\"")
    } else {
        text.to_owned()
    }
}

fn parse_text(fields: &[String], index: usize) -> String {
    fields
        .get(index)
        .map(|raw| unquote(raw))
        .unwrap_or_default()
}

/// Parse a record number. Real projects write decimal; hexadecimal is accepted
/// so a future InfoID dump (`0x01400085`) is not silently dropped.
fn parse_i64(fields: &[String], index: usize, what: &str) -> Result<i64> {
    let raw = fields
        .get(index)
        .ok_or_else(|| invalid(format!("{what} is missing (field {index})")))?
        .trim();
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        return i64::from_str_radix(hex, 16)
            .map_err(|_| invalid(format!("{what} {raw:?} is not hexadecimal")));
    }
    raw.parse::<i64>()
        .map_err(|_| invalid(format!("{what} {raw:?} is not an integer")))
}

fn parse_u32(fields: &[String], index: usize, what: &str) -> Result<u32> {
    u32::try_from(parse_i64(fields, index, what)?)
        .map_err(|_| invalid(format!("{what} does not fit u32")))
}

fn parse_i32(fields: &[String], index: usize, what: &str) -> Result<i32> {
    i32::try_from(parse_i64(fields, index, what)?)
        .map_err(|_| invalid(format!("{what} does not fit i32")))
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidArgument(format!("invalid UWin APU source: {}", message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "4.1.20220317";

    fn document() -> Vec<u8> {
        let mut header = HEADER.as_bytes().to_vec();
        header.resize(HEADER_LEN, 0);
        let mut text = String::new();
        text.push_str(
            "\r\nCONFIGURATION 控制工程 \r\n\
             {6\u{1}50\u{1}2686\u{1}16\u{1}0\u{1}\"\"\u{1}1793461345\u{1}\"2026-10-31 17:42:49\"\u{1}\"\"\u{1}\"\"\u{1}0\u{1}1\u{1}3431\u{1}0\u{1}0\u{1}19088743\u{1}2309737967\u{1}0}\
             {7\u{1}65536\u{1}\"\"}END_CONFIGURATION\r\n\r\n",
        );
        text.push_str(
            "FUNCTION_BLOCK MotorA \r\n\
             {11\u{1}2097153\u{1}0\u{1}0\u{1}0\u{1}1.0000\u{1}10\u{1}-1\u{1}-1\u{1}0\u{1}0\u{1}0}\
             {12\u{1}82\u{1}0\u{1}\"\"\u{1}\"motor block\"\u{1}0\u{1}0\u{1}0\u{1}1\u{1}\"\"\u{1}-1\u{1}0\u{1}\"FFFFFFFFFFFFFFFF\"\u{1}0\u{1}1\u{1}1}\
             {23\u{1}0\u{1}\"\"\u{1}15\u{1}5\u{1}0\u{1}0\u{1}\"motor block\"\u{1}15\u{1}11\u{1}231\u{1}36}\r\n",
        );
        // One block, 2 inputs / 1 output: 22 + 14 + 5 = 41 fields.
        text.push_str(
            "{31\u{1}6\u{1}0\u{1}1\u{1}1\u{1}-1\u{1}4\u{1}0\u{1}\"\"\u{1}0\u{1}10\u{1}20\u{1}-1\u{1}-1\u{1}-1\u{1}-1\u{1}\"\"\u{1}2\u{1}1\u{1}\
             0\u{1}0\u{1}1\u{1}-1\u{1}5\u{1}1\u{1}\"\"\u{1}\
             0\u{1}0\u{1}2\u{1}0x1400085\u{1}0\u{1}0.0000\u{1}\"\"\u{1}\
             0\u{1}0\u{1}2\u{1}7\u{1}\"\"\u{1}-1\u{1}0\u{1}0}\r\n",
        );
        text.push_str(
            "{31\u{1}7\u{1}0\u{1}512\u{1}0\u{1}4\u{1}0\u{1}1\u{1}1\u{1}2\u{1}10\u{1}20\u{1}0\u{1}30\u{1}40\u{1}0\u{1}-1}\r\n",
        );
        text.push_str("{34\u{1}3\u{1}10\u{1}20\u{1}130\u{1}23\u{1}8800\u{1}\"trip\"\u{1}-1}\r\n");
        text.push_str(
            "{15\u{1}1\u{1}1\u{1}1\u{1}1\u{1}1\u{1}-1\u{1}-1\u{1}-1\u{1}-1\u{1}4\u{1}1\u{1}1}\r\n",
        );
        text.push_str(
            "VAR_INPUT\r\nIN1 AT %4294967295: BOOL := 0;(*first input*)\r\nEND_VAR\r\n\r\n\
             VAR_OUTPUT\r\nQ1 AT %4294967290: BOOL RETAIN := 1;\r\nEND_VAR\r\n\r\n\
             VAR\r\nEND_VAR\r\n\r\nEND_FUNCTION_BLOCK\r\n\r\n",
        );
        text.push_str(
            "PROGRAM PRG001 \r\n\
             {11\u{1}65537\u{1}9\u{1}0\u{1}0\u{1}1.0000\u{1}10\u{1}-1\u{1}-1\u{1}0\u{1}0\u{1}0}\
             {12\u{1}51\u{1}0\u{1}\"\"\u{1}\"\"\u{1}0\u{1}0\u{1}0\u{1}0\u{1}\"\"\u{1}-1\u{1}0\u{1}\"FFFFFFFFFFFFFFFF\"\u{1}-1\u{1}2680\u{1}2680}\r\n",
        );
        text.push_str(
            "{31\u{1}6\u{1}0\u{1}0\u{1}22\u{1}-1\u{1}2\u{1}0\u{1}\"\"\u{1}-1\u{1}30\u{1}40\u{1}-1\u{1}-1\u{1}-1\u{1}-1\u{1}\"\"\u{1}1\u{1}1\u{1}\
             0\u{1}0\u{1}2\u{1}1515\u{1}0\u{1}0.0000\u{1}\"\"\u{1}\
             0\u{1}0\u{1}2\u{1}1516\u{1}\"\"\u{1}-1\u{1}0\u{1}0}\r\n",
        );
        text.push_str("VAR_INPUT\r\nEND_VAR\r\n\r\nEND_PROGRAM\r\n");
        let mut bytes = header;
        bytes.extend_from_slice(text.as_bytes());
        bytes
    }

    #[test]
    fn parses_configuration_pous_blocks_links_and_variables() {
        let document = parse_document(&document()).unwrap();
        assert_eq!(document.format_version, "4.1.20220317");
        let configuration = document.configuration.as_ref().unwrap();
        assert_eq!(configuration.base_cycle_ms, 50);
        assert_eq!(configuration.arith_id_count, 2686);
        assert_eq!(configuration.arith_entry_count, 3431);
        assert_eq!(configuration.project_id, Some(0x0123_4567_89AB_CDEF));
        assert_eq!(
            configuration.project_id_hex.as_deref(),
            Some("0x0123456789ABCDEF")
        );
        assert_eq!(
            configuration.saved_at.as_deref(),
            Some("2026-10-31 17:42:49")
        );
        assert_eq!(configuration.options.len(), 1);
        assert_eq!(configuration.options[0].code, 65536);

        assert_eq!(document.function_block_count(), 1);
        assert_eq!(document.program_count(), 1);
        assert!(document.unknown_records.is_empty());

        let motor = &document.pous[0];
        assert_eq!(motor.kind, ApuPouKind::FunctionBlock);
        assert_eq!(motor.name, "MotorA");
        assert_eq!(motor.number, 0);
        assert_eq!(motor.header_id, 2_097_153);
        assert_eq!(motor.cycle, Some(10));
        assert_eq!(motor.description, "motor block");
        assert_eq!(motor.blocks.len(), 1);
        let block = &motor.blocks[0];
        assert_eq!(block.index, 4);
        assert_eq!(block.type_id, 1);
        assert_eq!(block.inputs.len(), 2);
        assert_eq!(block.outputs.len(), 1);
        assert_eq!(block.inputs[0].kind, ApuPinKind::Constant);
        assert_eq!(block.inputs[0].value, Some(1.0));
        assert_eq!(block.inputs[0].type_code, 5);
        assert_eq!(block.inputs[1].kind, ApuPinKind::RecordPoint);
        assert_eq!(block.inputs[1].reference, 0x0140_0085);
        assert_eq!(block.inputs[1].info_id, Some(0x0140_0085));
        assert_eq!(block.outputs[0].kind, ApuPinKind::RecordPoint);
        assert_eq!(block.outputs[0].reference, 7);
        assert_eq!(motor.links.len(), 1);
        let link = &motor.links[0];
        assert_eq!(link.id, 512);
        assert_eq!(link.source_block, 4);
        assert_eq!(link.target_block, 1);
        assert_eq!(link.target_pin, 1);
        assert_eq!(link.points.len(), 2);
        assert_eq!((link.points[1].x, link.points[1].y), (30, 40));
        assert_eq!(motor.labels.len(), 1);
        assert_eq!(motor.labels[0].text, "trip");
        let slots = motor.variable_slots.as_ref().unwrap();
        assert_eq!(slots.count, 1);
        assert_eq!(slots.base, 1);
        assert_eq!(slots.entries[0].block_index, 4);
        assert_eq!(motor.variables.len(), 3);
        let input = &motor.variables[0];
        assert_eq!(input.kind, "VAR_INPUT");
        assert_eq!(input.variables[0].name, "IN1");
        assert_eq!(input.variables[0].address, Some(-1));
        assert_eq!(input.variables[0].data_type.as_deref(), Some("BOOL"));
        assert_eq!(input.variables[0].comment.as_deref(), Some("first input"));
        let output = &motor.variables[1];
        assert_eq!(output.variables[0].name, "Q1");
        assert_eq!(output.variables[0].address, Some(-6));
        assert!(output.variables[0].retain);
        assert_eq!(output.variables[0].initial.as_deref(), Some("1"));

        let program = &document.pous[1];
        assert_eq!(program.kind, ApuPouKind::Program);
        assert_eq!(program.number, 9);
        assert_eq!(program.blocks[0].inputs[0].info_id, None);
        assert_eq!(program.variables[0].variables.len(), 0);
    }

    #[test]
    fn rejects_a_block_whose_field_count_does_not_match_its_pins() {
        let bytes = String::from_utf8(document()).unwrap().replacen(
            "\u{1}\"\"\u{1}2\u{1}1\u{1}",
            "\u{1}\"\"\u{1}3\u{1}1\u{1}",
            1,
        );
        let error = parse_document(bytes.as_bytes()).unwrap_err().to_string();
        assert!(error.contains("needs 48 fields"), "{error}");
    }

    #[test]
    fn rejects_a_truncated_record() {
        let mut bytes = document();
        let last = bytes.iter().rposition(|byte| *byte == b'{').unwrap();
        bytes.truncate(last + 5);
        let error = parse_document(&bytes).unwrap_err().to_string();
        assert!(error.contains("truncated"), "{error}");
    }

    #[test]
    fn counts_unknown_records_instead_of_failing() {
        let mut bytes = document();
        let extra = "{99\u{1}1\u{1}2}\r\n";
        let position = bytes.len() - "END_PROGRAM\r\n".len();
        bytes.splice(position..position, extra.bytes());
        let document = parse_document(&bytes).unwrap();
        assert_eq!(document.unknown_records.get("99"), Some(&1));
    }

    #[test]
    fn strips_comments_and_parses_empty_comment_forms() {
        assert_eq!(strip_comments("A (*x*) B (**) C"), "A  B  C");
        assert_eq!(extract_comment("x (**)").as_deref(), Some(""));
        assert_eq!(extract_comment("x (*a*)").as_deref(), Some("a"));
    }
}
