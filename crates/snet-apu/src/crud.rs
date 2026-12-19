//! Structure-level edits of `CtrlPrjSrc.iec` + `ArithID.def`: delete a program, delete a
//! program group, rename a program or subprogram, change the order programs run in, delete a
//! subprogram (take it out of a station, or out of the library) — plus the whole-file round
//! trip the other editors rely on.
//!
//! **Status: file-format analysis of saved samples only.** None of these operations has been
//! compared byte for byte with a save from the vendor algorithm editor yet; every result is
//! returned with warnings saying so. The rules are inferred from saved files and the editor's
//! observable bookkeeping (details in local notes):
//!
//! * `VersionID` / `OptVersionID` (record 6 fields 2 and 12 = `ArithID.def` `+0x18` / `+0x1C`) are
//!   monotonic version counters. A version bump raises **both** counters, an optional-version
//!   bump only the second. They never go down, so a deletion *raises*
//!   them. (An earlier offline `delete_block` lowered the second one as the inverse of an add.)
//! * One user action = one bump: deleting a POU, resetting the program order or unloading a
//!   subprogram raises `VersionID`; deleting a group deletes the
//!   group's programs, then raises `OptVersionID` and `VersionID` once more; renaming a POU
//!   raises `OptVersionID`.
//! * Marking a POU modified stores the current `VersionID` as the program's
//!   `ChangeVsn` (record 12 field 14); for an FBD program the editor writes `BuildSuccessVsn`
//!   (field 15) as the same number.
//! * The program order is the order of the `PROGRAM` blocks in the file: the editor saves
//!   all subprograms first, then the other POUs in array order, and chains the task units in
//!   that array order.
//! * Deleting frees run units in `ArithID.def` (the program's two list entries, its body
//!   section, and the expansion of every subprogram instance in it); the next allocation takes
//!   the lowest free unit, so nothing is renumbered.
//!
//! Compiled output (`structctl.db`, `eng0000*.prj*`) is not touched: the editor regenerates it.

use super::arithdef::ArithDef;
use super::edit::{
    apu_file_edits, block_info, int, pou_views, read_hashed, rec_kind, render, set, text, tokenize,
    PouView, Segment, IEC_HEADER,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use snet_protocol::{
    decode_project_file,
    project_mapping::{manifest, publish_copy},
};
use std::path::{Path, PathBuf};

/// `{7|65536|"group"}` — FBD program group category.
const FBD_GROUP: &str = "65536";
/// `{7|2097152|"group"}` — subprogram group category.
const SUB_GROUP: &str = "2097152";

/// Which `apu` directory a file pair belongs to.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// `DataNN/apu`: programs, activated subprograms, version counters, `ArithID.def` run units.
    Station,
    /// `Cfg/apu`, the project subprogram library: no programs, no run units, and the vendor
    /// version counters stay 0 (a library project has no module version), so no bookkeeping.
    Library,
}

// ---------------------------------------------------------------------------------------
// Whole-file model
// ---------------------------------------------------------------------------------------

/// `CtrlPrjSrc.iec` plaintext as a 32-byte header plus alternating text and `{…}` records.
/// Parsing then serializing is the identity on every real file seen (checked by the ignored
/// project round-trip test).
#[derive(Clone, Debug)]
pub struct IecFile {
    header: Vec<u8>,
    segments: Vec<Segment>,
}

impl IecFile {
    pub fn parse(plain: &[u8]) -> Result<IecFile> {
        ensure!(plain.len() > IEC_HEADER, "CtrlPrjSrc.iec is truncated");
        let (header, body) = plain.split_at(IEC_HEADER);
        let segments = tokenize(body)?;
        Ok(IecFile {
            header: header.to_vec(),
            segments,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        render(&self.header, &self.segments)
    }

    /// Number of `{…}` records.
    pub fn record_count(&self) -> usize {
        self.segments
            .iter()
            .filter(|s| matches!(s, Segment::Record(_)))
            .count()
    }
}

/// What a whole-file round trip found.
#[derive(Clone, Debug, Serialize)]
pub struct RoundTripReport {
    pub iec_bytes: usize,
    pub iec_records: usize,
    pub arith_bytes: usize,
    pub arith_sections: usize,
    pub arith_expansions: usize,
    pub programs: usize,
    pub function_blocks: usize,
}

/// Parse both files and serialize them again; error when either differs from the input.
pub fn verify_round_trip(plain: &[u8], arith: &[u8]) -> Result<RoundTripReport> {
    let iec = IecFile::parse(plain)?;
    ensure!(
        iec.to_bytes() == plain,
        "CtrlPrjSrc.iec does not serialize back to the same bytes"
    );
    let def = ArithDef::parse(arith)?;
    ensure!(
        def.to_bytes() == arith,
        "ArithID.def does not serialize back to the same bytes"
    );
    let pous = pou_views(&iec.segments)?;
    Ok(RoundTripReport {
        iec_bytes: plain.len(),
        iec_records: iec.record_count(),
        arith_bytes: arith.len(),
        arith_sections: def.sections.len(),
        arith_expansions: def.expansions.as_ref().map_or(0, Vec::len),
        programs: pous.iter().filter(|p| !p.function_block).count(),
        function_blocks: pous.iter().filter(|p| p.function_block).count(),
    })
}

// ---------------------------------------------------------------------------------------
// Spec
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StructureSpec {
    pub ops: Vec<StructureOp>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum StructureOp {
    /// Delete a PROGRAM (station only).
    DeleteProgram { name: String },
    /// Delete a program group (`subprogram: true` = a subprogram group). A group that still has
    /// members is refused unless `delete_members` is set — the editor then deletes them too.
    DeleteGroup {
        name: String,
        #[serde(default)]
        subprogram: bool,
        #[serde(default)]
        delete_members: bool,
    },
    /// Rename a program or a subprogram. A called subprogram cannot be renamed.
    RenamePou { from: String, to: String },
    /// Change the position of a program in the run order (0-based among the programs); give
    /// exactly one of `to_index`, `before`, `after`.
    MoveProgram {
        name: String,
        #[serde(default)]
        to_index: Option<usize>,
        #[serde(default)]
        before: Option<String>,
        #[serde(default)]
        after: Option<String>,
    },
    /// Take a subprogram out of the station (deactivate) or delete it from the library
    /// (`scope: library`). A subprogram with instances cannot be deleted.
    DeleteSubprogram { name: String },
}

#[derive(Debug)]
pub struct StructureOutcome {
    pub plain: Vec<u8>,
    pub arith: Vec<u8>,
    pub changes: Vec<String>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------------------
// POU spans
// ---------------------------------------------------------------------------------------

/// Byte range of one POU (`PROGRAM NAME \r\n` … `END_PROGRAM\r\n`) inside the text after the
/// 32-byte header.
#[derive(Clone, Debug)]
struct Span {
    name: String,
    function_block: bool,
    /// Offset of the `PROGRAM ` / `FUNCTION_BLOCK ` keyword.
    start: usize,
    /// Offset just after the line break that ends `END_PROGRAM` / `END_FUNCTION_BLOCK`.
    end: usize,
}

fn segment_len(segment: &Segment) -> usize {
    match segment {
        Segment::Plain(b) => b.len(),
        Segment::Record(f) => 2 + f.iter().map(Vec::len).sum::<usize>() + f.len().saturating_sub(1),
    }
}

fn spans(segments: &[Segment]) -> Result<Vec<Span>> {
    let mut out: Vec<Span> = Vec::new();
    let mut base = 0usize;
    let mut open = false;
    for segment in segments {
        if let Segment::Plain(bytes) = segment {
            let mut line_start = 0usize;
            while line_start < bytes.len() {
                let rest = &bytes[line_start..];
                let line_end = rest
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(bytes.len(), |n| line_start + n + 1);
                let line = &bytes[line_start..line_end];
                let keyword = [(&b"PROGRAM "[..], false), (&b"FUNCTION_BLOCK "[..], true)]
                    .into_iter()
                    .find(|(k, _)| line.starts_with(k));
                if let (Some((keyword, function_block)), false) = (keyword, open) {
                    let name = String::from_utf8_lossy(&line[keyword.len()..])
                        .trim()
                        .to_owned();
                    out.push(Span {
                        name,
                        function_block,
                        start: base + line_start,
                        end: 0,
                    });
                    open = true;
                } else if open
                    && (line.starts_with(b"END_PROGRAM") || line.starts_with(b"END_FUNCTION_BLOCK"))
                {
                    out.last_mut().expect("open POU").end = base + line_end;
                    open = false;
                }
                line_start = line_end;
            }
        }
        base += segment_len(segment);
    }
    ensure!(
        !open,
        "a POU is not closed (no END_PROGRAM / END_FUNCTION_BLOCK)"
    );
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Project working copy
// ---------------------------------------------------------------------------------------

struct Project {
    header: Vec<u8>,
    body: Vec<u8>,
    arith: ArithDef,
    scope: Scope,
    changes: Vec<String>,
    warnings: Vec<String>,
}

fn quoted(name: &str) -> Result<Vec<u8>> {
    ensure!(
        !name.trim().is_empty() && !name.contains(['"', '{', '}', '\u{1}', '\r', '\n']),
        "name {name:?}: empty or contains a quote, brace or line break"
    );
    let (gbk, _, bad) = encoding_rs::GBK.encode(name);
    ensure!(!bad, "name {name:?} has characters outside GBK");
    let mut out = b"\"".to_vec();
    out.extend_from_slice(&gbk);
    out.push(b'"');
    Ok(out)
}

fn r6_index(segments: &[Segment]) -> Result<usize> {
    segments
        .iter()
        .position(|s| matches!(s, Segment::Record(f) if rec_kind(f).0 == "6"))
        .context("no record 6")
}

fn pou_record(segments: &[Segment], pou: &PouView, kind: &str) -> Option<usize> {
    pou.records
        .iter()
        .copied()
        .find(|&n| matches!(&segments[n], Segment::Record(f) if rec_kind(f).0 == kind))
}

/// Number of subprogram instances of the FUNCTION_BLOCK `number` in the programs.
fn instance_count(segments: &[Segment], pous: &[PouView], number: u32) -> usize {
    pous.iter()
        .filter(|p| !p.function_block)
        .flat_map(|p| p.records.iter())
        .filter(|&&n| {
            matches!(&segments[n], Segment::Record(f)
                if rec_kind(f) == ("31".into(), "6".into())
                    && f.len() > 5
                    && int(&f[5], "block instance").is_ok_and(|v| v == i64::from(number)))
        })
        .count()
}

impl Project {
    fn parse(plain: &[u8], arith: &[u8], scope: Scope) -> Result<Project> {
        ensure!(plain.len() > IEC_HEADER, "CtrlPrjSrc.iec is truncated");
        let (header, body) = plain.split_at(IEC_HEADER);
        let arith = ArithDef::parse(arith)?;
        let project = Project {
            header: header.to_vec(),
            body: body.to_vec(),
            arith,
            scope,
            changes: Vec::new(),
            warnings: Vec::new(),
        };
        ensure!(
            render(&project.header, &tokenize(&project.body)?) == plain,
            "CtrlPrjSrc.iec does not round-trip; refusing to edit"
        );
        if scope == Scope::Station {
            let segments = tokenize(&project.body)?;
            let r6 = r6_index(&segments)?;
            if let Segment::Record(f) = &segments[r6] {
                let (v, o) = (
                    int(&f[2], "record 6 field 2")?,
                    int(&f[12], "record 6 field 12")?,
                );
                ensure!(
                    v == i64::from(project.arith.version_id())
                        && o == i64::from(project.arith.opt_version_id()),
                    "record 6 counters ({v}, {o}) differ from ArithID.def ({}, {}); refusing to edit",
                    project.arith.version_id(),
                    project.arith.opt_version_id()
                );
            }
        }
        Ok(project)
    }

    fn plain(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        out.extend_from_slice(&self.body);
        out
    }

    fn segments(&self) -> Result<Vec<Segment>> {
        tokenize(&self.body)
    }

    fn set_segments(&mut self, segments: &[Segment]) {
        self.body = render(&[], segments);
    }

    fn spans(&self) -> Result<Vec<Span>> {
        spans(&self.segments()?)
    }

    fn pou(&self, name: &str) -> Result<(PouView, Span)> {
        let segments = self.segments()?;
        let views = pou_views(&segments)?;
        let spans = spans(&segments)?;
        let at = views
            .iter()
            .position(|p| p.name == name)
            .with_context(|| format!("no program or subprogram named {name}"))?;
        ensure!(
            views.len() == spans.len(),
            "POU scan disagrees with the record scan"
        );
        Ok((views[at].clone(), spans[at].clone()))
    }

    /// One user action that changes arithmetic: both counters + 1.
    /// `opt_only` = optional-version bump: second counter + 1. Library: nothing to do.
    fn bump(&mut self, opt_only: bool) -> Result<u32> {
        if self.scope == Scope::Library {
            return Ok(0);
        }
        let mut segments = self.segments()?;
        let r6 = r6_index(&segments)?;
        let (v, o) = match &segments[r6] {
            Segment::Record(f) => (
                int(&f[2], "record 6 field 2")? as u32,
                int(&f[12], "record 6 field 12")? as u32,
            ),
            _ => unreachable!(),
        };
        let (v, o) = (if opt_only { v } else { v + 1 }, o + 1);
        if let Segment::Record(f) = &mut segments[r6] {
            set(f, 2, v);
            set(f, 12, o);
        }
        self.arith.set_version_id(v);
        self.arith.set_opt_version_id(o);
        self.set_segments(&segments);
        Ok(v)
    }

    fn version(&self) -> Result<u32> {
        if self.scope == Scope::Library {
            return Ok(0);
        }
        let segments = self.segments()?;
        match &segments[r6_index(&segments)?] {
            Segment::Record(f) => Ok(int(&f[2], "record 6 field 2")? as u32),
            _ => unreachable!(),
        }
    }

    /// Marking a POU modified: ChangeVsn = the current VersionID (records 12 fields 14 and, for
    /// an FBD POU, 15). Library files carry 0 there and keep it.
    fn stamp_modified(&mut self, name: &str) -> Result<()> {
        if self.scope == Scope::Library {
            return Ok(());
        }
        let v = self.version()?;
        let mut segments = self.segments()?;
        let views = pou_views(&segments)?;
        let pou = views
            .iter()
            .find(|p| p.name == name)
            .with_context(|| format!("no POU {name}"))?;
        let r11 = pou_record(&segments, pou, "11").context("POU has no record 11")?;
        let fbd = matches!(&segments[r11], Segment::Record(f)
            if f.len() > 1 && int(&f[1], "record 11 type").is_ok_and(|t| t & 0xFF == 1));
        let r12 = pou_record(&segments, pou, "12").context("POU has no record 12")?;
        if let Segment::Record(f) = &mut segments[r12] {
            ensure!(f.len() >= 16, "record 12 of {name} is short");
            set(f, 14, v);
            if fbd {
                set(f, 15, v);
            }
        }
        self.set_segments(&segments);
        Ok(())
    }

    // -- operations ------------------------------------------------------------------

    fn delete_program_raw(&mut self, name: &str) -> Result<()> {
        let (view, span) = self.pou(name)?;
        ensure!(
            !view.function_block,
            "{name} is a subprogram; use delete_subprogram"
        );
        ensure!(
            self.scope == Scope::Station,
            "programs live in the station (DataNN/apu), not in the library"
        );
        let freed = self.arith.remove_program(view.number);
        self.body.drain(span.start..span.end);
        self.changes.push(format!(
            "deleted program {name} (POU {}): {} run units released",
            view.number,
            freed.len()
        ));
        Ok(())
    }

    fn delete_program(&mut self, name: &str) -> Result<()> {
        self.delete_program_raw(name)?;
        self.bump(false)?;
        self.warnings.push(
            "compiled output (structctl.db, eng0000*.prj*) still holds the program until the editor compiles; the task chain is rebuilt then".into(),
        );
        Ok(())
    }

    fn delete_group(&mut self, group: &str, subprogram: bool, delete_members: bool) -> Result<()> {
        let category = if subprogram { SUB_GROUP } else { FBD_GROUP };
        let quoted_name = quoted(group)?;
        let segments = self.segments()?;
        let at = segments
            .iter()
            .position(|s| matches!(s, Segment::Record(f)
                if f.len() == 3 && rec_kind(f) == ("7".into(), category.into()) && f[2] == quoted_name))
            .with_context(|| format!("no group named {group}"))?;
        let views = pou_views(&segments)?;
        let members: Vec<String> = views
            .iter()
            .filter(|p| p.function_block == subprogram)
            .filter(|p| {
                pou_record(&segments, p, "12").is_some_and(
                    |r| matches!(&segments[r], Segment::Record(f) if f.len() > 3 && f[3] == quoted_name),
                )
            })
            .map(|p| p.name.clone())
            .collect();
        ensure!(
            members.is_empty() || delete_members,
            "group {group} still holds {}; the editor deletes them with the group — set delete_members to confirm",
            members.join(", ")
        );
        for member in &members {
            if subprogram {
                self.delete_subprogram_raw(member)?;
            } else {
                self.delete_program_raw(member)?;
            }
        }
        let mut segments = self.segments()?;
        let at = if members.is_empty() {
            at
        } else {
            segments
                .iter()
                .position(|s| matches!(s, Segment::Record(f)
                    if f.len() == 3 && rec_kind(f) == ("7".into(), category.into()) && f[2] == quoted_name))
                .context("group record vanished")?
        };
        segments.remove(at);
        self.set_segments(&segments);
        self.changes.push(format!("deleted group {group}"));
        // Deleting a group: optional-version bump; then a version bump when programs went.
        self.bump(true)?;
        if !members.is_empty() {
            self.bump(false)?;
        }
        Ok(())
    }

    fn validate_new_name(&self, name: &str, subprogram: bool) -> Result<()> {
        let (gbk, _, bad) = encoding_rs::GBK.encode(name);
        ensure!(!bad, "name {name:?} has characters outside GBK");
        ensure!(
            !name.is_empty()
                && gbk.len() <= 16
                && (name.as_bytes()[0].is_ascii_alphabetic() || name.as_bytes()[0] == b'_')
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "name {name:?}: use 1–16 ASCII letters, digits or '_' not starting with a digit (the editor's properties dialog cuts names at 16 characters)"
        );
        ensure!(
            !super::subprogram::RESERVED_WORDS
                .iter()
                .any(|w| w.eq_ignore_ascii_case(name)),
            "name {name:?} is a reserved word"
        );
        let _ = subprogram;
        ensure!(
            !self
                .spans()?
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(name)),
            "a POU named {name} already exists"
        );
        Ok(())
    }

    fn rename_pou(&mut self, from: &str, to: &str) -> Result<()> {
        let (view, span) = self.pou(from)?;
        if view.function_block && self.scope == Scope::Station {
            let segments = self.segments()?;
            let views = pou_views(&segments)?;
            let calls = instance_count(&segments, &views, view.number);
            ensure!(
                calls == 0,
                "subprogram {from} has {calls} instance(s); the editor refuses to rename a called subprogram"
            );
        }
        self.validate_new_name(to, view.function_block)?;
        let keyword = if view.function_block {
            "FUNCTION_BLOCK "
        } else {
            "PROGRAM "
        };
        let (gbk, _, _) = encoding_rs::GBK.encode(to);
        let line_end = self.body[span.start..]
            .iter()
            .position(|b| *b == b'\n')
            .context("no line break after the POU name")?
            + span.start
            + 1;
        let line = &self.body[span.start..line_end];
        let ending = if line.ends_with(b"\r\n") {
            &b"\r\n"[..]
        } else {
            b"\n"
        };
        let mut new_line = keyword.as_bytes().to_vec();
        new_line.extend_from_slice(&gbk);
        new_line.push(b' ');
        new_line.extend_from_slice(ending);
        self.body.splice(span.start..line_end, new_line);
        self.changes.push(format!("renamed {from} to {to}"));
        self.bump(true)?;
        self.stamp_modified(to)?;
        Ok(())
    }

    fn move_program(
        &mut self,
        name: &str,
        to_index: Option<usize>,
        before: Option<&str>,
        after: Option<&str>,
    ) -> Result<()> {
        ensure!(
            self.scope == Scope::Station,
            "programs live in the station, not in the library"
        );
        ensure!(
            usize::from(to_index.is_some())
                + usize::from(before.is_some())
                + usize::from(after.is_some())
                == 1,
            "give exactly one of to_index, before, after"
        );
        let all = self.spans()?;
        let programs: Vec<Span> = all.iter().filter(|s| !s.function_block).cloned().collect();
        let from = programs
            .iter()
            .position(|s| s.name == name)
            .with_context(|| format!("no program named {name}"))?;
        let find = |other: &str| -> Result<usize> {
            ensure!(
                other != name,
                "a program cannot be placed relative to itself"
            );
            programs
                .iter()
                .position(|s| s.name == other)
                .with_context(|| format!("no program named {other}"))
        };
        // Target index in the list *without* the moved program.
        let without: Vec<&Span> = programs.iter().filter(|s| s.name != name).collect();
        let target = if let Some(i) = to_index {
            ensure!(
                i < programs.len(),
                "to_index {i} is out of range 0..{}",
                programs.len()
            );
            i
        } else if let Some(b) = before {
            let at = find(b)?;
            if at > from {
                at - 1
            } else {
                at
            }
        } else {
            let at = find(after.expect("one given"))?;
            if at > from {
                at
            } else {
                at + 1
            }
        };
        ensure!(target <= without.len(), "target position out of range");
        if target == from {
            self.warnings.push(format!(
                "{name} already runs at position {from}; nothing moved"
            ));
            return Ok(());
        }
        let first = programs.first().expect("a program").start;
        let last = programs.last().expect("a program").end;
        ensure!(
            programs.windows(2).all(|w| w[0].end == w[1].start),
            "programs are not contiguous in the file"
        );
        let mut texts: Vec<Vec<u8>> = programs
            .iter()
            .map(|s| self.body[s.start..s.end].to_vec())
            .collect();
        let moved = texts.remove(from);
        texts.insert(target, moved);
        let joined: Vec<u8> = texts.concat();
        self.body.splice(first..last, joined);
        self.changes.push(format!(
            "moved program {name} from position {from} to {target} in the run order"
        ));
        // Resetting the program order: re-chain the task units, then bump the version.
        self.bump(false)?;
        Ok(())
    }

    fn delete_subprogram_raw(&mut self, name: &str) -> Result<()> {
        let (view, span) = self.pou(name)?;
        ensure!(
            view.function_block,
            "{name} is a program; use delete_program"
        );
        let segments = self.segments()?;
        let views = pou_views(&segments)?;
        let calls = instance_count(&segments, &views, view.number);
        ensure!(
            calls == 0,
            "subprogram {name} has {calls} instance(s); the editor refuses to delete a called subprogram (delete the instances first)"
        );
        if self.scope == Scope::Library {
            if let Some(r12) = pou_record(&segments, &view, "12") {
                if let Segment::Record(f) = &segments[r12] {
                    if f.len() > 10 && text(&f[10]) != "-1" {
                        self.warnings.push(format!(
                            "{name} has a subprogram template id ({}); the editor also deletes that template, this offline edit leaves it",
                            text(&f[10])
                        ));
                    }
                }
            }
            self.warnings.push(
                "stations that activated this subprogram keep their own copy; delete it there too (scope station) after removing its instances".into(),
            );
        }
        self.body.drain(span.start..span.end);
        self.changes
            .push(format!("deleted subprogram {name} (POU {})", view.number));
        Ok(())
    }

    fn delete_subprogram(&mut self, name: &str) -> Result<()> {
        self.delete_subprogram_raw(name)?;
        // Unloading a subprogram: bump the version. The library has no counters.
        self.bump(false)?;
        Ok(())
    }

    fn apply(&mut self, op: &StructureOp) -> Result<()> {
        match op {
            StructureOp::DeleteProgram { name } => self.delete_program(name),
            StructureOp::DeleteGroup {
                name,
                subprogram,
                delete_members,
            } => self.delete_group(name, *subprogram, *delete_members),
            StructureOp::RenamePou { from, to } => self.rename_pou(from, to),
            StructureOp::MoveProgram {
                name,
                to_index,
                before,
                after,
            } => self.move_program(name, *to_index, before.as_deref(), after.as_deref()),
            StructureOp::DeleteSubprogram { name } => self.delete_subprogram(name),
        }
    }
}

/// Put a plaintext pair into an order-independent form so two saves of the same state compare
/// equal byte for byte: the editor writes every map in hash order and reverses the order inside
/// a bucket on each load/save ([`ArithDef::sort_like_editor`]), and stamps the save time. This
/// sorts the `ArithID.def` maps by key, sorts each record 15 slot table by block, and blanks the
/// save time (record 6 fields 6 and 7). Block order (the run order) and everything else stay.
pub fn normalize_for_compare(plain: &[u8], arith: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut iec = IecFile::parse(plain)?;
    for segment in &mut iec.segments {
        let Segment::Record(f) = segment else {
            continue;
        };
        match rec_kind(f).0.as_str() {
            "6" if f.len() > 7 => {
                set(f, 6, 0);
                f[7] = b"\"\"".to_vec();
            }
            "15" if f.len() >= 10 && (f.len() - 10).is_multiple_of(3) => {
                let mut triples: Vec<Vec<Vec<u8>>> = f[10..].chunks(3).map(<[_]>::to_vec).collect();
                triples.sort_by_key(|t| int(&t[0], "slot block").unwrap_or(i64::MAX));
                f.truncate(10);
                f.extend(triples.into_iter().flatten());
            }
            _ => {}
        }
    }
    let mut def = ArithDef::parse(arith)?;
    def.task_units.sort_by_key(|l| l.key);
    def.def_units.sort_by_key(|l| l.key);
    def.sections.sort_by_key(|s| s.pou);
    for s in &mut def.sections {
        s.blocks.sort_by_key(|b| b.key);
    }
    if let Some(expansions) = &mut def.expansions {
        expansions.sort_by_key(|e| e.unit);
        for e in expansions {
            e.blocks.sort_by_key(|b| b.key);
        }
    }
    Ok((iec.to_bytes(), def.to_bytes()))
}

/// Apply `spec` to the plaintext pair; pure, nothing is written.
pub fn apply_structure(
    plain: &[u8],
    arith: &[u8],
    scope: Scope,
    spec: &StructureSpec,
) -> Result<StructureOutcome> {
    ensure!(!spec.ops.is_empty(), "spec has no operations");
    let mut project = Project::parse(plain, arith, scope)?;
    for (n, op) in spec.ops.iter().enumerate() {
        project
            .apply(op)
            .with_context(|| format!("operation {} ({op:?})", n + 1))?;
    }
    let plain = project.plain();
    // Self-check: the result still parses and its blocks, slots and links are consistent.
    let document =
        super::iec::parse_document(&plain).context("edited CtrlPrjSrc.iec does not parse")?;
    let segments = tokenize(&plain[IEC_HEADER..])?;
    for pou in pou_views(&segments)? {
        for &n in &pou.records {
            if let Segment::Record(f) = &segments[n] {
                if rec_kind(f) == ("31".into(), "6".into()) {
                    block_info(f)?;
                }
            }
        }
    }
    drop(document);
    if scope == Scope::Station {
        let def = &project.arith;
        let views = pou_views(&segments)?;
        // An empty `(pou, 0 blocks)` stub of a deleted program is how the editor leaves it.
        for s in def.sections.iter().filter(|s| !s.blocks.is_empty()) {
            ensure!(
                views.iter().any(|p| !p.function_block && p.number == s.pou),
                "ArithID.def keeps a section with blocks for program {} that no longer exists",
                s.pou
            );
        }
    }
    let mut warnings = project.warnings;
    warnings.insert(
        0,
        "not yet compared with a vendor editor save (file-format analysis only): open the copy in the algorithm editor, compile, then diff".into(),
    );
    Ok(StructureOutcome {
        plain,
        arith: project.arith.to_bytes(),
        changes: project.changes,
        warnings,
    })
}

#[derive(Debug, Serialize)]
pub struct StructureReport {
    pub source: PathBuf,
    pub location: String,
    pub output: Option<PathBuf>,
    pub changes: Vec<String>,
    pub warnings: Vec<String>,
    pub written_files: Vec<String>,
    pub next_steps: &'static str,
}

/// Apply `spec` to `source/<location>/apu` (`DataNN` = a station, `Cfg` = the subprogram library)
/// and, with `output`, publish a **new** project directory. Preview without it.
pub fn edit_structure(
    source: &Path,
    location: &str,
    spec: &StructureSpec,
    output: Option<&Path>,
) -> Result<StructureReport> {
    let scope = if location == "Cfg" {
        Scope::Library
    } else {
        ensure!(
            location
                .strip_prefix("Data")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())),
            "location must be DataNN or Cfg"
        );
        Scope::Station
    };
    let source = source.canonicalize()?;
    ensure!(
        source.join("ProjectCfg.cfg").is_file(),
        "not a UWin project directory"
    );
    let source_manifest = manifest(&source)?;
    let apu = source.join(location).join("apu");
    let iec_file = read_hashed(&apu.join("CtrlPrjSrc.iec"))?;
    let arith_file = read_hashed(&apu.join("ArithID.def"))?;
    let plain = decode_project_file(&iec_file)?;
    let outcome = apply_structure(&plain, &arith_file, scope, spec)?;
    let edits = apu_file_edits(
        &apu,
        location,
        &iec_file,
        &outcome.plain,
        &arith_file,
        &outcome.arith,
    )?;
    let mut report = StructureReport {
        source: source.clone(),
        location: location.into(),
        output: None,
        changes: outcome.changes,
        warnings: outcome.warnings,
        written_files: edits
            .iter()
            .map(|e| e.0.to_string_lossy().into_owned())
            .collect(),
        next_steps: "open the copy in the UWin algorithm editor, check the program tree, compile (structctl.db and eng0000*.prj are regenerated); download only after review",
    };
    if let Some(output) = output {
        report.output = Some(publish_copy(&source, &source_manifest, &edits, output)?);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arithdef::{Section, UnitList};

    const SEP: char = '\u{1}';

    fn rec(fields: &[&str]) -> String {
        format!("{{{}}}", fields.join(&SEP.to_string()))
    }

    fn program(name: &str, number: u32, group: &str, cycle: u32, first_id: u32) -> String {
        let mut t = format!("PROGRAM {name} \r\n");
        t.push_str(&rec(&[
            "11",
            "65537",
            &number.to_string(),
            "0",
            "0",
            "1.0000",
            &cycle.to_string(),
            "-1",
            "-1",
            "0",
            "0",
            "0",
        ]));
        t.push_str(&rec(&[
            "12",
            "1",
            "0",
            group,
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
            &first_id.to_string(),
            &first_id.to_string(),
        ]));
        t.push_str(&rec(&[
            "23", "0", "\"\"", "15", "5", "0", "0", "\"\"", "15", "11", "130", "18",
        ]));
        t.push_str("(*FBD_Network*)\r\n");
        t.push_str(&format!(
            "{{31{SEP}6{SEP}0{SEP}0{SEP}22{SEP}-1{SEP}1{SEP}0{SEP}\"\"{SEP}-1{SEP}10{SEP}10{SEP}-1{SEP}-1{SEP}-1{SEP}-1{SEP}\"\"{SEP}1{SEP}1{SEP}0{SEP}0{SEP}1{SEP}-1{SEP}5{SEP}1{SEP}\"\"{SEP}0{SEP}0{SEP}0{SEP}-1{SEP}\"\"{SEP}-1{SEP}0{SEP}0}}\r\n"
        ));
        t.push_str(&rec(&[
            "15",
            "1",
            &first_id.to_string(),
            &first_id.to_string(),
            &first_id.to_string(),
            &first_id.to_string(),
            "-1",
            "-1",
            "-1",
            "-1",
            "1",
            &first_id.to_string(),
            &first_id.to_string(),
        ]));
        t.push_str("\r\nVAR_INPUT\r\nEND_VAR\r\n\r\nEND_PROGRAM\r\n");
        t
    }

    fn subprogram(name: &str, number: u32, group: &str) -> String {
        let mut t = format!("FUNCTION_BLOCK {name} \r\n");
        t.push_str(&rec(&[
            "11",
            "2097153",
            &number.to_string(),
            "0",
            "0",
            "1.0000",
            "10",
            "-1",
            "-1",
            "0",
            "0",
            "0",
        ]));
        t.push_str(&rec(&[
            "12",
            "0",
            "0",
            group,
            "\"\"",
            "0",
            "0",
            "0",
            "0",
            "\"\"",
            "-1",
            "0",
            "\"FFFFFFFFFFFFFFFF\"",
            "0",
            "5",
            "5",
        ]));
        t.push_str("\r\nVAR_INPUT\r\nEND_VAR\r\n\r\nEND_FUNCTION_BLOCK\r\n");
        t
    }

    /// Station with subprogram SubA (POU 4, in group `"GS"`), programs P1 (9, group `"G"`),
    /// P2 (10), P3 (11, group `"G"`); P2 holds one instance of SubA.
    fn fixture() -> (Vec<u8>, Vec<u8>) {
        let config = rec(&[
            "6",
            "50",
            "20",
            "11",
            "0",
            "\"\"",
            "1793461345",
            "\"2026-10-31 17:42:49\"",
            "\"\"",
            "\"\"",
            "0",
            "1",
            "30",
            "0",
            "0",
            "1",
            "2",
            "0",
        ]);
        let mut text = format!(
            "\r\nCONFIGURATION X \r\n{config}{}{}{}END_CONFIGURATION\r\n\r\n",
            rec(&["7", "65536", "\"\""]),
            rec(&["7", "65536", "\"G\""]),
            rec(&["7", "2097152", "\"GS\""]),
        );
        text.push_str(&subprogram("SubA", 4, "\"GS\""));
        text.push_str(&program("P1", 9, "\"G\"", 10, 3));
        let mut p2 = program("P2", 10, "\"\"", 20, 4);
        // Make block 1 of P2 an instance of POU 4.
        p2 = p2.replacen(
            &format!("{SEP}22{SEP}-1{SEP}1{SEP}0{SEP}"),
            &format!("{SEP}4{SEP}4{SEP}1{SEP}0{SEP}"),
            1,
        );
        text.push_str(&p2);
        text.push_str(&program("P3", 11, "\"G\"", 10, 5));
        let mut plain = b"4.1.20220317".to_vec();
        plain.resize(IEC_HEADER, 0);
        plain.extend_from_slice(text.as_bytes());

        let mut def = ArithDef::empty();
        def.set_version_id(20);
        def.set_opt_version_id(30);
        let list = |key, unit| UnitList {
            key,
            units: vec![unit],
        };
        def.task_units = vec![list(9, 101), list(10, 102), list(11, 103)];
        def.def_units = vec![list(9, 104), list(10, 105), list(11, 106)];
        def.sections = vec![
            Section {
                pou: 9,
                blocks: vec![list(1, 2)],
            },
            Section {
                pou: 10,
                blocks: vec![list(1, 3)],
            },
            Section {
                pou: 11,
                blocks: vec![list(1, 4)],
            },
        ];
        def.expansions = Some(vec![crate::arithdef::Expansion {
            unit: 3,
            blocks: vec![list(1, 7)],
        }]);
        (plain, def.to_bytes())
    }

    fn run(ops: serde_json::Value) -> Result<StructureOutcome> {
        let (plain, arith) = fixture();
        let spec: StructureSpec = serde_json::from_value(serde_json::json!({ "ops": ops }))?;
        apply_structure(&plain, &arith, Scope::Station, &spec)
    }

    fn names(outcome: &StructureOutcome) -> Vec<String> {
        let segments = tokenize(&outcome.plain[IEC_HEADER..]).unwrap();
        spans(&segments)
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    fn counters(outcome: &StructureOutcome) -> (u32, u32) {
        let def = ArithDef::parse(&outcome.arith).unwrap();
        let segments = tokenize(&outcome.plain[IEC_HEADER..]).unwrap();
        let r6 = r6_index(&segments).unwrap();
        let Segment::Record(f) = &segments[r6] else {
            unreachable!()
        };
        assert_eq!(
            (
                int(&f[2], "").unwrap() as u32,
                int(&f[12], "").unwrap() as u32
            ),
            (def.version_id(), def.opt_version_id()),
            "record 6 and ArithID.def agree"
        );
        (def.version_id(), def.opt_version_id())
    }

    #[test]
    fn the_fixture_round_trips_as_a_whole_file() {
        let (plain, arith) = fixture();
        let report = verify_round_trip(&plain, &arith).unwrap();
        assert_eq!((report.programs, report.function_blocks), (3, 1));
        assert_eq!(report.arith_sections, 3);
    }

    #[test]
    fn deleting_a_program_releases_its_units_and_raises_both_counters_once() {
        let outcome = run(serde_json::json!([{"op": "delete_program", "name": "P2"}])).unwrap();
        assert_eq!(names(&outcome), ["SubA", "P1", "P3"]);
        assert_eq!(counters(&outcome), (21, 31));
        let def = ArithDef::parse(&outcome.arith).unwrap();
        assert!(def.section(10).is_some_and(|s| s.blocks.is_empty()));
        assert!(def.task_units.iter().all(|l| l.key != 10));
        assert!(def.def_units.iter().all(|l| l.key != 10));
        // The instance expansion (keyed by the instance's first unit 3) went with the program.
        assert!(def.expansions.as_ref().unwrap().is_empty());
        assert_eq!(def.lowest_free_unit(), 3);
        assert!(outcome.warnings[0].contains("not yet compared"));
        verify_round_trip(&outcome.plain, &outcome.arith).unwrap();
    }

    #[test]
    fn a_subprogram_with_instances_cannot_be_deleted_or_renamed() {
        assert!(run(serde_json::json!([{"op": "delete_subprogram", "name": "SubA"}])).is_err());
        assert!(
            run(serde_json::json!([{"op": "rename_pou", "from": "SubA", "to": "SubB"}])).is_err()
        );
        let outcome = run(serde_json::json!([
            {"op": "delete_program", "name": "P2"},
            {"op": "delete_subprogram", "name": "SubA"}
        ]))
        .unwrap();
        assert_eq!(names(&outcome), ["P1", "P3"]);
        assert_eq!(counters(&outcome), (22, 32));
    }

    #[test]
    fn deleting_a_group_needs_confirmation_and_counts_like_the_editor() {
        assert!(run(serde_json::json!([{"op": "delete_group", "name": "G"}])).is_err());
        let outcome = run(serde_json::json!([
            {"op": "delete_group", "name": "G", "delete_members": true}
        ]))
        .unwrap();
        assert_eq!(names(&outcome), ["SubA", "P2"]);
        // Deleting an empty group increments the option version alone.
        // Removing programs with it increments both versions.
        assert_eq!(counters(&outcome), (21, 32));
        assert!(!String::from_utf8_lossy(&outcome.plain)
            .contains(&format!("{{7{SEP}65536{SEP}\"G\"}}")));
        let def = ArithDef::parse(&outcome.arith).unwrap();
        assert!(
            def.section(9).is_some_and(|s| s.blocks.is_empty())
                && def.section(11).is_some_and(|s| s.blocks.is_empty())
                && def.section(10).is_some_and(|s| !s.blocks.is_empty())
        );

        // An empty group: only the second counter moves.
        let (plain, arith) = fixture();
        let spec: StructureSpec = serde_json::from_value(serde_json::json!({"ops": [
            {"op": "delete_program", "name": "P1"},
            {"op": "delete_program", "name": "P3"},
            {"op": "delete_group", "name": "G"}
        ]}))
        .unwrap();
        let outcome = apply_structure(&plain, &arith, Scope::Station, &spec).unwrap();
        assert_eq!(counters(&outcome), (22, 33));
    }

    #[test]
    fn rename_bumps_the_second_counter_and_stamps_the_program() {
        let outcome =
            run(serde_json::json!([{"op": "rename_pou", "from": "P1", "to": "Q1"}])).unwrap();
        assert_eq!(names(&outcome), ["SubA", "Q1", "P2", "P3"]);
        assert_eq!(counters(&outcome), (20, 31));
        let segments = tokenize(&outcome.plain[IEC_HEADER..]).unwrap();
        let views = pou_views(&segments).unwrap();
        let q1 = views.iter().find(|p| p.name == "Q1").unwrap();
        let r12 = pou_record(&segments, q1, "12").unwrap();
        let Segment::Record(f) = &segments[r12] else {
            unreachable!()
        };
        assert_eq!((text(&f[14]), text(&f[15])), ("20".into(), "20".into()));
        // Names: duplicates, reserved words, long and odd names are refused.
        for to in ["P2", "p2", "IN", "THIS_NAME_IS_TOO_LONG", "1ab", "a-b", ""] {
            assert!(
                run(serde_json::json!([{"op": "rename_pou", "from": "P1", "to": to}])).is_err(),
                "{to}"
            );
        }
    }

    #[test]
    fn programs_run_in_file_order_and_move_program_reorders_them() {
        let outcome =
            run(serde_json::json!([{"op": "move_program", "name": "P3", "to_index": 0}])).unwrap();
        assert_eq!(names(&outcome), ["SubA", "P3", "P1", "P2"]);
        assert_eq!(counters(&outcome), (21, 31));
        let outcome =
            run(serde_json::json!([{"op": "move_program", "name": "P1", "after": "P3"}])).unwrap();
        assert_eq!(names(&outcome), ["SubA", "P2", "P3", "P1"]);
        let outcome =
            run(serde_json::json!([{"op": "move_program", "name": "P3", "before": "P1"}])).unwrap();
        assert_eq!(names(&outcome), ["SubA", "P3", "P1", "P2"]);
        // Same place: nothing changes, nothing is counted.
        let outcome =
            run(serde_json::json!([{"op": "move_program", "name": "P1", "to_index": 0}])).unwrap();
        assert_eq!(counters(&outcome), (20, 30));
        assert!(run(serde_json::json!([{"op": "move_program", "name": "P1"}])).is_err());
        assert!(
            run(serde_json::json!([{"op": "move_program", "name": "P1", "to_index": 9}])).is_err()
        );
    }

    #[test]
    fn normalizing_makes_two_save_orders_compare_equal() {
        let (plain, arith) = fixture();
        let mut def = ArithDef::parse(&arith).unwrap();
        let normal = normalize_for_compare(&plain, &arith).unwrap();
        def.sort_like_editor();
        def.task_units.reverse();
        def.sections.reverse();
        let shuffled = normalize_for_compare(&plain, &def.to_bytes()).unwrap();
        assert_eq!(normal, shuffled);
        // The save time does not matter either.
        let text = String::from_utf8_lossy(&plain).replace("1793461345", "1793999999");
        let other_time = normalize_for_compare(text.as_bytes(), &arith).unwrap();
        assert_eq!(normal, other_time);
        // A real difference still shows.
        let renamed =
            run(serde_json::json!([{"op": "rename_pou", "from": "P1", "to": "Q1"}])).unwrap();
        assert_ne!(
            normal,
            normalize_for_compare(&renamed.plain, &renamed.arith).unwrap()
        );
    }

    #[test]
    fn the_library_has_no_counters_and_no_programs() {
        let (plain, _) = fixture();
        // Same text as a library: drop programs by deleting them in the station first is not needed;
        // just check scope rules on this file.
        let spec: StructureSpec = serde_json::from_value(
            serde_json::json!({"ops": [{"op": "delete_program", "name": "P1"}]}),
        )
        .unwrap();
        let library_arith = ArithDef::empty().to_bytes();
        assert!(apply_structure(&plain, &library_arith, Scope::Library, &spec).is_err());
    }
}
