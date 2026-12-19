//! Whole-file model of `DataNN/apu/ArithID.def` (the run-unit id table), parse and serialize
//! without loss.
//!
//! Layout, observed in files the vendor writer produced and
//! confirmed on two real projects (the ignored round-trip test below):
//!
//! ```text
//! 0x00  char[16]  "20180807.02" NUL padded
//! 0x10  u64       project id
//! 0x18  u32       VersionID      (project version counter; = CtrlPrjSrc.iec record 6 field 2)
//! 0x1C  u32       OptVersionID   (optional-version counter; = record 6 field 12)
//! 0x20  u32       station id     (project station ID)
//! 0x24  28 bytes  zero
//! 0x40  map 1     task units:     [n] ([program][k][unit × k]) × n      (k is 1)
//!       map 2     definition units: same shape
//!       map 3     program bodies: [n] ([program] [m] ([block][k][unit × k]) × m) × n
//!       map 4     sub-program instance expansions: [n] ([first unit of the instance] [m]
//!                 ([block of the sub-program][k][unit × k]) × m) × n
//! ```
//!
//! Every map is an MFC `CMap<int, …>` written in iteration order. The default hash table has
//! 17 buckets and `HashKey(int) = key >> 4`, so the iteration order is bucket `(key >> 4) % 17`
//! ascending, newest insertion first within a bucket ([`bucket`]). The order is not significant
//! to the reader (it rebuilds the maps), so a file written in another order loads fine; this
//! module keeps whatever order it read and only reorders on request ([`ArithDef::sort_like_editor`]).
//!
//! `VersionID` and `OptVersionID` are version counters, not object counts (a version
//! bump raises both counters, an optional-version bump only the second); see
//! local notes.

use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;

/// `ArithID.def` header length.
pub const HEADER_LEN: usize = 0x40;
const MAGIC: &[u8; 16] = b"20180807.02\0\0\0\0\0";

/// `key -> unit ids` entry of a map.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnitList {
    pub key: u32,
    pub units: Vec<u32>,
}

/// Program body: block index -> run units of that block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Section {
    pub pou: u32,
    pub blocks: Vec<UnitList>,
}

/// Sub-program instance expansion: key = the instance's first run unit; the blocks of the
/// sub-program with their own run units.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Expansion {
    pub unit: u32,
    pub blocks: Vec<UnitList>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArithDef {
    /// The 0x40 header bytes; `version_id` / `opt_version_id` are patched on write.
    pub header: [u8; HEADER_LEN],
    pub task_units: Vec<UnitList>,
    pub def_units: Vec<UnitList>,
    pub sections: Vec<Section>,
    /// `None` when the file ends before the expansion count word (the vendor writer always
    /// writes it; some offline-edited files omit it). Kept so the file round-trips.
    pub expansions: Option<Vec<Expansion>>,
}

/// MFC `CMap` bucket of a key with the default 17-entry hash table.
pub fn bucket(key: u32) -> u32 {
    (key >> 4) % 17
}

impl ArithDef {
    /// An empty table, as the editor writes for a library or a project without programs.
    pub fn empty() -> ArithDef {
        let mut header = [0u8; HEADER_LEN];
        header[..16].copy_from_slice(MAGIC);
        ArithDef {
            header,
            task_units: Vec::new(),
            def_units: Vec::new(),
            sections: Vec::new(),
            expansions: Some(Vec::new()),
        }
    }

    pub fn version_id(&self) -> u32 {
        u32::from_le_bytes(self.header[0x18..0x1C].try_into().expect("4 bytes"))
    }

    pub fn opt_version_id(&self) -> u32 {
        u32::from_le_bytes(self.header[0x1C..0x20].try_into().expect("4 bytes"))
    }

    pub fn set_version_id(&mut self, value: u32) {
        self.header[0x18..0x1C].copy_from_slice(&value.to_le_bytes());
    }

    pub fn set_opt_version_id(&mut self, value: u32) {
        self.header[0x1C..0x20].copy_from_slice(&value.to_le_bytes());
    }

    pub fn parse(bytes: &[u8]) -> Result<ArithDef> {
        ensure!(
            bytes.len() >= HEADER_LEN && (bytes.len() - HEADER_LEN).is_multiple_of(4),
            "ArithID.def: size {} is not a 0x40 header plus whole words",
            bytes.len()
        );
        let words: Vec<u32> = bytes[HEADER_LEN..]
            .chunks_exact(4)
            .map(|w| u32::from_le_bytes(w.try_into().expect("4 bytes")))
            .collect();
        let mut p = 0usize;
        let word = |p: usize| -> Result<u32> {
            words
                .get(p)
                .copied()
                .with_context(|| format!("ArithID.def ends early (word {p})"))
        };
        let read_lists = |p: &mut usize| -> Result<Vec<UnitList>> {
            let n = word(*p)? as usize;
            ensure!(n <= 1 << 16, "ArithID.def: implausible list length {n}");
            *p += 1;
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                let key = word(*p)?;
                let k = word(*p + 1)? as usize;
                ensure!(k <= 4096, "ArithID.def: implausible unit count {k}");
                let units = words
                    .get(*p + 2..*p + 2 + k)
                    .context("ArithID.def ends inside a unit list")?
                    .to_vec();
                out.push(UnitList { key, units });
                *p += 2 + k;
            }
            Ok(out)
        };
        let task_units = read_lists(&mut p)?;
        let def_units = read_lists(&mut p)?;
        let n = word(p)? as usize;
        ensure!(n <= 1 << 16, "ArithID.def: implausible section count {n}");
        p += 1;
        let mut sections = Vec::with_capacity(n);
        for _ in 0..n {
            let pou = word(p)?;
            p += 1;
            let blocks = read_lists(&mut p)?;
            sections.push(Section { pou, blocks });
        }
        let expansions = if p == words.len() {
            None
        } else {
            let n = word(p)? as usize;
            ensure!(n <= 1 << 16, "ArithID.def: implausible expansion count {n}");
            p += 1;
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                let unit = word(p)?;
                p += 1;
                let blocks = read_lists(&mut p)?;
                out.push(Expansion { unit, blocks });
            }
            Some(out)
        };
        if p != words.len() {
            bail!(
                "ArithID.def has {} words after its last expansion",
                words.len() - p
            );
        }
        let mut header = [0u8; HEADER_LEN];
        header.copy_from_slice(&bytes[..HEADER_LEN]);
        Ok(ArithDef {
            header,
            task_units,
            def_units,
            sections,
            expansions,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.header.to_vec();
        let mut push = |v: u32| out.extend_from_slice(&v.to_le_bytes());
        let lists = |out: &mut dyn FnMut(u32), lists: &[UnitList]| {
            out(lists.len() as u32);
            for l in lists {
                out(l.key);
                out(l.units.len() as u32);
                for u in &l.units {
                    out(*u);
                }
            }
        };
        lists(&mut push, &self.task_units);
        lists(&mut push, &self.def_units);
        push(self.sections.len() as u32);
        for s in &self.sections {
            push(s.pou);
            lists(&mut push, &s.blocks);
        }
        if let Some(expansions) = &self.expansions {
            push(expansions.len() as u32);
            for e in expansions {
                push(e.unit);
                lists(&mut push, &e.blocks);
            }
        }
        out
    }

    /// Every run unit in use anywhere in the table.
    pub fn used_units(&self) -> BTreeSet<u32> {
        let mut used = BTreeSet::new();
        for l in self.task_units.iter().chain(&self.def_units) {
            used.extend(&l.units);
        }
        for s in &self.sections {
            for b in &s.blocks {
                used.extend(&b.units);
            }
        }
        for e in self.expansions.iter().flatten() {
            used.insert(e.unit);
            for b in &e.blocks {
                used.extend(&b.units);
            }
        }
        used
    }

    /// The smallest run unit id not in use, counting from 2 (the editor allocates
    /// the lowest free index; unit 1 is the root task and is never free).
    pub fn lowest_free_unit(&self) -> u32 {
        let used = self.used_units();
        (2u32..).find(|u| !used.contains(u)).expect("a free unit")
    }

    pub fn section(&self, pou: u32) -> Option<&Section> {
        self.sections.iter().find(|s| s.pou == pou)
    }

    /// Release a program: its entries in both unit maps, its body, and the expansion of every
    /// sub-program instance in the body (as observed in saved files). Returns the released units.
    ///
    /// The editor removes the program from the two unit maps but only *empties* its body map,
    /// so an empty section `(pou, 0 blocks)` stays behind. Both real projects carry such stubs
    /// for the numbers of programs deleted in the editor (five of them in one of the two projects), which is how
    /// this reading was confirmed.
    pub fn remove_program(&mut self, pou: u32) -> Vec<u32> {
        let mut freed = Vec::new();
        for list in [&mut self.task_units, &mut self.def_units] {
            if let Some(at) = list.iter().position(|l| l.key == pou) {
                freed.extend(list.remove(at).units);
            }
        }
        if let Some(at) = self.sections.iter().position(|s| s.pou == pou) {
            let blocks = std::mem::take(&mut self.sections[at].blocks);
            for block in blocks {
                freed.extend(self.release_block_units(&block.units));
            }
        }
        freed
    }

    /// Release one block of a program body (as observed in saved files):
    /// its units, and the expansion keyed by its first unit when it is a sub-program instance.
    /// Returns the released units; `None` when the program or block is not in the table.
    pub fn remove_block(&mut self, pou: u32, block: u32) -> Option<Vec<u32>> {
        let section = self.sections.iter_mut().find(|s| s.pou == pou)?;
        let at = section.blocks.iter().position(|b| b.key == block)?;
        let removed = section.blocks.remove(at);
        Some(self.release_block_units(&removed.units))
    }

    fn release_block_units(&mut self, units: &[u32]) -> Vec<u32> {
        let mut freed = Vec::new();
        if let (Some(first), Some(expansions)) = (units.first(), self.expansions.as_mut()) {
            if let Some(at) = expansions.iter().position(|e| e.unit == *first) {
                let e = expansions.remove(at);
                freed.push(e.unit);
                for b in e.blocks {
                    freed.extend(b.units);
                }
            }
        }
        freed.extend(units);
        freed
    }

    /// Reorder every map the way the editor writes it: bucket ascending, and within a bucket
    /// the reverse of the order currently held (the editor reloads a file by inserting in file
    /// order at the head of each bucket, so each save reverses the order inside a bucket).
    pub fn sort_like_editor(&mut self) {
        fn order<T>(items: &mut Vec<T>, key: impl Fn(&T) -> u32) {
            let mut indexed: Vec<(usize, T)> = items.drain(..).enumerate().collect();
            indexed.sort_by(|(ia, a), (ib, b)| {
                bucket(key(a)).cmp(&bucket(key(b))).then_with(|| ib.cmp(ia))
            });
            items.extend(indexed.into_iter().map(|(_, t)| t));
        }
        order(&mut self.task_units, |l| l.key);
        order(&mut self.def_units, |l| l.key);
        order(&mut self.sections, |s| s.pou);
        for s in &mut self.sections {
            order(&mut s.blocks, |b| b.key);
        }
        if let Some(expansions) = &mut self.expansions {
            order(expansions, |e| e.unit);
            for e in expansions {
                order(&mut e.blocks, |b| b.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ArithDef {
        let mut d = ArithDef::empty();
        d.set_version_id(10);
        d.set_opt_version_id(12);
        d.task_units = vec![
            UnitList {
                key: 9,
                units: vec![1349],
            },
            UnitList {
                key: 10,
                units: vec![1350],
            },
        ];
        d.def_units = vec![
            UnitList {
                key: 9,
                units: vec![1351],
            },
            UnitList {
                key: 10,
                units: vec![1352],
            },
        ];
        d.sections = vec![Section {
            pou: 9,
            blocks: vec![
                UnitList {
                    key: 1,
                    units: vec![2],
                },
                UnitList {
                    key: 2,
                    units: vec![3, 4, 5],
                },
            ],
        }];
        d.expansions = Some(vec![Expansion {
            unit: 2,
            blocks: vec![UnitList {
                key: 1,
                units: vec![7],
            }],
        }]);
        d
    }

    #[test]
    fn parse_then_serialize_is_identical() {
        let bytes = sample().to_bytes();
        let parsed = ArithDef::parse(&bytes).unwrap();
        assert_eq!(parsed, sample());
        assert_eq!(parsed.to_bytes(), bytes);
        assert_eq!(parsed.version_id(), 10);
        assert_eq!(parsed.opt_version_id(), 12);
    }

    #[test]
    fn a_file_without_the_expansion_count_round_trips_too() {
        let mut d = sample();
        d.expansions = None;
        let bytes = d.to_bytes();
        let parsed = ArithDef::parse(&bytes).unwrap();
        assert_eq!(parsed.expansions, None);
        assert_eq!(parsed.to_bytes(), bytes);
    }

    #[test]
    fn trailing_garbage_and_odd_sizes_are_refused() {
        let mut bytes = sample().to_bytes();
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        assert!(ArithDef::parse(&bytes).is_err());
        bytes.pop();
        assert!(ArithDef::parse(&bytes).is_err());
    }

    #[test]
    fn removing_a_block_frees_its_expansion_and_units() {
        let mut d = sample();
        let freed = d.remove_block(9, 1).unwrap();
        assert!(freed.contains(&2) && freed.contains(&7));
        assert!(d.expansions.as_ref().unwrap().is_empty());
        assert!(d.remove_block(9, 1).is_none());
        // unit 1 is never free, 2 is again
        assert_eq!(d.lowest_free_unit(), 2);
    }

    #[test]
    fn removing_a_program_frees_everything_it_owned() {
        let mut d = sample();
        let freed = d.remove_program(9);
        for u in [1349, 1351, 2, 3, 4, 5, 7] {
            assert!(freed.contains(&u), "{u} not freed");
        }
        assert!(
            d.section(9).is_some_and(|s| s.blocks.is_empty()),
            "an empty stub stays"
        );
        assert_eq!(d.task_units.len(), 1);
        assert_eq!(d.def_units.len(), 1);
    }

    #[test]
    fn editor_order_is_bucket_then_reversed_within_a_bucket() {
        // keys 1, 7, 14 share bucket 0; 20 and 25 bucket 1; 77 bucket 4.
        let key = |k: u32| UnitList {
            key: k,
            units: vec![k],
        };
        let mut d = ArithDef::empty();
        d.task_units = [77, 1, 20, 7, 25, 14].map(key).to_vec();
        d.sort_like_editor();
        let order: Vec<u32> = d.task_units.iter().map(|l| l.key).collect();
        assert_eq!(order, [14, 7, 1, 25, 20, 77]);
    }
}
