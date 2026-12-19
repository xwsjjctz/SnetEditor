//! Offline FBD editing of what is already in a PROGRAM: pin values, wiring, and blocks
//! (`snet apu edit`). New blocks are `edit::add_blocks`; this module changes and removes.
//!
//! Operations (all on one PROGRAM of `DataNN/apu/CtrlPrjSrc.iec`):
//!
//! * `set_input`  — pin = constant / record point / cleared (a linked pin loses its link);
//! * `set_negate` — the pin's negation flag;
//! * `set_output` — bind an output to a record point, or unbind it;
//! * `link` / `unlink` — wire an output to an input pin, or take a wire away;
//! * `delete_block` — remove a block and every wire touching it.
//!
//! What is **verified against the vendor editor**: the pin and link record layout (the same
//! one `add_blocks` writes byte-for-byte), and a link drawn into an input (target block gets a
//! new version, both counters + 1). What was **inferred from saved files and observable
//! bookkeeping only** (local notes, none of it compared with an editor save yet):
//!
//! * `VersionID` / `OptVersionID` (record 6 fields 2 / 12 = `ArithID.def` `+0x18` / `+0x1C`) are
//!   monotonic version counters — a deletion *raises* them (both + 1) instead of
//!   lowering the second as the inverse of an add. Deleting or unlinking stamps the blocks whose
//!   input lost its wire (record 15 slot, third field) and the
//!   program (`ChangeVsn`, record 12 fields 14/15) with the new version. Deleting only a text
//!   box raises only the second counter and leaves the first.
//! * Deleting a block releases its run units in `ArithID.def`, and — for a subprogram instance —
//!   the expansion keyed by its first unit and every unit in it. Unit ids are never renumbered.
//! * `set_cycle`, `set_manual_order`, `set_block_order`, `set_program_tags` follow
//!   the same version-counter rules.
//! * `scope: library` edits a subprogram's own blocks in `Cfg/apu` (`FUNCTION_BLOCK`): the
//!   library has no `ArithID.def` content and no counters (every version is 1, record 6 fields 2
//!   and 12 stay 0), so no bookkeeping is written; stations keep their copy until the
//!   subprogram is deactivated and activated again.
//!
//! Pin-value edits (`set_input`, `set_negate`, `set_output`) still leave the counters alone
//! unless the spec sets `bump_pin_edits` (the editor bumps them: the block is marked
//! changed, then the version counters move); with the default the text outside the edited record stays byte-identical.

#[cfg(test)]
use super::arith::{arith_words, find_section, ARITH_HEADER};
use super::arithdef::ArithDef;
use super::edit::{
    apu_file_edits, block_info, format_constant, input_at, int, output_at, pou_views, read_hashed,
    rec_kind, render, set, text, tokenize, PouView, Segment, IEC_HEADER,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use snet_protocol::{
    decode_project_file, parse_project_directory,
    project_mapping::{manifest, publish_copy},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

// ---------------------------------------------------------------------------------------
// Spec
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EditSpec {
    /// PROGRAM to edit; with `scope: library` the FUNCTION_BLOCK of the subprogram library.
    pub pou: String,
    /// Applied in order; later operations see the result of earlier ones.
    pub ops: Vec<EditOp>,
    /// `program` (default): a PROGRAM of a station. `library`: a FUNCTION_BLOCK in `Cfg/apu`.
    #[serde(default)]
    pub scope: EditScope,
    /// Also give pin-value edits the editor's version bookkeeping (see the module notes).
    #[serde(default)]
    pub bump_pin_edits: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EditScope {
    #[default]
    Program,
    Library,
}

/// Block numbers are the ones `snet apu inspect` prints (`#N`); pins are 1-based with `EN` = 1
/// for inputs and 1-based for outputs.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditOp {
    /// `value`: a number (constant), `"@TAG"` (record point), or `null` (clear: an analog pin
    /// becomes the constant 0.0, any other pin becomes unconnected). A linked pin is unlinked.
    SetInput {
        block: u32,
        pin: u32,
        value: Value,
    },
    SetNegate {
        block: u32,
        pin: u32,
        /// Edit the output pin instead of the input pin.
        #[serde(default)]
        output: bool,
        negate: bool,
    },
    /// `value`: `"@TAG"` binds the output to a record point, `null` unbinds it. An output that
    /// feeds wires must be unlinked first.
    SetOutput {
        block: u32,
        pin: u32,
        #[serde(default)]
        value: Option<String>,
        /// Bind the output to a variable of the POU (`VAR_OUTPUT` or `VAR_TEMP`) instead.
        #[serde(default)]
        var: Option<String>,
    },
    /// Wire an existing output to an existing input (replaces whatever the input had).
    Link {
        from: OutRef,
        to: InRef,
    },
    /// Remove the wire into `to`, or every wire out of `from` (exactly one of them).
    Unlink {
        #[serde(default)]
        to: Option<InRef>,
        #[serde(default)]
        from: Option<OutRef>,
    },
    DeleteBlock {
        block: u32,
    },
    /// Move a block (canvas coordinates of its centre column / top, as `apu inspect` prints them) and
    /// redraw every wire attached to it with the editor's own geometry (the wire route is stored
    /// as points, so they would otherwise keep pointing at the old place).
    MoveBlock {
        block: u32,
        x: i32,
        y: i32,
    },
    /// Delete a canvas text box (label id as `apu inspect` prints it). Labels count in the program's
    /// entry totals (record 6 and the ArithID.def header), so both are decremented.
    DeleteLabel {
        label: u32,
    },
    /// Move a canvas text box (label id as `apu inspect` / `apu diff` print it).
    MoveLabel {
        label: u32,
        x: i32,
        y: i32,
    },
    /// Program cycle in base cycles (record 11 field 6). The editor offers 1, 2, 5, 10, 20, 50 and
    /// 100 (the editor's property dialog rejects anything else). The program's task object gets a new
    /// version (record 15 header), and both counters + 1.
    SetCycle {
        cycles: u32,
    },
    /// Manual run order of the blocks (record 12 field 6). Switching to automatic leaves the
    /// current order alone; the editor re-sorts by data flow the next time it loads or edits it.
    SetManualOrder {
        manual: bool,
    },
    /// Move a block to position `position` (0-based among the program's blocks, in run order).
    /// The run order of an FBD program is the order of its `31|6` records; the program must be
    /// in manual order (`"manual": true` switches it first). Blocks inside a condition group
    /// (ST-compiled code) are refused.
    SetBlockOrder {
        block: u32,
        position: usize,
        #[serde(default)]
        manual: bool,
    },
    /// Program control variables (连接程序控制变量): record 11 field 8 = run-enable point,
    /// field 7 = run-time point. `"@TAG"` links, `null` clears (-1), absent leaves it.
    SetProgramTags {
        #[serde(default, deserialize_with = "double_option")]
        run_enable: Option<Option<String>>,
        #[serde(default, deserialize_with = "double_option")]
        run_time: Option<Option<String>>,
    },
}

/// Distinguish an absent field (`None`) from an explicit `null` (`Some(None)`).
fn double_option<'de, D, T>(de: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::deserialize(de)?))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutRef {
    pub block: u32,
    pub out: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InRef {
    pub block: u32,
    pub pin: u32,
}

#[derive(Debug, Serialize)]
pub struct EditReport {
    pub source: PathBuf,
    pub data_directory: String,
    pub pou: String,
    pub pou_number: u32,
    pub output: Option<PathBuf>,
    /// One line per effect, in order.
    pub changes: Vec<String>,
    pub deleted_blocks: Vec<u32>,
    pub added_links: Vec<u32>,
    pub removed_links: Vec<u32>,
    pub points: BTreeMap<String, u16>,
    pub written_files: Vec<String>,
    pub warnings: Vec<String>,
    pub next_steps: &'static str,
}

/// Result of the pure part: new file contents plus what happened.
#[derive(Debug)]
pub struct EditOutcome {
    pub plain: Vec<u8>,
    pub arith: Vec<u8>,
    pub pou_number: u32,
    pub changes: Vec<String>,
    pub deleted_blocks: Vec<u32>,
    pub added_links: Vec<u32>,
    pub removed_links: Vec<u32>,
    pub points: BTreeMap<String, u16>,
    pub warnings: Vec<String>,
}

/// One user action's effect on the version counters (the bumps the editor makes after
/// the operation).
#[derive(Clone, Debug, Default)]
struct Bump {
    /// Optional-version bump only: the second counter + 1, the first stays.
    opt_only: bool,
    /// Blocks that get the new version as their modify version.
    targets: Vec<u32>,
    /// The program's task object gets it too (record 15 header, cycle / control-variable edits).
    task: bool,
}

impl Bump {
    fn blocks(targets: Vec<u32>) -> Bump {
        Bump {
            targets,
            ..Bump::default()
        }
    }
}

/// Cycle multiples the editor's program properties dialog accepts.
const CYCLES: [u32; 7] = [1, 2, 5, 10, 20, 50, 100];

// ---------------------------------------------------------------------------------------
// Record helpers
// ---------------------------------------------------------------------------------------

fn crlf() -> Segment {
    Segment::Plain(b"\r\n".to_vec())
}

fn view(segments: &[Segment], name: &str) -> Result<PouView> {
    let pou = pou_views(segments)?
        .into_iter()
        .find(|p| p.name == name)
        .with_context(|| format!("POU {name} not found"))?;
    // PROGRAM or (scope: library) FUNCTION_BLOCK: `apply_edit` checks which one the spec allows.
    Ok(pou)
}

fn fields(segment: &Segment) -> &Vec<Vec<u8>> {
    match segment {
        Segment::Record(f) => f,
        Segment::Plain(_) => unreachable!("not a record"),
    }
}

fn fields_mut(segment: &mut Segment) -> &mut Vec<Vec<u8>> {
    match segment {
        Segment::Record(f) => f,
        Segment::Plain(_) => unreachable!("not a record"),
    }
}

fn is_kind(segment: &Segment, kind: &str, sub: &str) -> bool {
    matches!(segment, Segment::Record(f) if rec_kind(f) == (kind.to_owned(), sub.to_owned()))
}

fn block_seg(segments: &[Segment], pou: &PouView, index: u32) -> Result<usize> {
    pou.records
        .iter()
        .copied()
        .find(|&n| {
            is_kind(&segments[n], "31", "6")
                && int(&fields(&segments[n])[6], "block index").is_ok_and(|i| i == i64::from(index))
        })
        .with_context(|| format!("program {} has no block #{index}", pou.name))
}

#[derive(Clone, Copy, Debug)]
struct LinkRec {
    seg: usize,
    id: u32,
    src: u32,
    out0: u32,
    dst: u32,
    pin0: u32,
}

fn link_recs(segments: &[Segment], pou: &PouView) -> Result<Vec<LinkRec>> {
    pou.records
        .iter()
        .copied()
        .filter(|&n| is_kind(&segments[n], "31", "7"))
        .map(|n| {
            let f = fields(&segments[n]);
            Ok(LinkRec {
                seg: n,
                id: int(&f[3], "link id")? as u32,
                src: int(&f[5], "link source")? as u32,
                out0: int(&f[6], "link source output")? as u32,
                dst: int(&f[7], "link target")? as u32,
                pin0: int(&f[8], "link target pin")? as u32,
            })
        })
        .collect()
}

/// Remove a record and the CRLF that follows it (every block / link record is followed by one).
fn remove_record(segments: &mut Vec<Segment>, seg: usize) {
    let follows = matches!(segments.get(seg + 1), Some(Segment::Plain(b)) if b == b"\r\n");
    segments.remove(seg);
    if follows {
        segments.remove(seg);
    }
}

fn pin_counts(segments: &[Segment], seg: usize) -> Result<(usize, usize)> {
    let info = block_info(fields(&segments[seg]))?;
    Ok((info.nin, info.nout))
}

fn input_pin(pin: u32, nin: usize, block: u32) -> Result<usize> {
    ensure!(
        pin >= 1 && pin as usize <= nin,
        "block #{block}: input pin {pin} is out of range 1..={nin}"
    );
    Ok(input_at(pin as usize - 1))
}

fn output_pin(pin: u32, nin: usize, nout: usize, block: u32) -> Result<usize> {
    ensure!(
        pin >= 1 && pin as usize <= nout,
        "block #{block}: output pin {pin} is out of range 1..={nout}"
    );
    Ok(output_at(nin, pin as usize - 1))
}

/// What an input pin becomes once nothing is wired to it: the editor's default for an analog pin
/// is the constant 0.0, any other pin stays unconnected.
fn clear_input(f: &mut [Vec<u8>], o: usize) {
    set(f, o + 3, -1);
    if text(&f[o + 4]) == "0" {
        set(f, o + 2, 1);
        set(f, o + 5, "0.0000");
    } else {
        set(f, o + 2, 3);
    }
}

/// An output that no wire leaves any more is unconnected (`3` = linked, `0` = nothing).
fn refresh_output(segments: &mut [Segment], pou_name: &str, src: u32, out0: u32) -> Result<()> {
    let pou = view(segments, pou_name)?;
    if link_recs(segments, &pou)?
        .iter()
        .any(|l| l.src == src && l.out0 == out0)
    {
        return Ok(());
    }
    let seg = block_seg(segments, &pou, src)?;
    let (nin, _) = pin_counts(segments, seg)?;
    let o = output_at(nin, out0 as usize);
    let f = fields_mut(&mut segments[seg]);
    if text(&f[o + 2]) == "3" {
        set(f, o + 2, 0);
        set(f, o + 3, -1);
    }
    Ok(())
}

/// Remove the wires matching `pred`; returns them. Sources are refreshed by the caller.
fn remove_links(
    segments: &mut Vec<Segment>,
    pou_name: &str,
    pred: impl Fn(&LinkRec) -> bool,
) -> Result<Vec<LinkRec>> {
    let mut removed = Vec::new();
    loop {
        let pou = view(segments, pou_name)?;
        let Some(link) = link_recs(segments, &pou)?.into_iter().find(|l| pred(l)) else {
            return Ok(removed);
        };
        remove_record(segments, link.seg);
        removed.push(link);
    }
}

fn pou_rec(segments: &[Segment], pou: &PouView, kind: &str) -> Result<usize> {
    pou.records
        .iter()
        .copied()
        .find(|&n| matches!(&segments[n], Segment::Record(f) if rec_kind(f).0 == kind))
        .with_context(|| format!("POU {} has no record {kind}", pou.name))
}

/// Resolve `{"var": NAME}` against the POU's variable declarations: `(pin kind, reference,
/// name)`. Inputs read `VAR_INPUT` (kind 4, 1-based; `EN` is 0) or `VAR_TEMP` (kind 6, 0-based);
/// outputs write `VAR_OUTPUT` (kind 5, 0-based) or `VAR_TEMP` (kind 6) — the numbering the editor
/// saves for subprogram bodies (FBT, local notes §17.5).
fn local_variable(
    segments: &[Segment],
    header: &[u8],
    pou_name: &str,
    output: bool,
    map: &serde_json::Map<String, Value>,
) -> Result<(u8, i64, String)> {
    ensure!(
        map.len() == 1 && map.contains_key("var"),
        "a variable is written {{\"var\": \"NAME\"}}"
    );
    let var = map["var"]
        .as_str()
        .context("\"var\" must be a variable name")?;
    let document = super::iec::parse_document(&render(header, segments))
        .context("the program does not parse")?;
    let pou = document
        .pous
        .iter()
        .find(|p| p.name == pou_name)
        .context("POU vanished")?;
    let section = |kind: &str| pou.variables.iter().find(|s| s.kind == kind);
    let find = |kind: &str| -> Option<usize> {
        section(kind)?
            .variables
            .iter()
            .position(|v| v.name.eq_ignore_ascii_case(var))
    };
    let (kind, index) = if output {
        match (find("VAR_OUTPUT"), find("VAR_TEMP")) {
            (Some(i), _) => (5u8, i),
            (None, Some(i)) => (6, i),
            _ => bail!("{pou_name} has no VAR_OUTPUT or VAR_TEMP variable {var}"),
        }
    } else {
        match (find("VAR_INPUT"), find("VAR_TEMP")) {
            (Some(i), _) => (4u8, i + 1),
            (None, Some(i)) => (6, i),
            _ => bail!(
                "{pou_name} has no VAR_INPUT or VAR_TEMP variable {var} (an output cannot be read)"
            ),
        }
    };
    Ok((kind, index as i64, var.to_owned()))
}

fn point_id(points: &HashMap<String, u16>, tag: &str) -> Result<(String, u16)> {
    let name = tag
        .strip_prefix('@')
        .with_context(|| format!("points are written as \"@TAG\", got {tag:?}"))?;
    let packed = *points
        .get(name)
        .with_context(|| format!("unknown record point {name}"))?;
    Ok((name.to_owned(), packed))
}

// ---------------------------------------------------------------------------------------
// The edit
// ---------------------------------------------------------------------------------------

/// Apply `spec` to a decoded `CtrlPrjSrc.iec` (`plain`, header included) and its `ArithID.def`.
pub fn apply_edit(
    plain: &[u8],
    arith: &[u8],
    points: &HashMap<String, u16>,
    spec: &EditSpec,
) -> Result<EditOutcome> {
    ensure!(!spec.ops.is_empty(), "spec has no operations");
    ensure!(plain.len() > IEC_HEADER, "CtrlPrjSrc.iec is truncated");
    let (header, body) = plain.split_at(IEC_HEADER);
    let mut segments = tokenize(body)?;
    ensure!(
        render(header, &segments) == plain,
        "CtrlPrjSrc.iec does not round-trip; refusing to edit"
    );
    let pou0 = view(&segments, &spec.pou)?;
    let library = spec.scope == EditScope::Library;
    ensure!(
        pou0.function_block == library,
        if library {
            format!(
                "{} is a PROGRAM; scope library edits a FUNCTION_BLOCK",
                spec.pou
            )
        } else {
            format!(
                "{} is a FUNCTION_BLOCK; only PROGRAMs can be edited (scope: library)",
                spec.pou
            )
        }
    );
    let pou_number = pou0.number;
    let original_blocks: Vec<u32> = pou0.blocks.iter().map(|b| b.index).collect();
    // Run-unit table: only a station's programs have one (the library file is an empty table).
    let mut def = ArithDef::parse(arith)?;

    let name = spec.pou.as_str();
    let mut changes = Vec::new();
    let mut deleted = Vec::new();
    let mut added_links = Vec::new();
    let mut removed_links = Vec::new();
    let mut used_points = BTreeMap::new();
    let mut warnings = Vec::new();
    // One entry per user action that bumps the version counters (see `Bump`), in order.
    let mut events: Vec<Bump> = Vec::new();
    let bump_pins = spec.bump_pin_edits;

    for (n, op) in spec.ops.iter().enumerate() {
        let step = n + 1;
        let ctx = |what: &str| format!("operation {step} ({what})");
        match op {
            EditOp::SetInput { block, pin, value } => {
                let (block, pin) = (*block, *pin);
                {
                    let pou = view(&segments, name)?;
                    let seg = block_seg(&segments, &pou, block)?;
                    let (nin, _) = pin_counts(&segments, seg)?;
                    input_pin(pin, nin, block).with_context(|| ctx("set_input"))?;
                }
                // The pin leaves any wire it had.
                let gone =
                    remove_links(&mut segments, name, |l| l.dst == block && l.pin0 == pin - 1)?;
                for l in &gone {
                    refresh_output(&mut segments, name, l.src, l.out0)?;
                    removed_links.push(l.id);
                    changes.push(format!(
                        "block #{block} input {pin}: removed link {} from #{}.out{}",
                        l.id,
                        l.src,
                        l.out0 + 1
                    ));
                }
                let pou = view(&segments, name)?;
                let seg = block_seg(&segments, &pou, block)?;
                let (nin, _) = pin_counts(&segments, seg)?;
                let o = input_pin(pin, nin, block)?;
                let variable = match value {
                    Value::Object(map) => Some(
                        local_variable(&segments, header, name, false, map)
                            .with_context(|| ctx("set_input"))?,
                    ),
                    _ => None,
                };
                let f = fields_mut(&mut segments[seg]);
                let type_code = text(&f[o + 4]);
                match value {
                    Value::Object(_) => {
                        let (kind, reference, var_name) = variable.expect("resolved above");
                        let was_constant = text(&f[o + 2]) == "1";
                        set(f, o + 2, kind);
                        set(f, o + 3, reference);
                        if type_code == "0" {
                            set(f, o + 5, "0.0000");
                        } else if was_constant {
                            set(f, o + 5, "0");
                        }
                        changes.push(format!("block #{block} input {pin} = variable {var_name}"));
                    }
                    Value::Number(number) => {
                        let value = number
                            .as_f64()
                            .filter(|v| v.is_finite())
                            .with_context(|| ctx("set_input: not a finite number"))?;
                        ensure!(
                            type_code == "0" || value.fract() == 0.0,
                            "{}: input {pin} of block #{block} is not analog, so {value} must be an integer",
                            ctx("set_input")
                        );
                        set(f, o + 2, 1);
                        set(f, o + 3, -1);
                        f[o + 5] = format_constant(value, &type_code).into_bytes();
                        changes.push(format!(
                            "block #{block} input {pin} = constant {}",
                            text(&f[o + 5])
                        ));
                    }
                    Value::String(tag) => {
                        let (name_tag, packed) =
                            point_id(points, tag).with_context(|| ctx("set_input"))?;
                        used_points.insert(name_tag.clone(), packed);
                        let was_constant = text(&f[o + 2]) == "1";
                        set(f, o + 2, 2);
                        set(f, o + 3, packed);
                        if type_code == "0" {
                            set(f, o + 5, "0.0000");
                        } else if was_constant {
                            set(f, o + 5, "0");
                        }
                        changes.push(format!("block #{block} input {pin} = point {name_tag}"));
                    }
                    Value::Null => {
                        clear_input(f, o);
                        changes.push(format!("block #{block} input {pin} cleared"));
                    }
                    other => bail!(
                        "{}: value must be a number, \"@TAG\", {{\"var\": NAME}} or null, got {other}",
                        ctx("set_input")
                    ),
                }
                if bump_pins {
                    events.push(Bump::blocks(vec![block]));
                }
            }
            EditOp::SetNegate {
                block,
                pin,
                output,
                negate,
            } => {
                let pou = view(&segments, name)?;
                let seg = block_seg(&segments, &pou, *block)?;
                let (nin, nout) = pin_counts(&segments, seg)?;
                let o = if *output {
                    output_pin(*pin, nin, nout, *block)?
                } else {
                    input_pin(*pin, nin, *block)?
                };
                set(fields_mut(&mut segments[seg]), o + 1, u8::from(*negate));
                changes.push(format!(
                    "block #{block} {} {pin} negate = {negate}",
                    if *output { "output" } else { "input" }
                ));
                if bump_pins {
                    events.push(Bump::blocks(vec![*block]));
                }
            }
            EditOp::SetOutput {
                block,
                pin,
                value,
                var,
            } => {
                let pou = view(&segments, name)?;
                let seg = block_seg(&segments, &pou, *block)?;
                let (nin, nout) = pin_counts(&segments, seg)?;
                let o = output_pin(*pin, nin, nout, *block).with_context(|| ctx("set_output"))?;
                ensure!(
                    value.is_none() || var.is_none(),
                    "{}: give a point or a variable, not both",
                    ctx("set_output")
                );
                let variable = match var {
                    Some(v) => {
                        let map = serde_json::Map::from_iter([(
                            "var".to_owned(),
                            Value::String(v.clone()),
                        )]);
                        Some(
                            local_variable(&segments, header, name, true, &map)
                                .with_context(|| ctx("set_output"))?,
                        )
                    }
                    None => None,
                };
                let f = fields_mut(&mut segments[seg]);
                let kind = text(&f[o + 2]);
                ensure!(
                    kind != "3",
                    "{}: output {pin} of block #{block} feeds wires; unlink it first",
                    ctx("set_output")
                );
                ensure!(
                    matches!(kind.as_str(), "0" | "2" | "5" | "6"),
                    "{}: output {pin} of block #{block} is kind {kind}; not supported",
                    ctx("set_output")
                );
                if bump_pins {
                    events.push(Bump::blocks(vec![*block]));
                }
                if let Some((vkind, reference, var_name)) = variable {
                    set(f, o + 2, vkind);
                    set(f, o + 3, reference);
                    changes.push(format!(
                        "block #{block} output {pin} -> variable {var_name}"
                    ));
                    continue;
                }
                match value {
                    Some(tag) => {
                        let (name_tag, packed) =
                            point_id(points, tag).with_context(|| ctx("set_output"))?;
                        used_points.insert(name_tag.clone(), packed);
                        set(f, o + 2, 2);
                        set(f, o + 3, packed);
                        changes.push(format!("block #{block} output {pin} -> point {name_tag}"));
                    }
                    None => {
                        set(f, o + 2, 0);
                        set(f, o + 3, -1);
                        changes.push(format!("block #{block} output {pin} unbound"));
                    }
                }
            }
            EditOp::Link { from, to } => {
                ensure!(
                    to.pin >= 2,
                    "{}: links into EN are not supported",
                    ctx("link")
                );
                ensure!(
                    from.block != to.block,
                    "{}: a block cannot feed itself",
                    ctx("link")
                );
                {
                    let pou = view(&segments, name)?;
                    let seg = block_seg(&segments, &pou, to.block)?;
                    let (nin, _) = pin_counts(&segments, seg)?;
                    input_pin(to.pin, nin, to.block).with_context(|| ctx("link"))?;
                    let seg = block_seg(&segments, &pou, from.block)?;
                    let (nin, nout) = pin_counts(&segments, seg)?;
                    let o =
                        output_pin(from.out, nin, nout, from.block).with_context(|| ctx("link"))?;
                    let kind = text(&fields(&segments[seg])[o + 2]);
                    ensure!(
                        kind == "0" || kind == "3",
                        "{}: output {} of block #{} is written to a point or variable (kind {kind}); unbind it first with set_output null",
                        ctx("link"),
                        from.out,
                        from.block
                    );
                }
                let gone = remove_links(&mut segments, name, |l| {
                    l.dst == to.block && l.pin0 == to.pin - 1
                })?;
                for l in &gone {
                    refresh_output(&mut segments, name, l.src, l.out0)?;
                    removed_links.push(l.id);
                    changes.push(format!(
                        "block #{} input {}: replaced link {} (from #{}.out{})",
                        to.block,
                        to.pin,
                        l.id,
                        l.src,
                        l.out0 + 1
                    ));
                }
                let pou = view(&segments, name)?;
                // The editor hands out the smallest free link id from 512 (2026-11-15: after the
                // links of deleted blocks were gone, new links got 512 and 513 again).
                let taken: HashSet<u32> =
                    link_recs(&segments, &pou)?.iter().map(|l| l.id).collect();
                let id = (512u32..)
                    .find(|id| !taken.contains(id))
                    .expect("a free link id");
                let src_seg = block_seg(&segments, &pou, from.block)?;
                let (src_nin, _) = pin_counts(&segments, src_seg)?;
                let so = output_at(src_nin, from.out as usize - 1);
                let (sx, sy) = {
                    let f = fields_mut(&mut segments[src_seg]);
                    set(f, so + 2, 3);
                    set(f, so + 3, -1);
                    (int(&f[10], "block x")?, int(&f[11], "block y")?)
                };
                let dst_seg = block_seg(&segments, &pou, to.block)?;
                let (dst_nin, _) = pin_counts(&segments, dst_seg)?;
                let o = input_pin(to.pin, dst_nin, to.block)?;
                let (dx, dy) = {
                    let f = fields_mut(&mut segments[dst_seg]);
                    set(f, o + 2, 3);
                    set(f, o + 3, -1);
                    if text(&f[o + 4]) == "0" {
                        set(f, o + 5, "0.0000");
                    }
                    (int(&f[10], "block x")?, int(&f[11], "block y")?)
                };
                // Same geometry `add_blocks` uses (verified against the editor).
                let (sx, sy) = (sx + 41, sy + 9 + 18 * (i64::from(from.out) - 1));
                let (dx, dy) = (dx - 40, dy + 9 + 18 * (i64::from(to.pin) - 1));
                let mut record: Vec<Vec<u8>> = ["31", "7", "0"]
                    .iter()
                    .map(|s| s.as_bytes().to_vec())
                    .collect();
                for v in [
                    i64::from(id),
                    0,
                    i64::from(from.block),
                    i64::from(from.out) - 1,
                    i64::from(to.block),
                    i64::from(to.pin) - 1,
                    5,
                ] {
                    record.push(v.to_string().into_bytes());
                }
                for (x, y) in [(sx, sy), (sx, sy), (dx - 2, sy), (dx - 2, dy), (dx, dy)] {
                    for v in [x, y, 0] {
                        record.push(v.to_string().into_bytes());
                    }
                }
                record.push(b"-1".to_vec());
                let anchor = {
                    let pou = view(&segments, name)?;
                    pou.records
                        .iter()
                        .copied()
                        .rfind(|&n| is_kind(&segments[n], "31", "7"))
                        .or_else(|| {
                            pou.records
                                .iter()
                                .copied()
                                .rfind(|&n| is_kind(&segments[n], "31", "6"))
                        })
                        .context("program has no blocks")?
                };
                segments.splice(anchor + 1..anchor + 1, [crlf(), Segment::Record(record)]);
                events.push(Bump::blocks(vec![to.block]));
                added_links.push(id);
                changes.push(format!(
                    "added link {id}: #{}.out{} -> #{}.in{}",
                    from.block, from.out, to.block, to.pin
                ));
            }
            EditOp::Unlink { to, from } => {
                let (gone, label) = match (to, from) {
                    (Some(to), None) => {
                        let (block, pin0) = (to.block, to.pin.saturating_sub(1));
                        ensure!(to.pin >= 2, "{}: EN is never wired", ctx("unlink"));
                        let gone = remove_links(&mut segments, name, |l| {
                            l.dst == block && l.pin0 == pin0
                        })?;
                        (gone, format!("into #{block}.in{}", to.pin))
                    }
                    (None, Some(from)) => {
                        let (block, out0) = (from.block, from.out.saturating_sub(1));
                        ensure!(from.out >= 1, "{}: outputs are 1-based", ctx("unlink"));
                        let gone = remove_links(&mut segments, name, |l| {
                            l.src == block && l.out0 == out0
                        })?;
                        (gone, format!("out of #{block}.out{}", from.out))
                    }
                    _ => bail!("{}: give exactly one of \"to\" and \"from\"", ctx("unlink")),
                };
                ensure!(!gone.is_empty(), "{}: no link {label}", ctx("unlink"));
                for l in &gone {
                    refresh_output(&mut segments, name, l.src, l.out0)?;
                    let pou = view(&segments, name)?;
                    let seg = block_seg(&segments, &pou, l.dst)?;
                    let (nin, _) = pin_counts(&segments, seg)?;
                    let o = input_pin(l.pin0 + 1, nin, l.dst)?;
                    clear_input(fields_mut(&mut segments[seg]), o);
                    removed_links.push(l.id);
                    changes.push(format!(
                        "removed link {} (#{}.out{} -> #{}.in{})",
                        l.id,
                        l.src,
                        l.out0 + 1,
                        l.dst,
                        l.pin0 + 1
                    ));
                    // Deleting a link marks the target block changed and then bumps the
                    // version: one bump per wire taken away.
                    events.push(Bump::blocks(vec![l.dst]));
                }
            }
            EditOp::MoveBlock { block, x, y } => {
                ensure!(
                    *x >= 0 && *y >= 0,
                    "{}: negative position",
                    ctx("move_block")
                );
                let pou = view(&segments, name)?;
                let seg = block_seg(&segments, &pou, *block)?;
                {
                    let f = fields_mut(&mut segments[seg]);
                    set(f, 10, x);
                    set(f, 11, y);
                }
                let xy = |segments: &[Segment], index: u32| -> Result<(i64, i64)> {
                    let seg = block_seg(segments, &pou, index)?;
                    let f = fields(&segments[seg]);
                    Ok((int(&f[10], "block x")?, int(&f[11], "block y")?))
                };
                changes.push(format!("block #{block} moved to ({x}, {y})"));
                for l in link_recs(&segments, &pou)?
                    .into_iter()
                    .filter(|l| l.src == *block || l.dst == *block)
                {
                    let (sx, sy) = xy(&segments, l.src)?;
                    let (dx, dy) = xy(&segments, l.dst)?;
                    // Same geometry `add_blocks` uses (verified against the editor).
                    let (sx, sy) = (sx + 41, sy + 9 + 18 * i64::from(l.out0));
                    let (dx, dy) = (dx - 40, dy + 9 + 18 * i64::from(l.pin0));
                    let f = fields_mut(&mut segments[l.seg]);
                    f.truncate(9);
                    f.push(b"5".to_vec());
                    for (px, py) in [(sx, sy), (sx, sy), (dx - 2, sy), (dx - 2, dy), (dx, dy)] {
                        for v in [px, py, 0] {
                            f.push(v.to_string().into_bytes());
                        }
                    }
                    f.push(b"-1".to_vec());
                    changes.push(format!("redrew link {}", l.id));
                }
            }
            EditOp::DeleteLabel { label } => {
                let pou = view(&segments, name)?;
                let seg = pou
                    .records
                    .iter()
                    .copied()
                    .find(|&n| {
                        matches!(&segments[n], Segment::Record(f) if rec_kind(f).0 == "34"
                            && int(&f[6], "label id").is_ok_and(|i| i == i64::from(*label)))
                    })
                    .with_context(|| format!("{}: no label {label}", ctx("delete_label")))?;
                // Labels are stored back to back, not followed by CRLF.
                segments.remove(seg);
                // Deleting a label: no arithmetic object went, so only the optional
                // version counter is raised.
                events.push(Bump {
                    opt_only: true,
                    ..Bump::default()
                });
                changes.push(format!("deleted label {label}"));
            }
            EditOp::MoveLabel { label, x, y } => {
                ensure!(
                    *x >= 0 && *y >= 0,
                    "{}: negative position",
                    ctx("move_label")
                );
                let pou = view(&segments, name)?;
                let seg = pou
                    .records
                    .iter()
                    .copied()
                    .find(|&n| {
                        matches!(&segments[n], Segment::Record(f) if rec_kind(f).0 == "34"
                            && int(&f[6], "label id").is_ok_and(|i| i == i64::from(*label)))
                    })
                    .with_context(|| format!("{}: no label {label}", ctx("move_label")))?;
                let f = fields_mut(&mut segments[seg]);
                set(f, 2, x);
                set(f, 3, y);
                changes.push(format!("label {label} moved to ({x}, {y})"));
            }
            EditOp::DeleteBlock { block } => {
                let block = *block;
                {
                    let pou = view(&segments, name)?;
                    let seg = block_seg(&segments, &pou, block)?;
                    // A block inside a condition group (ST-compiled code), or the condition block
                    // of one, cannot be deleted alone (the trailer's first field is the group).
                    let trailer = |s: &Segment| -> i64 {
                        let f = fields(s);
                        int(&f[f.len() - 3], "condition block").unwrap_or(-1)
                    };
                    ensure!(
                        trailer(&segments[seg]) < 0,
                        "{}: block #{block} belongs to a condition group; delete the whole group in the editor",
                        ctx("delete_block")
                    );
                    ensure!(
                        !pou.records.iter().any(|&n| is_kind(&segments[n], "31", "6")
                            && trailer(&segments[n]) == i64::from(block)),
                        "{}: block #{block} is a condition block with members; delete the whole group in the editor",
                        ctx("delete_block")
                    );
                }
                let mut targets: Vec<u32> = Vec::new();
                let gone = remove_links(&mut segments, name, |l| l.src == block || l.dst == block)?;
                for l in &gone {
                    if l.src != block {
                        refresh_output(&mut segments, name, l.src, l.out0)?;
                    }
                    if l.dst != block {
                        let pou = view(&segments, name)?;
                        let seg = block_seg(&segments, &pou, l.dst)?;
                        let (nin, _) = pin_counts(&segments, seg)?;
                        let o = input_pin(l.pin0 + 1, nin, l.dst)?;
                        clear_input(fields_mut(&mut segments[seg]), o);
                        if !targets.contains(&l.dst) {
                            targets.push(l.dst);
                        }
                    }
                    removed_links.push(l.id);
                    changes.push(format!(
                        "removed link {} (#{}.out{} -> #{}.in{})",
                        l.id,
                        l.src,
                        l.out0 + 1,
                        l.dst,
                        l.pin0 + 1
                    ));
                }
                let pou = view(&segments, name)?;
                let seg = block_seg(&segments, &pou, block)?;
                remove_record(&mut segments, seg);
                deleted.push(block);
                changes.push(format!("deleted block #{block}"));
                if !library {
                    // The block's run units, and the
                    // expansion of a subprogram instance, go back to the pool.
                    let freed = def.remove_block(pou_number, block).with_context(|| {
                        format!("ArithID.def has no run units for block #{block}")
                    })?;
                    changes.push(format!("released {} run unit(s)", freed.len()));
                }
                // A block deletion bumps the version; the
                // blocks that lost an input wire are marked changed.
                events.push(Bump::blocks(targets));
            }
            EditOp::SetCycle { cycles } => {
                ensure!(
                    !library,
                    "{}: a subprogram has no cycle of its own",
                    ctx("set_cycle")
                );
                ensure!(
                    CYCLES.contains(cycles),
                    "{}: the editor offers the cycle multiples {CYCLES:?}, not {cycles}",
                    ctx("set_cycle")
                );
                let pou = view(&segments, name)?;
                let r11 = pou_rec(&segments, &pou, "11")?;
                let f = fields_mut(&mut segments[r11]);
                if int(&f[6], "cycle")? == i64::from(*cycles) {
                    changes.push(format!("cycle is already {cycles}; nothing changed"));
                } else {
                    set(f, 6, cycles);
                    changes.push(format!("cycle set to {cycles} base cycles"));
                    events.push(Bump {
                        task: true,
                        ..Bump::default()
                    });
                }
            }
            EditOp::SetManualOrder { manual } => {
                let pou = view(&segments, name)?;
                let r12 = pou_rec(&segments, &pou, "12")?;
                let f = fields_mut(&mut segments[r12]);
                ensure!(
                    f.len() >= 16,
                    "{}: short record 12",
                    ctx("set_manual_order")
                );
                if int(&f[6], "manual order")? == i64::from(*manual) {
                    changes.push(format!("manual order is already {manual}; nothing changed"));
                } else {
                    set(f, 6, u8::from(*manual));
                    changes.push(format!("manual order = {manual}"));
                    if !manual {
                        warnings.push(
                            "automatic order: the editor re-sorts the blocks by data flow when it loads or edits this program; the file order is left as it is".into(),
                        );
                    }
                    events.push(Bump::default());
                }
            }
            EditOp::SetBlockOrder {
                block,
                position,
                manual,
            } => {
                let pou = view(&segments, name)?;
                let r12 = pou_rec(&segments, &pou, "12")?;
                let is_manual = int(&fields(&segments[r12])[6], "manual order")? == 1;
                ensure!(
                    is_manual || *manual,
                    "{}: the program is in automatic order (the editor would re-sort the blocks); set \"manual\": true or run set_manual_order first",
                    ctx("set_block_order")
                );
                let blocks: Vec<usize> = pou
                    .records
                    .iter()
                    .copied()
                    .filter(|&n| is_kind(&segments[n], "31", "6"))
                    .collect();
                ensure!(
                    *position < blocks.len(),
                    "{}: position {position} is out of range 0..{}",
                    ctx("set_block_order"),
                    blocks.len()
                );
                let from = blocks
                    .iter()
                    .position(|&n| {
                        int(&fields(&segments[n])[6], "block index")
                            .is_ok_and(|i| i == i64::from(*block))
                    })
                    .with_context(|| {
                        format!(
                            "{}: program {name} has no block #{block}",
                            ctx("set_block_order")
                        )
                    })?;
                for &n in &blocks {
                    let f = fields(&segments[n]);
                    ensure!(
                        int(&f[f.len() - 3], "condition block")? < 0,
                        "{}: blocks of ST-compiled condition groups cannot be reordered",
                        ctx("set_block_order")
                    );
                }
                if from == *position {
                    changes.push(format!(
                        "block #{block} already runs at position {position}"
                    ));
                } else {
                    // Every block record is followed by CRLF: move record and break together.
                    let mut order: Vec<Vec<Segment>> = blocks
                        .iter()
                        .map(|&n| {
                            let mut v = vec![segments[n].clone()];
                            if matches!(segments.get(n + 1), Some(Segment::Plain(b)) if b == b"\r\n") {
                                v.push(crlf());
                            }
                            v
                        })
                        .collect();
                    // The records must sit back to back (record, CRLF, record, CRLF, …) to be swapped.
                    let first = blocks[0];
                    let span: usize = order.iter().map(Vec::len).sum();
                    let mut at = first;
                    for (chunk, &n) in order.iter().zip(&blocks) {
                        ensure!(
                            n == at,
                            "{}: the block records are not contiguous in the file",
                            ctx("set_block_order")
                        );
                        at += chunk.len();
                    }
                    let moved = order.remove(from);
                    order.insert(*position, moved);
                    let flat: Vec<Segment> = order.into_iter().flatten().collect();
                    segments.splice(first..first + span, flat);
                    changes.push(format!(
                        "block #{block} moved from run position {from} to {position}"
                    ));
                    if !is_manual {
                        let pou = view(&segments, name)?;
                        let r12 = pou_rec(&segments, &pou, "12")?;
                        set(fields_mut(&mut segments[r12]), 6, 1);
                        changes.push("manual order switched on".into());
                    }
                    events.push(Bump::default());
                }
            }
            EditOp::SetProgramTags {
                run_enable,
                run_time,
            } => {
                ensure!(
                    !library,
                    "{}: control variables belong to programs",
                    ctx("set_program_tags")
                );
                ensure!(
                    run_enable.is_some() || run_time.is_some(),
                    "{}: give run_enable and/or run_time",
                    ctx("set_program_tags")
                );
                let pou = view(&segments, name)?;
                let r11 = pou_rec(&segments, &pou, "11")?;
                let mut resolved: Vec<(usize, String, i64)> = Vec::new();
                for (field, label, value) in [
                    (8usize, "run_enable", run_enable),
                    (7, "run_time", run_time),
                ] {
                    match value {
                        None => {}
                        Some(None) => resolved.push((field, label.to_owned(), -1)),
                        Some(Some(tag)) => {
                            let (tag, packed) =
                                point_id(points, tag).with_context(|| ctx("set_program_tags"))?;
                            used_points.insert(tag.clone(), packed);
                            resolved.push((field, format!("{label} = {tag}"), i64::from(packed)));
                        }
                    }
                }
                let f = fields_mut(&mut segments[r11]);
                let mut changed = false;
                for (field, label, value) in resolved {
                    if int(&f[field], "control variable")? != value {
                        set(f, field, value);
                        changes.push(format!("program control variable: {label}"));
                        changed = true;
                    }
                }
                if changed {
                    events.push(Bump {
                        task: true,
                        ..Bump::default()
                    });
                }
            }
        }
    }

    // Slot table of the deleted blocks.
    if !deleted.is_empty() {
        let pou = view(&segments, name)?;
        let find = |kind: &str| -> Result<usize> {
            pou.records
                .iter()
                .copied()
                .find(|&n| matches!(&segments[n], Segment::Record(f) if rec_kind(f).0 == kind))
                .with_context(|| format!("POU has no record {kind}"))
        };
        let slot_seg = find("15")?;
        let doomed: HashSet<u32> = deleted.iter().copied().collect();
        {
            let f = fields_mut(&mut segments[slot_seg]);
            let count = int(&f[1], "slot count")? as usize;
            ensure!(
                count == original_blocks.len(),
                "record 15 count differs from the block list"
            );
            ensure!(
                f.len() == 10 + 3 * count,
                "record 15 has an unexpected size"
            );
            let mut kept: Vec<Vec<u8>> = f[..10].to_vec();
            for triple in f[10..].chunks(3) {
                if !doomed.contains(&(int(&triple[0], "slot block")? as u32)) {
                    kept.extend(triple.iter().cloned());
                }
            }
            ensure!(
                kept.len() == 10 + 3 * (count - doomed.len()),
                "record 15 does not list every deleted block"
            );
            set(&mut kept, 1, count - doomed.len());
            *f = kept;
        }
    }

    // Version bookkeeping, one entry per user action, in order (see the module notes). The
    // library carries no counters (every version is 1, record 6 fields 2 and 12 stay 0).
    if !library && !events.is_empty() {
        let pou = view(&segments, name)?;
        let slot_seg = pou_rec(&segments, &pou, "15")?;
        let r12_seg = pou_rec(&segments, &pou, "12")?;
        let r11_seg = pou_rec(&segments, &pou, "11")?;
        let fbd = int(&fields(&segments[r11_seg])[1], "record 11 type")? & 0xFF == 1;
        let r6_seg = segments
            .iter()
            .position(|s| matches!(s, Segment::Record(f) if rec_kind(f).0 == "6"))
            .context("no record 6")?;
        let (mut ids, mut entries) = {
            let f = fields(&segments[r6_seg]);
            (
                int(&f[2], "record 6 arith ids")? as u32,
                int(&f[12], "record 6 entries")? as u32,
            )
        };
        ensure!(
            ids == def.version_id() && entries == def.opt_version_id(),
            "ArithID.def counters ({}, {}) disagree with record 6 ({ids}, {entries})",
            def.version_id(),
            def.opt_version_id()
        );
        for event in &events {
            if !event.opt_only {
                ids += 1;
            }
            entries += 1;
            let f = fields_mut(&mut segments[slot_seg]);
            for block in event.targets.iter().filter(|b| !deleted.contains(b)) {
                let at = (10..f.len())
                    .step_by(3)
                    .find(|&k| int(&f[k], "slot block").ok() == Some(i64::from(*block)))
                    .with_context(|| format!("record 15 has no slot for block #{block}"))?;
                set(f, at + 2, ids);
            }
            if event.task {
                ensure!(f.len() >= 10, "short record 15");
                set(f, 3, ids);
            }
            let f = fields_mut(&mut segments[r12_seg]);
            ensure!(f.len() >= 16, "short record 12");
            set(f, 14, ids);
            if fbd {
                set(f, 15, ids);
            }
        }
        {
            let f = fields_mut(&mut segments[r6_seg]);
            set(f, 2, ids);
            set(f, 12, entries);
        }
        def.set_version_id(ids);
        def.set_opt_version_id(entries);
        warnings.push(
            "version counters follow the saved samples (a deletion raises them); not yet compared with an editor save"
                .to_owned(),
        );
    }
    let new_arith = if library {
        arith.to_vec()
    } else {
        def.to_bytes()
    };

    let new_plain = render(header, &segments);

    // Self-check: the result parses and is internally consistent.
    let document =
        super::iec::parse_document(&new_plain).context("edited CtrlPrjSrc.iec does not parse")?;
    let edited = document
        .pous
        .iter()
        .find(|p| p.name == spec.pou)
        .context("POU vanished")?;
    ensure!(
        edited.blocks.len() == original_blocks.len() - deleted.len(),
        "block count after the edit is wrong"
    );
    if let Some(slots) = &edited.variable_slots {
        ensure!(
            slots.count as usize == edited.blocks.len(),
            "slot table count after the edit is wrong"
        );
    }
    let by_index: HashMap<u32, &super::ApuBlock> =
        edited.blocks.iter().map(|b| (b.index, b)).collect();
    let mut wired = HashSet::new();
    for link in &edited.links {
        let (Some(src), Some(dst)) = (
            by_index.get(&link.source_block),
            by_index.get(&link.target_block),
        ) else {
            bail!("link {} points to a missing block after the edit", link.id);
        };
        ensure!(
            usize::from(link.target_pin) < dst.inputs.len()
                && (link.kind_code as usize) < src.outputs.len(),
            "link {} points to a missing pin after the edit",
            link.id
        );
        ensure!(
            src.outputs[link.kind_code as usize].kind_code == 3,
            "link {}: source output is not marked as linked",
            link.id
        );
        ensure!(
            wired.insert((link.target_block, link.target_pin)),
            "two links end at block #{} input {}",
            link.target_block,
            link.target_pin + 1
        );
    }
    if !deleted.is_empty() && !library {
        let listed: HashSet<u32> = edited.blocks.iter().map(|b| b.index).collect();
        let section = def
            .section(pou_number)
            .context("ArithID.def has no section for the program")?;
        ensure!(
            section.blocks.iter().map(|b| b.key).collect::<HashSet<_>>() == listed,
            "ArithID.def section no longer matches the program"
        );
    }

    Ok(EditOutcome {
        plain: new_plain,
        arith: new_arith,
        pou_number,
        changes,
        deleted_blocks: deleted,
        added_links,
        removed_links,
        points: used_points,
        warnings,
    })
}

/// Edit a project directory: preview without `output`, write a copy with it.
pub fn edit_program(
    source: &Path,
    data_directory: &str,
    spec: &EditSpec,
    output: Option<&Path>,
) -> Result<EditReport> {
    // `Cfg` is the subprogram library (`Cfg/apu`); only `scope: library` edits belong there.
    ensure!(
        data_directory
            .strip_prefix("Data")
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
            || (data_directory == "Cfg" && spec.scope == EditScope::Library),
        "expected DataNN directory (or Cfg together with scope: library)"
    );
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    let source_manifest = manifest(&source)?;
    let apu = source.join(data_directory).join("apu");
    let iec_file = read_hashed(&apu.join("CtrlPrjSrc.iec"))?;
    let arith_file = read_hashed(&apu.join("ArithID.def"))?;
    let catalog = parse_project_directory(&source, None)?;
    let points: HashMap<String, u16> = catalog
        .points
        .iter()
        .map(|p| (p.tag.clone(), p.packed_index))
        .collect();
    let plain = decode_project_file(&iec_file)?;
    let outcome = apply_edit(&plain, &arith_file, &points, spec)?;
    let edits = apu_file_edits(
        &apu,
        data_directory,
        &iec_file,
        &outcome.plain,
        &arith_file,
        &outcome.arith,
    )?;
    let mut report = EditReport {
        source: source.clone(),
        data_directory: data_directory.into(),
        pou: spec.pou.clone(),
        pou_number: outcome.pou_number,
        output: None,
        changes: outcome.changes,
        deleted_blocks: outcome.deleted_blocks,
        added_links: outcome.added_links,
        removed_links: outcome.removed_links,
        points: outcome.points,
        written_files: edits
            .iter()
            .map(|e| e.0.to_string_lossy().into_owned())
            .collect(),
        warnings: outcome.warnings,
        next_steps: "open the copy in the UWin algorithm editor, check the program, then compile (structctl.db and eng0000*.prj are regenerated); download only after review",
    };
    if let Some(output) = output {
        report.output = Some(publish_copy(&source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEP: char = '\u{1}';

    fn rec(fields: &[&str]) -> String {
        format!("{{{}}}", fields.join(&SEP.to_string()))
    }

    /// One input pin group: `[0, negate, kind, reference, type, value, ""]`.
    fn inp(kind: u8, reference: i32, type_code: u8, value: &str) -> String {
        format!("0{SEP}0{SEP}{kind}{SEP}{reference}{SEP}{type_code}{SEP}{value}{SEP}\"\"")
    }

    fn out(kind: u8, reference: i32) -> String {
        format!("0{SEP}0{SEP}{kind}{SEP}{reference}{SEP}\"\"")
    }

    fn block(index: u32, type_id: u32, x: i32, y: i32, ins: &[String], outs: &[String]) -> String {
        format!(
            "{{31{SEP}6{SEP}0{SEP}0{SEP}{type_id}{SEP}-1{SEP}{index}{SEP}0{SEP}\"\"{SEP}-1{SEP}{x}{SEP}{y}{SEP}-1{SEP}-1{SEP}-1{SEP}-1{SEP}\"\"{SEP}{}{SEP}{}{SEP}{}{SEP}{}{SEP}-1{SEP}0{SEP}0}}",
            ins.len(),
            outs.len(),
            ins.join(&SEP.to_string()),
            outs.join(&SEP.to_string()),
        )
    }

    fn link(id: u32, src: u32, out0: u32, dst: u32, pin0: u32) -> String {
        format!(
            "{{31{SEP}7{SEP}0{SEP}{id}{SEP}0{SEP}{src}{SEP}{out0}{SEP}{dst}{SEP}{pin0}{SEP}5{SEP}1{SEP}2{SEP}0{SEP}1{SEP}2{SEP}0{SEP}3{SEP}2{SEP}0{SEP}3{SEP}4{SEP}0{SEP}5{SEP}4{SEP}0{SEP}-1}}"
        )
    }

    fn en() -> String {
        inp(1, -1, 5, "1")
    }

    /// PROGRAM P (number 9): #1 (EN, IN1=point 7 ; Q linked) -> #2 (EN, SV linked, PV=5.0 ; Q -> point 9);
    /// #3 (EN, X=point 7 ; Q open). Arith ids 3, entries 7.
    fn fixture() -> (Vec<u8>, Vec<u8>) {
        let high = 0x0123_4567u32;
        let low = 0x89AB_CDEFu32;
        let config = format!(
            "{{6{SEP}50{SEP}3{SEP}16{SEP}0{SEP}\"\"{SEP}1793461345{SEP}\"2026-10-31 17:42:49\"{SEP}\"\"{SEP}\"\"{SEP}0{SEP}1{SEP}7{SEP}0{SEP}0{SEP}{high}{SEP}{low}{SEP}0}}"
        );
        let mut text = format!(
            "\r\nCONFIGURATION X \r\n{config}{}END_CONFIGURATION\r\n\r\n",
            rec(&["7", "65536", "\"\""]),
        );
        text.push_str("PROGRAM P \r\n");
        text.push_str(&rec(&[
            "11", "65537", "9", "0", "0", "1.0000", "10", "-1", "-1", "0", "0", "0",
        ]));
        text.push_str(&rec(&[
            "12",
            "3",
            "0",
            "\"\"",
            "\"\"",
            "0",
            "0",
            "0",
            "0",
            "\"\"",
            "-1",
            "0",
            "\"FFFFFFFFFFFFFFFF\"",
            "-1",
            "3",
            "3",
        ]));
        text.push_str(&rec(&[
            "23", "0", "\"\"", "15", "5", "0", "0", "\"\"", "15", "11", "130", "18",
        ]));
        text.push_str("(*FBD_Network*)\r\n");
        let blocks = [
            block(
                1,
                22,
                10,
                20,
                &[en(), inp(2, 7, 0, "0.0000")],
                &[out(3, -1)],
            ),
            block(
                2,
                10,
                100,
                20,
                &[en(), inp(3, -1, 0, "0.0000"), inp(1, -1, 0, "5.0000")],
                &[out(2, 9)],
            ),
            block(
                3,
                10,
                200,
                20,
                &[en(), inp(2, 7, 0, "0.0000")],
                &[out(0, -1)],
            ),
        ];
        for b in &blocks {
            text.push_str(b);
            text.push_str("\r\n");
        }
        text.push_str(&link(512, 1, 0, 2, 1));
        text.push_str("\r\n");
        text.push_str(&rec(&[
            "15", "3", "1", "1", "1", "1", "-1", "-1", "-1", "-1", "1", "1", "1", "2", "2", "2",
            "3", "3", "3",
        ]));
        text.push_str("\r\nVAR_INPUT\r\nEND_VAR\r\n\r\nEND_PROGRAM\r\n");
        let mut plain = b"4.1.20220317".to_vec();
        plain.resize(IEC_HEADER, 0);
        plain.extend_from_slice(text.as_bytes());

        // Two program lists [1][(pou 9, 1, unit 1)], section count 1, then the section
        // [pou 9][3 blocks][(1, 1 unit: 10)(2, 3 units: 11 12 13)(3, 1 unit: 14)].
        let words: Vec<u32> = vec![
            1, 9, 1, 1, 1, 9, 1, 1, 1, 9, 3, 1, 1, 10, 2, 3, 11, 12, 13, 3, 1, 14,
        ];
        let mut arith = vec![0u8; ARITH_HEADER];
        arith[..12].copy_from_slice(b"20180807.02\0");
        arith[0x18..0x1C].copy_from_slice(&3u32.to_le_bytes());
        arith[0x1C..0x20].copy_from_slice(&7u32.to_le_bytes());
        for w in &words {
            arith.extend_from_slice(&w.to_le_bytes());
        }
        (plain, arith)
    }

    fn points() -> HashMap<String, u16> {
        [("TAG_A".to_owned(), 7u16), ("TAG_B".to_owned(), 11)]
            .into_iter()
            .collect()
    }

    fn run(ops: Value) -> Result<EditOutcome> {
        let (plain, arith) = fixture();
        let spec: EditSpec = serde_json::from_value(serde_json::json!({ "pou": "P", "ops": ops }))?;
        apply_edit(&plain, &arith, &points(), &spec)
    }

    fn reparsed(outcome: &EditOutcome) -> super::super::ApuPou {
        super::super::iec::parse_document(&outcome.plain)
            .unwrap()
            .pous
            .into_iter()
            .find(|p| p.name == "P")
            .unwrap()
    }

    #[test]
    fn the_fixture_itself_is_a_consistent_program() {
        let (plain, _) = fixture();
        let doc = super::super::iec::parse_document(&plain).unwrap();
        let pou = &doc.pous[0];
        assert_eq!(pou.blocks.len(), 3);
        assert_eq!(pou.links.len(), 1);
        assert_eq!(pou.variable_slots.as_ref().unwrap().count, 3);
    }

    #[test]
    fn move_block_redraws_the_attached_wires() {
        let outcome = run(serde_json::json!([
            {"op": "move_block", "block": 2, "x": 400, "y": 300}
        ]))
        .unwrap();
        let pou = reparsed(&outcome);
        let moved = &pou.blocks[1];
        assert_eq!((moved.x, moved.y), (400, 300));
        // #1 (10, 20) output 1 -> #2 input 2: from (51, 29) to (360, 300 + 9 + 18).
        let link = &pou.links[0];
        let pts: Vec<(i32, i32)> = link.points.iter().map(|p| (p.x, p.y)).collect();
        assert_eq!(
            pts,
            vec![(51, 29), (51, 29), (358, 29), (358, 327), (360, 327)]
        );
        assert!(
            run(serde_json::json!([{"op": "move_block", "block": 9, "x": 1, "y": 1}])).is_err()
        );
    }

    #[test]
    fn set_input_constant_on_a_linked_pin_removes_the_link_and_frees_the_source_output() {
        let outcome = run(serde_json::json!([
            {"op": "set_input", "block": 2, "pin": 2, "value": 2.6}
        ]))
        .unwrap();
        let pou = reparsed(&outcome);
        assert!(pou.links.is_empty());
        let sv = &pou.blocks[1].inputs[1];
        assert_eq!(sv.kind, super::super::ApuPinKind::Constant);
        assert_eq!(sv.value, Some(2.6));
        assert_eq!(pou.blocks[0].outputs[0].kind_code, 0);
        assert_eq!(outcome.removed_links, vec![512]);
        assert_eq!(
            outcome.arith,
            fixture().1,
            "ArithID.def is untouched by pin edits"
        );
    }

    #[test]
    fn set_input_point_sets_the_packed_index_and_unknown_points_are_refused() {
        let outcome = run(serde_json::json!([
            {"op": "set_input", "block": 2, "pin": 3, "value": "@TAG_B"}
        ]))
        .unwrap();
        let pin = &reparsed(&outcome).blocks[1].inputs[2];
        assert_eq!(
            (pin.kind, pin.reference),
            (super::super::ApuPinKind::RecordPoint, 11)
        );
        assert!(run(serde_json::json!([
            {"op": "set_input", "block": 2, "pin": 3, "value": "@NOPE"}
        ]))
        .is_err());
        assert!(run(serde_json::json!([
            {"op": "set_input", "block": 2, "pin": 3, "value": "TAG_B"}
        ]))
        .is_err());
        assert!(run(serde_json::json!([
            {"op": "set_input", "block": 2, "pin": 9, "value": 1}
        ]))
        .is_err());
    }

    #[test]
    fn null_clears_an_analog_pin_to_constant_zero() {
        let outcome = run(serde_json::json!([
            {"op": "set_input", "block": 3, "pin": 2, "value": null}
        ]))
        .unwrap();
        let pin = &reparsed(&outcome).blocks[2].inputs[1];
        assert_eq!(
            (pin.kind, pin.value),
            (super::super::ApuPinKind::Constant, Some(0.0))
        );
    }

    #[test]
    fn negate_toggles_the_flag() {
        let outcome = run(serde_json::json!([
            {"op": "set_negate", "block": 3, "pin": 2, "negate": true},
            {"op": "set_negate", "block": 2, "pin": 1, "output": true, "negate": true}
        ]))
        .unwrap();
        let pou = reparsed(&outcome);
        assert!(pou.blocks[2].inputs[1].negated);
        assert!(pou.blocks[1].outputs[0].negated);
    }

    #[test]
    fn set_output_binds_unbinds_and_refuses_a_wired_output() {
        let outcome = run(serde_json::json!([
            {"op": "set_output", "block": 3, "pin": 1, "value": "@TAG_B"},
            {"op": "set_output", "block": 2, "pin": 1, "value": null}
        ]))
        .unwrap();
        let pou = reparsed(&outcome);
        assert_eq!(pou.blocks[2].outputs[0].reference, 11);
        assert_eq!(pou.blocks[1].outputs[0].kind_code, 0);
        assert!(run(serde_json::json!([
            {"op": "set_output", "block": 1, "pin": 1, "value": "@TAG_B"}
        ]))
        .is_err());
    }

    #[test]
    fn a_new_link_stamps_its_target_with_a_fresh_arith_id_and_reuses_the_lowest_link_id() {
        // Editor save 2026-11-15 (CALC S2 → S3): each link drawn into a block's input gives that
        // block's record 15 slot a new third field; ids and entries + 1 per link.
        let outcome = run(serde_json::json!([
            {"op": "link", "from": {"block": 1, "out": 1}, "to": {"block": 3, "pin": 2}}
        ]))
        .unwrap();
        let arith_u32 =
            |at: usize| u32::from_le_bytes(outcome.arith[at..at + 4].try_into().unwrap());
        assert_eq!((arith_u32(0x18), arith_u32(0x1C)), (4, 8));
        let doc = super::super::iec::parse_document(&outcome.plain).unwrap();
        let configuration = doc.configuration.as_ref().unwrap();
        assert_eq!(
            (
                configuration.arith_id_count,
                configuration.arith_entry_count
            ),
            (4, 8)
        );
        let slots = doc.pous[0].variable_slots.as_ref().unwrap();
        let slot = slots.entries.iter().find(|s| s.block_index == 3).unwrap();
        assert_eq!(
            (slot.a, slot.b),
            (3, 4),
            "the target keeps a, gets the new id as b"
        );
        let untouched = slots.entries.iter().find(|s| s.block_index == 2).unwrap();
        assert_eq!((untouched.a, untouched.b), (2, 2));

        // Unlinking frees 512; the next new link takes it again (not max + 1).
        let outcome = run(serde_json::json!([
            {"op": "unlink", "to": {"block": 2, "pin": 2}},
            {"op": "link", "from": {"block": 1, "out": 1}, "to": {"block": 3, "pin": 2}}
        ]))
        .unwrap();
        assert_eq!(outcome.added_links, vec![512]);
    }

    #[test]
    fn link_adds_a_record_marks_the_source_and_replaces_the_old_wire() {
        // #1.out1 already feeds #2.in2; fan it out to #3.in2 too, then re-point #2.in2 at nothing.
        let outcome = run(serde_json::json!([
            {"op": "link", "from": {"block": 1, "out": 1}, "to": {"block": 3, "pin": 2}}
        ]))
        .unwrap();
        let pou = reparsed(&outcome);
        assert_eq!(pou.links.len(), 2);
        let new = pou.links.iter().find(|l| l.id == 513).unwrap();
        assert_eq!(
            (new.source_block, new.target_block, new.target_pin),
            (1, 3, 1)
        );
        assert_eq!(outcome.added_links, vec![513]);

        // Re-linking an already wired pin replaces the wire.
        let outcome = run(serde_json::json!([
            {"op": "link", "from": {"block": 3, "out": 1}, "to": {"block": 2, "pin": 2}}
        ]))
        .unwrap();
        let pou = reparsed(&outcome);
        assert_eq!(pou.links.len(), 1);
        assert_eq!(pou.links[0].source_block, 3);
        // #1's output was left with no wire, so it is no longer marked as linked.
        assert_eq!(pou.blocks[0].outputs[0].kind_code, 0);
        assert_eq!(pou.blocks[2].outputs[0].kind_code, 3);

        // A point-bound output cannot be wired; EN cannot be wired; a block cannot feed itself.
        for bad in [
            serde_json::json!({"op": "link", "from": {"block": 2, "out": 1}, "to": {"block": 3, "pin": 2}}),
            serde_json::json!({"op": "link", "from": {"block": 1, "out": 1}, "to": {"block": 3, "pin": 1}}),
            serde_json::json!({"op": "link", "from": {"block": 1, "out": 1}, "to": {"block": 1, "pin": 2}}),
        ] {
            assert!(run(serde_json::json!([bad])).is_err());
        }
    }

    #[test]
    fn unlink_by_target_and_by_source() {
        let by_target = run(serde_json::json!([
            {"op": "unlink", "to": {"block": 2, "pin": 2}}
        ]))
        .unwrap();
        let pou = reparsed(&by_target);
        assert!(pou.links.is_empty());
        assert_eq!(
            pou.blocks[1].inputs[1].kind,
            super::super::ApuPinKind::Constant
        );

        let by_source = run(serde_json::json!([
            {"op": "unlink", "from": {"block": 1, "out": 1}}
        ]))
        .unwrap();
        assert!(reparsed(&by_source).links.is_empty());

        assert!(run(serde_json::json!([{"op": "unlink", "to": {"block": 3, "pin": 2}}])).is_err());
        assert!(run(serde_json::json!([{"op": "unlink"}])).is_err());
    }

    #[test]
    fn delete_block_fixes_slots_counts_and_the_arith_section() {
        let outcome = run(serde_json::json!([{"op": "delete_block", "block": 3}])).unwrap();
        let pou = reparsed(&outcome);
        assert_eq!(
            pou.blocks.iter().map(|b| b.index).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(pou.variable_slots.as_ref().unwrap().count, 2);
        assert_eq!(pou.variable_slots.as_ref().unwrap().entries.len(), 2);
        // The counters are version numbers: a deletion raises both,
        // 3 -> 4 and 7 -> 8; the program is stamped with the new version (record 12 fields 14/15).
        assert!(String::from_utf8_lossy(&outcome.plain)
            .contains(&format!("{SEP}1{SEP}8{SEP}0{SEP}0{SEP}")));
        assert_eq!(
            u32::from_le_bytes(outcome.arith[0x1C..0x20].try_into().unwrap()),
            8
        );
        assert_eq!(
            u32::from_le_bytes(outcome.arith[0x18..0x1C].try_into().unwrap()),
            4
        );
        assert!(String::from_utf8_lossy(&outcome.plain).contains(&format!("{SEP}-1{SEP}4{SEP}4}}")));
        let words = arith_words(&outcome.arith).unwrap();
        let listed: HashSet<u32> = [1, 2].into_iter().collect();
        let (_, _, units) = find_section(&words, 9, &listed).unwrap().unwrap();
        assert_eq!(units[&2], vec![11, 12, 13]);
        assert!(!units.contains_key(&3));
        assert_eq!(outcome.deleted_blocks, vec![3]);
        assert!(!outcome.warnings.is_empty());
    }

    #[test]
    fn delete_block_stamps_the_blocks_that_lost_an_input_wire() {
        // #1 feeds #2.in2: deleting #1 clears that pin, so #2 is marked changed (record 15 third
        // field = the new version); deleting #2 stamps nobody (its source #1 is not a target).
        let outcome = run(serde_json::json!([{"op": "delete_block", "block": 1}])).unwrap();
        let doc = super::super::iec::parse_document(&outcome.plain).unwrap();
        let slots = doc.pous[0].variable_slots.as_ref().unwrap();
        let slot = |i: u32| slots.entries.iter().find(|s| s.block_index == i).unwrap();
        assert_eq!((slot(2).a, slot(2).b), (2, 4));
        assert_eq!((slot(3).a, slot(3).b), (3, 3));

        let outcome = run(serde_json::json!([{"op": "delete_block", "block": 2}])).unwrap();
        let doc = super::super::iec::parse_document(&outcome.plain).unwrap();
        let slots = doc.pous[0].variable_slots.as_ref().unwrap();
        assert!(slots.entries.iter().all(|s| s.b <= 3 && s.block_index != 2));
    }

    #[test]
    fn deleting_a_text_box_raises_only_the_second_counter() {
        // Deleting a label raises the optional version counter.
        let (plain, arith) = fixture();
        let label = format!("{{34{SEP}3{SEP}5{SEP}5{SEP}10{SEP}10{SEP}8800{SEP}\"x\"{SEP}-1}}");
        let plain = String::from_utf8(plain)
            .unwrap()
            .replacen("{15", &format!("{label}{{15"), 1)
            .into_bytes();
        let spec: EditSpec = serde_json::from_value(serde_json::json!({
            "pou": "P", "ops": [{"op": "delete_label", "label": 8800}]
        }))
        .unwrap();
        let outcome = apply_edit(&plain, &arith, &points(), &spec).unwrap();
        assert_eq!(
            u32::from_le_bytes(outcome.arith[0x18..0x1C].try_into().unwrap()),
            3
        );
        assert_eq!(
            u32::from_le_bytes(outcome.arith[0x1C..0x20].try_into().unwrap()),
            8
        );
    }

    #[test]
    fn unlink_stamps_the_target_and_raises_both_counters() {
        let outcome =
            run(serde_json::json!([{"op": "unlink", "to": {"block": 2, "pin": 2}}])).unwrap();
        let doc = super::super::iec::parse_document(&outcome.plain).unwrap();
        let slots = doc.pous[0].variable_slots.as_ref().unwrap();
        let slot = slots.entries.iter().find(|s| s.block_index == 2).unwrap();
        assert_eq!((slot.a, slot.b), (2, 4));
        assert_eq!(
            u32::from_le_bytes(outcome.arith[0x18..0x1C].try_into().unwrap()),
            4
        );
        assert_eq!(
            u32::from_le_bytes(outcome.arith[0x1C..0x20].try_into().unwrap()),
            8
        );
    }

    #[test]
    fn pin_edits_keep_the_counters_unless_asked() {
        let (plain, arith) = fixture();
        let spec: EditSpec = serde_json::from_value(serde_json::json!({
            "pou": "P", "bump_pin_edits": true,
            "ops": [{"op": "set_input", "block": 3, "pin": 2, "value": 4.5}]
        }))
        .unwrap();
        let outcome = apply_edit(&plain, &arith, &points(), &spec).unwrap();
        assert_eq!(
            u32::from_le_bytes(outcome.arith[0x18..0x1C].try_into().unwrap()),
            4
        );
        let doc = super::super::iec::parse_document(&outcome.plain).unwrap();
        let slot = doc.pous[0]
            .variable_slots
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .find(|s| s.block_index == 3)
            .unwrap()
            .b;
        assert_eq!(slot, 4);
    }

    #[test]
    fn cycle_manual_order_and_block_order_follow_the_editor_rules() {
        let outcome = run(serde_json::json!([{"op": "set_cycle", "cycles": 20}])).unwrap();
        let text = String::from_utf8_lossy(&outcome.plain).into_owned();
        assert!(text.contains(&format!(
            "{{11{SEP}65537{SEP}9{SEP}0{SEP}0{SEP}1.0000{SEP}20{SEP}"
        )));
        // The task object (record 15 header, second field of the first pair) and the program carry
        // the new version 4; the blocks keep theirs.
        assert!(text.contains(&format!("{{15{SEP}3{SEP}1{SEP}4{SEP}1{SEP}1{SEP}")));
        assert!(text.contains(&format!("{SEP}-1{SEP}4{SEP}4}}")));
        for bad in [0, 3, 1000] {
            assert!(run(serde_json::json!([{"op": "set_cycle", "cycles": bad}])).is_err());
        }
        // Same cycle: nothing changes.
        let same = run(serde_json::json!([{"op": "set_cycle", "cycles": 10}])).unwrap();
        assert_eq!(same.arith, fixture().1);

        // Block order needs manual mode.
        assert!(
            run(serde_json::json!([{"op": "set_block_order", "block": 3, "position": 0}])).is_err()
        );
        let outcome = run(serde_json::json!([
            {"op": "set_block_order", "block": 3, "position": 0, "manual": true}
        ]))
        .unwrap();
        let pou = reparsed(&outcome);
        assert_eq!(
            pou.blocks.iter().map(|b| b.index).collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
        let text = String::from_utf8_lossy(&outcome.plain).into_owned();
        assert!(text.contains(&format!(
            "{SEP}0{SEP}1{SEP}0{SEP}0{SEP}\"\"{SEP}-1{SEP}0{SEP}\"FFFF"
        )));
        assert_eq!(
            u32::from_le_bytes(outcome.arith[0x18..0x1C].try_into().unwrap()),
            4
        );
        // Links and everything else survive the move.
        assert_eq!(pou.links.len(), 1);
        let back = run(serde_json::json!([
            {"op": "set_manual_order", "manual": true},
            {"op": "set_block_order", "block": 3, "position": 2}
        ]))
        .unwrap();
        assert_eq!(
            reparsed(&back)
                .blocks
                .iter()
                .map(|b| b.index)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn program_control_variables_are_record_11_fields_7_and_8() {
        let outcome = run(serde_json::json!([
            {"op": "set_program_tags", "run_enable": "@TAG_A", "run_time": "@TAG_B"}
        ]))
        .unwrap();
        let text = String::from_utf8_lossy(&outcome.plain).into_owned();
        assert!(text.contains(&format!("{SEP}10{SEP}11{SEP}7{SEP}0{SEP}0{SEP}0}}")));
        let cleared =
            run(serde_json::json!([{"op": "set_program_tags", "run_enable": null}])).unwrap();
        assert_eq!(
            cleared.arith,
            fixture().1,
            "already unlinked: nothing to do"
        );
        assert!(run(serde_json::json!([{"op": "set_program_tags"}])).is_err());
        assert!(
            run(serde_json::json!([{"op": "set_program_tags", "run_enable": "NOPE"}])).is_err()
        );
    }

    #[test]
    fn deleting_a_subprogram_instance_releases_its_expansion() {
        use crate::arithdef::{ArithDef, Expansion, UnitList};
        let (plain, arith) = fixture();
        // Make block 3 an instance whose first unit 14 keys an expansion.
        let mut def = ArithDef::parse(&arith).unwrap();
        def.expansions = Some(vec![Expansion {
            unit: 14,
            blocks: vec![UnitList {
                key: 1,
                units: vec![20, 21],
            }],
        }]);
        let spec: EditSpec = serde_json::from_value(serde_json::json!({
            "pou": "P", "ops": [{"op": "delete_block", "block": 3}]
        }))
        .unwrap();
        let outcome = apply_edit(&plain, &def.to_bytes(), &points(), &spec).unwrap();
        let after = ArithDef::parse(&outcome.arith).unwrap();
        assert!(after.expansions.as_ref().unwrap().is_empty());
        assert!(!after.used_units().contains(&20) && !after.used_units().contains(&14));
    }

    #[test]
    fn library_scope_edits_a_function_block_without_any_bookkeeping() {
        // A subprogram body: block 1 with an unconnected input; bind it to the VAR_INPUT X.
        let sep = SEP;
        let mut text = String::from("\r\nCONFIGURATION X \r\n");
        text.push_str(&format!(
            "{{6{sep}50{sep}0{sep}4{sep}0{sep}\"\"{sep}1{sep}\"t\"{sep}\"\"{sep}\"\"{sep}0{sep}1{sep}0{sep}0{sep}0{sep}0{sep}0{sep}65535}}{{7{sep}65536{sep}\"\"}}END_CONFIGURATION\r\n\r\n"
        ));
        text.push_str("FUNCTION_BLOCK F \r\n");
        text.push_str(&rec(&[
            "11", "2097153", "0", "0", "0", "1.0000", "10", "-1", "-1", "0", "0", "0",
        ]));
        text.push_str(&rec(&[
            "12",
            "1",
            "0",
            "\"\"",
            "\"\"",
            "0",
            "0",
            "0",
            "0",
            "\"\"",
            "-1",
            "0",
            "\"FFFFFFFFFFFFFFFF\"",
            "-1",
            "0",
            "0",
        ]));
        text.push_str(&rec(&[
            "23", "0", "\"\"", "15", "5", "0", "0", "\"\"", "15", "11", "130", "18",
        ]));
        text.push_str("(*x*)\r\n");
        text.push_str(&block(
            1,
            22,
            10,
            20,
            &[en(), inp(1, -1, 0, "0.0000")],
            &[out(0, -1)],
        ));
        text.push_str("\r\n");
        text.push_str(&rec(&[
            "15", "1", "1", "1", "1", "1", "-1", "-1", "-1", "-1", "1", "1", "1",
        ]));
        text.push_str("\r\nVAR_INPUT\r\nX AT %4294967295: REAL := 0.0000;(**)\r\nEND_VAR\r\n\r\nVAR_OUTPUT\r\nY AT %4294967295: REAL := 0.0000;(**)\r\nEND_VAR\r\n\r\nEND_FUNCTION_BLOCK\r\n");
        let mut plain = b"4.1.20220317".to_vec();
        plain.resize(IEC_HEADER, 0);
        plain.extend_from_slice(text.as_bytes());
        let mut arith = vec![0u8; ARITH_HEADER];
        arith[..12].copy_from_slice(b"20180807.02\0");
        arith.extend_from_slice(&[0u8; 16]);
        let spec: EditSpec = serde_json::from_value(serde_json::json!({
            "pou": "F", "scope": "library",
            "ops": [
                {"op": "set_input", "block": 1, "pin": 2, "value": {"var": "X"}},
                {"op": "set_output", "block": 1, "pin": 1, "var": "Y"},
                {"op": "set_input", "block": 1, "pin": 2, "value": {"var": "Y"}}
            ]
        }))
        .unwrap();
        // The last op reads an output: refused.
        assert!(apply_edit(&plain, &arith, &points(), &spec).is_err());
        let spec: EditSpec = serde_json::from_value(serde_json::json!({
            "pou": "F", "scope": "library",
            "ops": [
                {"op": "set_input", "block": 1, "pin": 2, "value": {"var": "X"}},
                {"op": "set_output", "block": 1, "pin": 1, "var": "Y"},
                {"op": "delete_block", "block": 1}
            ]
        }))
        .unwrap();
        let outcome = apply_edit(&plain, &arith, &points(), &spec).unwrap();
        assert_eq!(outcome.arith, arith, "the library table is untouched");
        let after = String::from_utf8_lossy(&outcome.plain).into_owned();
        assert!(
            after.contains(&format!(
                "{{15{SEP}0{SEP}1{SEP}1{SEP}1{SEP}1{SEP}-1{SEP}-1{SEP}-1{SEP}-1}}"
            )),
            "{after}"
        );
        // Counters stay 0 and the program header keeps version 0.
        assert!(after.contains(&format!("{{6{SEP}50{SEP}0{SEP}4{SEP}0")));
        // Without deleting: the pins carry the variable numbering.
        let spec: EditSpec = serde_json::from_value(serde_json::json!({
            "pou": "F", "scope": "library",
            "ops": [
                {"op": "set_input", "block": 1, "pin": 2, "value": {"var": "X"}},
                {"op": "set_output", "block": 1, "pin": 1, "var": "Y"}
            ]
        }))
        .unwrap();
        let outcome = apply_edit(&plain, &arith, &points(), &spec).unwrap();
        let doc = super::super::iec::parse_document(&outcome.plain).unwrap();
        let b = &doc.pous[0].blocks[0];
        assert_eq!((b.inputs[1].kind_code, b.inputs[1].reference), (4, 1));
        assert_eq!((b.outputs[0].kind_code, b.outputs[0].reference), (5, 0));
        // A program is refused in library scope and vice versa.
        let (plain_p, arith_p) = fixture();
        assert!(apply_edit(&plain_p, &arith_p, &points(), &serde_json::from_value(serde_json::json!({
            "pou": "P", "scope": "library", "ops": [{"op": "set_negate", "block": 1, "pin": 2, "negate": true}]
        })).unwrap()).is_err());
        assert!(apply_edit(
            &plain,
            &arith,
            &points(),
            &serde_json::from_value(serde_json::json!({
                "pou": "F", "ops": [{"op": "set_negate", "block": 1, "pin": 2, "negate": true}]
            }))
            .unwrap()
        )
        .is_err());
    }

    #[test]
    fn delete_block_removes_its_wires_and_clears_the_pins_they_fed() {
        let outcome = run(serde_json::json!([{"op": "delete_block", "block": 1}])).unwrap();
        let pou = reparsed(&outcome);
        assert!(pou.links.is_empty());
        let sv = &pou.blocks[0].inputs[1];
        assert_eq!(
            (sv.kind, sv.value),
            (super::super::ApuPinKind::Constant, Some(0.0))
        );
        assert_eq!(outcome.removed_links, vec![512]);

        // Deleting the downstream block frees the upstream output instead.
        let outcome = run(serde_json::json!([{"op": "delete_block", "block": 2}])).unwrap();
        assert_eq!(reparsed(&outcome).blocks[0].outputs[0].kind_code, 0);
    }

    #[test]
    fn deleting_every_block_leaves_a_valid_empty_program_text() {
        let outcome = run(serde_json::json!([
            {"op": "delete_block", "block": 1},
            {"op": "delete_block", "block": 2},
            {"op": "delete_block", "block": 3}
        ]))
        .unwrap();
        let pou = reparsed(&outcome);
        assert!(pou.blocks.is_empty() && pou.links.is_empty());
        let text = String::from_utf8_lossy(&outcome.plain).into_owned();
        assert!(
            text.contains("(*FBD_Network*)\r\n{15"),
            "empty form: {text}"
        );
    }

    #[test]
    fn untouched_text_is_preserved_byte_for_byte() {
        // An edit that only changes a pin must leave everything outside that record alone.
        let (plain, _) = fixture();
        let outcome = run(serde_json::json!([
            {"op": "set_negate", "block": 3, "pin": 2, "negate": false}
        ]))
        .unwrap();
        assert_eq!(outcome.plain, plain);
    }

    #[test]
    fn bad_specs_are_refused() {
        assert!(run(serde_json::json!([])).is_err());
        assert!(run(serde_json::json!([{"op": "delete_block", "block": 99}])).is_err());
        assert!(run(serde_json::json!([{"op": "frobnicate"}])).is_err());
        let (plain, arith) = fixture();
        let spec: EditSpec = serde_json::from_value(serde_json::json!({
            "pou": "MISSING", "ops": [{"op": "delete_block", "block": 1}]
        }))
        .unwrap();
        assert!(apply_edit(&plain, &arith, &points(), &spec).is_err());
    }
}
