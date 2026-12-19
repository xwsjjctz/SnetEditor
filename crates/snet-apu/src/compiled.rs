//! Does the compiled run-unit table (`DataNN/rdb/structctl.db`) still match the source
//! (`CtrlPrjSrc.iec`)? Read-only; see local notes §10.
//!
//! - `ArithID.def` program sections give each block its run units (1-based ids).
//! - `structctl.db`: `+4 u32` record count, records of 136 bytes at the end of the file;
//!   record `+0 u16` = run unit − 1 (records can have gaps), `+4 u16 prev / u16 next` record
//!   of the same block (0xFFFF = none), then 8 pin slots of 16 bytes:
//!   `u8 used, u8 output, u8, u8 | i32 reference | f64 constant`.
//! - A block's pins (inputs incl. EN, then outputs, as in the source) fill the slots of its
//!   units in order, 8 per unit.
//! - A constant input compiles to reference −1 with the value; a record-point / local pin to
//!   the same reference as the source; a linked input to `0x2000_0000 + record × 64 + offset`,
//!   where `record` is the source block's first unit.
//!
//! Verified on CS01 (149 program blocks, 54 links) and CS02
//! (201 blocks, 73 links): zero differences right after a compile. Function-block bodies
//! (`FUNCTION_BLOCK` POUs) are not compared; their instances inside programs are.

use super::iec::{ApuDocument, ApuPinKind, ApuPouKind};
use anyhow::{ensure, Result};
use serde::Serialize;
use std::collections::HashMap;

const RECORD: usize = 136;
const SLOTS: usize = 8;
const LINK_BASE: u32 = 0x2000_0000;

#[derive(Clone, Debug, Default, Serialize)]
pub struct CompiledComparison {
    pub blocks: usize,
    pub pins: usize,
    pub links: usize,
    /// Each difference, e.g. `PRG_FLOW #48 ALGFX input 3: source 3600, compiled 360`.
    pub differences: Vec<String>,
}

struct StructCtl<'a> {
    bytes: &'a [u8],
    by_record: HashMap<u16, usize>,
}

#[derive(Clone, Copy)]
struct Slot {
    reference: i32,
    value: f64,
}

impl<'a> StructCtl<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        ensure!(bytes.len() >= 8, "structctl.db is too short");
        let count = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        ensure!(
            count * RECORD <= bytes.len(),
            "structctl.db holds fewer than its {count} records"
        );
        let base = bytes.len() - count * RECORD;
        let by_record = (0..count)
            .map(|i| {
                let at = base + i * RECORD;
                (u16::from_le_bytes([bytes[at], bytes[at + 1]]), at)
            })
            .collect();
        Ok(Self { bytes, by_record })
    }

    /// Pin slots of the given run units (1-based ids), in order; `None` if a unit has no record.
    fn slots(&self, units: &[u32]) -> Result<Vec<Slot>, u32> {
        let mut out = Vec::with_capacity(units.len() * SLOTS);
        for &unit in units {
            let at = u16::try_from(unit.wrapping_sub(1))
                .ok()
                .and_then(|record| self.by_record.get(&record))
                .copied()
                .ok_or(unit)?;
            for slot in 0..SLOTS {
                let q = at + 8 + slot * 16;
                out.push(Slot {
                    reference: i32::from_le_bytes(self.bytes[q + 4..q + 8].try_into().unwrap()),
                    value: f64::from_le_bytes(self.bytes[q + 8..q + 16].try_into().unwrap()),
                });
            }
        }
        Ok(out)
    }
}

fn same_value(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * a.abs().max(b.abs()).max(1.0)
}

/// Compare every program block of `document` with its compiled run units.
pub fn compare(
    document: &ApuDocument,
    arith: &[u8],
    structctl: &[u8],
) -> Result<CompiledComparison> {
    let sections = super::arith::arith_program_units(arith)?;
    let table = StructCtl::parse(structctl)?;
    let mut result = CompiledComparison::default();
    let mut diff = |text: String| result.differences.push(text);
    let (mut blocks, mut pins, mut links) = (0, 0, 0);
    for pou in &document.pous {
        if pou.kind != ApuPouKind::Program || pou.blocks.is_empty() {
            continue;
        }
        let Some(section) = sections.get(&pou.number) else {
            diff(format!(
                "{}: {} blocks but no ArithID.def section (not compiled)",
                pou.name,
                pou.blocks.len()
            ));
            continue;
        };
        // First unit's record of every block, for link targets.
        let mut first_record = HashMap::new();
        let mut slots_of = HashMap::new();
        for block in &pou.blocks {
            let name = format!(
                "{} #{} {}",
                pou.name,
                block.index,
                block.type_name.as_deref().unwrap_or("?")
            );
            let Some(units) = section.get(&block.index) else {
                diff(format!("{name}: no run units in ArithID.def"));
                continue;
            };
            let slots = match table.slots(units) {
                Ok(slots) => slots,
                Err(unit) => {
                    diff(format!(
                        "{name}: run unit {unit} has no structctl.db record (compile needed)"
                    ));
                    continue;
                }
            };
            if let Some(&first) = units.first() {
                first_record.insert(block.index, first - 1);
            }
            blocks += 1;
            let source = block
                .inputs
                .iter()
                .map(|p| ("input", p))
                .chain(block.outputs.iter().map(|p| ("output", p)));
            for (i, (side, pin)) in source.enumerate() {
                let Some(slot) = slots.get(i) else {
                    diff(format!(
                        "{name}: pin {i} has no compiled slot ({} units)",
                        units.len()
                    ));
                    break;
                };
                match pin.kind {
                    ApuPinKind::Constant => {
                        let value = pin.value.unwrap_or(0.0);
                        pins += 1;
                        if slot.reference != -1 || !same_value(value, slot.value) {
                            diff(format!(
                                "{name} {side} {i}: source constant {value}, compiled {}",
                                if slot.reference == -1 {
                                    slot.value.to_string()
                                } else {
                                    format!("reference {}", slot.reference)
                                }
                            ));
                        }
                    }
                    ApuPinKind::RecordPoint | ApuPinKind::LocalVariable => {
                        pins += 1;
                        if i64::from(slot.reference) != pin.reference {
                            diff(format!(
                                "{name} {side} {i}: source {} {}, compiled reference {}",
                                pin.kind.label(),
                                pin.reference,
                                slot.reference
                            ));
                        }
                    }
                    // ST-compiled wiring (kind 11); its compiled encoding is not mapped yet.
                    ApuPinKind::BlockOutput | ApuPinKind::Unconnected | ApuPinKind::Unknown => {}
                }
            }
            slots_of.insert(block.index, slots);
        }
        for link in &pou.links {
            let (Some(slots), Some(&source)) = (
                slots_of.get(&link.target_block),
                first_record.get(&link.source_block),
            ) else {
                continue;
            };
            links += 1;
            let compiled = slots
                .get(usize::from(link.target_pin))
                .map(|s| s.reference as u32);
            let record = compiled
                .filter(|&r| r >= LINK_BASE)
                .map(|r| (r - LINK_BASE) >> 6);
            if record != Some(source) {
                diff(format!(
                    "{} link {}: #{} -> #{} pin {}, compiled reference {} does not point at #{}",
                    pou.name,
                    link.id,
                    link.source_block,
                    link.target_block,
                    link.target_pin,
                    compiled.map_or_else(|| "none".into(), |r| format!("0x{r:08X}")),
                    link.source_block
                ));
            }
        }
    }
    result.blocks = blocks;
    result.pins = pins;
    result.links = links;
    Ok(result)
}
