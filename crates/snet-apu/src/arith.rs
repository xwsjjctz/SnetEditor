//! `ArithID.def` word layout, shared by the editors ([`crate::edit`], [`crate::modify`]),
//! the compiled-program comparison ([`crate::compiled`]) and the simulator ([`crate::sim`]).
//!
//! Parsing only: nothing here edits or writes. The file is a 0x40-byte header followed by
//! little-endian `u32` words.

use anyhow::{ensure, Context, Result};
use std::collections::{HashMap, HashSet};

/// Bytes before the first word of `ArithID.def`.
pub(crate) const ARITH_HEADER: usize = 0x40;

pub(crate) fn arith_words(bytes: &[u8]) -> Result<Vec<u32>> {
    ensure!(
        bytes.len() >= ARITH_HEADER && (bytes.len() - ARITH_HEADER).is_multiple_of(4),
        "unexpected ArithID.def size"
    );
    Ok(bytes[ARITH_HEADER..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect())
}

/// Program sections of a plain `ArithID.def`: POU number -> block index -> run-unit ids.
pub(crate) fn arith_program_units(bytes: &[u8]) -> Result<HashMap<u32, HashMap<u32, Vec<u32>>>> {
    let table = program_sections(&arith_words(bytes)?)?;
    Ok(table
        .by_pou
        .into_iter()
        .map(|(pou, (_, _, units))| (pou, units))
        .collect())
}

/// `(start word, end word, block -> unit ids)` of a program section.
pub(crate) type Section = (usize, usize, HashMap<u32, Vec<u32>>);

/// Body layout (verified 2026-11-11 on CS01, before and after the editor created an
/// empty program): two program lists `[n][(program, 1, run unit)×n]`, then the section count
/// and that many sections `[program][blocks][(index, units, unit ids…)×blocks]`, then the
/// function-block expansions. A program the editor just created has list entries but no section.
pub(crate) struct SectionTable {
    /// Word holding the section count.
    pub(super) count_at: usize,
    /// First word after the last section (where a new section goes).
    pub(super) end: usize,
    pub(super) by_pou: HashMap<u32, Section>,
}

pub(crate) fn program_sections(words: &[u32]) -> Result<SectionTable> {
    let word = |p: usize| -> Result<u32> {
        words
            .get(p)
            .copied()
            .context("ArithID.def ends inside its program table")
    };
    let mut p = 0;
    let mut programs = Vec::new();
    for _ in 0..2 {
        let n = word(p)? as usize;
        ensure!(
            n <= 1024,
            "ArithID.def program list is implausibly long ({n})"
        );
        let list: Vec<u32> = (0..n).map(|k| word(p + 1 + 3 * k)).collect::<Result<_>>()?;
        programs.push(list.into_iter().collect::<HashSet<_>>());
        p += 1 + 3 * n;
    }
    ensure!(
        programs[0] == programs[1],
        "ArithID.def program lists disagree"
    );
    let count_at = p;
    let count = word(p)? as usize;
    ensure!(
        count <= 1024,
        "ArithID.def section count is implausible ({count})"
    );
    p += 1;
    let mut by_pou = HashMap::new();
    for _ in 0..count {
        let start = p;
        let pou = word(p)?;
        let blocks = word(p + 1)? as usize;
        p += 2;
        let mut units = HashMap::new();
        for _ in 0..blocks {
            let index = word(p)?;
            let n = word(p + 1)? as usize;
            ensure!(
                n <= 64,
                "ArithID.def section {pou}: block {index} has {n} run units"
            );
            let ids = words
                .get(p + 2..p + 2 + n)
                .context("ArithID.def ends inside a section")?;
            ensure!(
                units.insert(index, ids.to_vec()).is_none(),
                "ArithID.def section {pou} lists block {index} twice"
            );
            p += 2 + n;
        }
        ensure!(
            by_pou.insert(pou, (start, p, units)).is_none(),
            "ArithID.def has two sections for program {pou}"
        );
    }
    Ok(SectionTable {
        count_at,
        end: p,
        by_pou,
    })
}

pub(crate) fn find_section(
    words: &[u32],
    pou_number: u32,
    blocks: &HashSet<u32>,
) -> Result<Option<Section>> {
    let Some(section) = program_sections(words)?.by_pou.remove(&pou_number) else {
        return Ok(None);
    };
    let listed: HashSet<u32> = section.2.keys().copied().collect();
    ensure!(
        &listed == blocks,
        "ArithID.def section of program {pou_number} lists blocks {listed:?}, CtrlPrjSrc.iec has {blocks:?}"
    );
    Ok(Some(section))
}

pub(crate) fn parse_entries(
    words: &[u32],
    mut p: usize,
    blocks: &HashSet<u32>,
) -> Option<(usize, HashMap<u32, Vec<u32>>)> {
    let mut units = HashMap::new();
    for _ in 0..blocks.len() {
        let index = *words.get(p)?;
        let n = *words.get(p + 1)? as usize;
        if !blocks.contains(&index) || units.contains_key(&index) || n > 64 {
            return None;
        }
        units.insert(index, words.get(p + 2..p + 2 + n)?.to_vec());
        p += 2 + n;
    }
    Some((p, units))
}
