//! Offline evaluator for FBD programs (`snet apu sim`), read-only.
//!
//! It runs the parsed programs cycle by cycle against a scripted set of record-point values and
//! reports the values you ask to watch — enough to check the logic *around* the controllers
//! (selectors, ratios, clamps, alarms, filters, motor / valve command logic) without the vendor
//! editor's simulator.
//!
//! **What is modelled.** Every block whose behaviour the vendor documents (`Dodef_0.sfb` /
//! `算法管理器.chm`): `MOVE`, `ALGFX`, `AND6`, `OR6`, `MULADD`, `MUX5`, `CMPR`, `TON`, `DELAY`,
//! `SUMX`, `LTCH`, `AVLMT`, `DVDRV` (the paths the project uses, see [`dvdrv`]), `PID1` (see [`pid`]) and **function-block
//! instances** such as `MotorA` / `ValveD` / `TPr`, which run their body blocks with their own
//! variables. The semantics are the ones written in those texts, including the defaults of
//! unconnected pins (`AND6` 1, `MUX5` SEL 1, everything else 0).
//!
//! **What is not.** Any block outside that list. Its outputs are
//! *unknown* (`NaN`) and propagate: a value that depends on one shows as `?`. Nothing is guessed.
//!
//! **Execution order.** Programs run in the order of their run units in `ArithID.def`
//! (verified against the vendor simulation, 2026-11-13: `PRG001` before `PRG_CALC_2_6`),
//! blocks inside a program likewise (verified too: `MULADD #125` before `MUX5 #124` in `PRG001`); a block that reads a source
//! running later in the cycle sees the previous cycle's value. `OrderMode::Index` uses block
//! numbers instead. The order *inside a function block* is not known: see [`FbOrder`]. A program
//! with period `n` base cycles runs on every `n`-th base cycle.
//!
//! **DELAY.** The vendor texts disagree: the block library says `Q1` is "the value of the
//! previous cycle", the help page labels `Q1` the "current cycle value". Settled against the
//! vendor's own single-cycle simulation (2026-11-13, CALC: 0.476 / 0.929 / 1.361): the help page
//! is right. [`DelayMode::Current`] (default) makes `Q1` the input seen when the block last ran,
//! so a reader that runs before the `DELAY` gets last cycle's value — the usual first-order filter
//! `y(n) = a·x + (1-a)·y(n-1)`. [`DelayMode::Previous`] (one more cycle of lag) is ruled out and
//! kept only for comparison.
//!
//! Record points not set by the scenario and never written start at 0; the result lists the ones
//! that were read in that state, so a silent 0 cannot pass for data.

use super::analysis::TagMap;
use super::arith::{arith_program_units, arith_words, parse_entries};
use super::{
    ApuBlock, ApuDocument, ApuPin, ApuPinDirection, ApuPinKind, ApuPou, ApuPouKind, ApuVariable,
};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};

// Stable block-type ids of the vendor library (`Dodef_0.sfb`).
pub(crate) const AND6: u32 = 1;
pub(crate) const OR6: u32 = 3;
const MOVE: u32 = 22;
pub(crate) const CMPR: u32 = 56;
const MULADD: u32 = 63;
const MUX5: u32 = 72;
const DELAY: u32 = 73;
/// `条件功能` (IF): what the editor compiles an ST `IF`/`ELSE` into.
const COND: u32 = 90;
pub(crate) const LTCH: u32 = 105;
pub(crate) const TON: u32 = 112;
const PID1: u32 = 168;
const DVDRV: u32 = 169;
const ALGFX: u32 = 193;
const SUMX: u32 = 194;
pub(crate) const AVLMT: u32 = 197;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderMode {
    /// Run units of `ArithID.def` (falls back to block numbers when a program has none).
    Unit,
    /// Block numbers.
    Index,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DelayMode {
    /// `Q1` = the input of the current execution (help page table). Default, verified.
    Current,
    /// `Q1` = the input of the previous execution (block library text). Ruled out.
    Previous,
}

/// Order in which the blocks *inside a function block* run. The program level order is the
/// ascending run unit (verified), but that does not carry over: in a `MotorA` expansion the units
/// ascend as `DVDRV, TON, …, OR(OP_TEMP), AND…`, which is not a data-flow order. What the vendor
/// simulation showed (2026-11-13, `V0305`): the start command (`OP_TEMP`) reaches `DVDRV` in the
/// same cycle and `ERR` follows `DS` in the same cycle — upstream blocks run first. Both
/// `File` and `List` satisfy that; they differ in when `CL_TEMP` (the stop command) is computed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FbOrder {
    /// Block numbers (ascending). No evidence for it; kept for comparison.
    Number,
    /// The order the blocks are saved in the function block's `CtrlPrjSrc.iec` definition.
    File,
    /// The order the blocks are listed in the first expansion list of `ArithID.def`.
    List,
    /// Ascending run unit of the first expansion list (contradicted by the vendor simulation).
    UnitAscending,
    /// Descending run unit of the first expansion list (contradicted by the vendor simulation).
    UnitDescending,
}

/// How `DVDRV`'s `DOT` (drive timeout) is counted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DotUnit {
    /// Executions of the block (like `TON`'s PT). Ruled out by the vendor simulation.
    Cycles,
    /// Seconds (the project's own comment says so). Verified against the vendor simulation:
    /// `DOT = 3` at a 0.5 s period times out on the 6th execution after the trigger.
    Seconds,
}

/// Execution order taken from `ArithID.def`.
#[derive(Clone, Debug, Default)]
pub struct UnitOrder {
    /// POU number -> run unit of the program itself.
    pub programs: HashMap<u32, u32>,
    /// POU number -> block index -> first run unit.
    pub blocks: HashMap<u32, HashMap<u32, u32>>,
    words: Vec<u32>,
}

impl UnitOrder {
    /// Parse a plain `ArithID.def`.
    pub fn parse(arith: &[u8]) -> Result<Self> {
        let words = arith_words(arith)?;
        let count = *words.first().context("ArithID.def has no program list")? as usize;
        ensure!(
            count <= 1024,
            "ArithID.def program list is implausibly long"
        );
        let mut programs = HashMap::new();
        for k in 0..count {
            let at = 1 + 3 * k;
            let (Some(pou), Some(unit)) = (words.get(at), words.get(at + 2)) else {
                bail!("ArithID.def ends inside its program list");
            };
            programs.insert(*pou, *unit);
        }
        let blocks = arith_program_units(arith)?
            .into_iter()
            .map(|(pou, by_block)| {
                (
                    pou,
                    by_block
                        .into_iter()
                        .filter_map(|(block, units)| Some((block, *units.iter().min()?)))
                        .collect(),
                )
            })
            .collect();
        Ok(Self {
            programs,
            blocks,
            words,
        })
    }

    /// The blocks of a function block in the order its first expansion list names them.
    fn function_block_list(&self, fb: &ApuPou) -> Option<Vec<u32>> {
        let set: HashSet<u32> = fb.blocks.iter().map(|b| b.index).collect();
        if set.is_empty() {
            return None;
        }
        'start: for k in 0..self.words.len() {
            if self.words[k] as usize != set.len() {
                continue;
            }
            let mut at = k + 1;
            let mut order = Vec::with_capacity(set.len());
            for _ in 0..set.len() {
                let (Some(&index), Some(&count)) = (self.words.get(at), self.words.get(at + 1))
                else {
                    continue 'start;
                };
                if !set.contains(&index) || order.contains(&index) || !(1..=64).contains(&count) {
                    continue 'start;
                }
                order.push(index);
                at += 2 + count as usize;
            }
            return Some(order);
        }
        None
    }

    /// First run unit of every block of a function block, from its first expansion list.
    fn function_block_units(&self, fb: &ApuPou) -> Option<HashMap<u32, u32>> {
        let set: HashSet<u32> = fb.blocks.iter().map(|b| b.index).collect();
        if set.is_empty() {
            return None;
        }
        (0..self.words.len())
            .filter(|&k| self.words[k] as usize == set.len())
            .find_map(|k| parse_entries(&self.words, k + 1, &set))
            .map(|(_, units)| {
                units
                    .into_iter()
                    .filter_map(|(block, ids)| Some((block, *ids.iter().min()?)))
                    .collect()
            })
    }
}

/// A point value set at a given base cycle (applied before that cycle runs).
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub tick: u64,
    pub point: u32,
    pub value: f64,
}

/// Something to record at every sample.
#[derive(Clone, Debug)]
pub enum Watch {
    Point(u32),
    /// Output `out` (1-based) of block `#block` in program `pou`.
    BlockOut {
        pou: String,
        block: u32,
        out: u32,
    },
    /// Value input `pin` (1-based, EN = 1) of block `#block` in program `pou` had the last time the
    /// block ran — i.e. what the block saw, not what the source holds now.
    BlockIn {
        pou: String,
        block: u32,
        pin: u32,
    },
    /// A variable (`VAR_INPUT`, `VAR_TEMP` or `VAR_OUTPUT`) of the function-block instance `#block`
    /// of program `pou`.
    Variable {
        pou: String,
        block: u32,
        name: String,
    },
}

/// A first-order process: `output` follows `gain * input + bias` with a lag `tau_s` after a dead time
/// `delay_s` (a valve opening moving a flow, say). It runs after the programs of every base cycle and
/// writes the `output` record point, so the next cycle's programs read it like a field signal.
#[derive(Clone, Debug)]
pub struct Plant {
    pub output: u32,
    pub input: u32,
    pub gain: f64,
    pub bias: f64,
    pub tau_s: f64,
    pub delay_s: f64,
    /// Value of `output` at the start.
    pub initial: f64,
    pub min: f64,
    pub max: f64,
}

pub struct SimRequest<'a> {
    pub document: &'a ApuDocument,
    /// Programs to run (exact names); empty = every PROGRAM.
    pub pous: Vec<String>,
    pub tags: Option<&'a TagMap>,
    pub units: Option<&'a UnitOrder>,
    pub order: OrderMode,
    pub fb_order: FbOrder,
    pub delay: DelayMode,
    pub dot: DotUnit,
    /// Points that hold a value from the start.
    pub initial: Vec<(u32, f64)>,
    pub events: Vec<Event>,
    /// Process models that turn outputs back into measurements (closed loop).
    pub plants: Vec<Plant>,
    /// Column name and what to record.
    pub watches: Vec<(String, Watch)>,
    /// Base cycles to run.
    pub ticks: u64,
    /// Record every n-th base cycle (and the last one).
    pub every: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SimRow {
    pub tick: u64,
    pub time_ms: u64,
    /// One value per watch; `null` in JSON (`NaN`) means unknown.
    pub values: Vec<Option<f64>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SimResult {
    pub columns: Vec<String>,
    pub rows: Vec<SimRow>,
    pub base_cycle_ms: u32,
    /// Programs in run order with their period in base cycles.
    pub programs: Vec<String>,
    /// Blocks that were not modelled (`POU#N TYPE`), their outputs are unknown.
    pub unsupported: Vec<String>,
    /// Record points that were read although nothing had set or written them (they read 0).
    pub defaulted_points: Vec<String>,
    /// Distinguish samples before the first write from a real output of zero.
    #[serde(skip)]
    pub undefined_watches: BTreeSet<String>,
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------------------
// DVDRV
// ---------------------------------------------------------------------------------------

/// `DVDRV` (执行机构驱动): behaviour model of the controller block (`DVDRV` in the controller's
/// `apu` engine). The block keeps three words: a time stamp (5 ms units, 16 bit), a status word and
/// the milliseconds spent moving. Status bits: `0x001` AM seen, `0x002` open (or opening), `0x004`
/// moving or closed-direction, `0x008` a movement is in progress, `0x010` the movement ended, `0x020 / 0x040`
/// OP1 / CL1 were high, `0x080 / 0x100` OP2 / CL2 were high, `0x200` the last open ended in a fault,
/// `0x400` initialised. `QOC = bit 1`, `QOP = (bits 1..2 == 3)`, `QCL = (bits 1..2 == 2)`.
///
/// Inputs (EN first): `OM DF ESD OE AM STP OP1 OP2 CL1 CL2 OPF CLF DOT`; outputs `QOC QOP QCL DS`.
/// `DS`: 1 local, 2 fault, 3 emergency stop, 4 operation forbidden, 5 ready, 6 stopped, 7 opening,
/// 8 open, 9 open fault, 10 closing, 11 closed, 12 close fault, 13 both feedbacks (or a command while
/// both are present). `DOT` is in seconds and is compared with the accumulated milliseconds.
///
/// Consistent with the vendor simulation (2026-11-13, `V0305`): the first execution gives `DS = 5`;
/// a trigger with the feedback already present ends at once; faults are latched (`0x200`) until the
/// next command; with nothing driven `DS` follows `OPF` / `CLF`.
///
/// Only the initial state after a download (everything 0, so the first execution initialises) is assumed.
pub mod dvdrv {
    #[derive(Clone, Debug, Default)]
    pub struct State {
        clock: u32,
        stamp: u32,
        stat: u32,
        moved_ms: u32,
    }

    /// One execution. `ins[0]` is EN. `step_ticks` is the time since the previous execution in 5 ms
    /// units (the program period); one unit of `DOT` is `dot_ms` milliseconds.
    pub fn step(state: &mut State, ins: &[f64], step_ticks: u32, dot_ms: f64) -> [f64; 4] {
        let get = |i: usize| ins.get(i).copied().unwrap_or(f64::NAN);
        let pins: Vec<f64> = (1..=13).map(get).collect();
        if pins.iter().any(|v| v.is_nan()) {
            return [f64::NAN; 4];
        }
        let b = |i: usize| u32::from(pins[i] != 0.0);
        let (om, df, esd, oe, am, stp) = (b(0), b(1), b(2), b(3), b(4), b(5));
        let (op1, op2, cl1, cl2, opf, clf) = (b(6), b(7), b(8), b(9), b(10), b(11));
        let limit = ((pins[12] * dot_ms / 1000.0).max(0.0) as u32).saturating_mul(1000);

        state.clock = state.clock.wrapping_add(step_ticks);
        let now = state.clock;
        let mut stat = state.stat;
        let mut oct = state.moved_ms;
        let l94: u32;
        let mut ds;
        // `epilogue`: with OPF set the status word is rebuilt from `l94`.
        let mut epilogue = true;

        if stat & 0x400 == 0 {
            stat = 0x400;
            ds = 5;
            l94 = 0x400;
            oct = 0;
        } else if om == 0 {
            l94 = stat & !0x1e;
            stat &= 0xffff_fe00;
            ds = 1;
            oct = 0;
        } else if df != 0 {
            l94 = stat & !0x1e;
            stat &= 0xffff_fe00;
            ds = 2;
            oct = 0;
        } else if esd != 0 {
            ds = 3;
            l94 = (stat & !0x1e) | 4;
            stat = (stat & 0xffff_fe00) | 4;
            oct = 0;
        } else if oe == 0 {
            l94 = stat & !0x18;
            stat &= 0xffff_fe06;
            ds = 4;
            oct = 0;
        } else {
            let (moving, opening) = if stat & 8 == 0 || stat & 0x10 != 0 {
                (false, false)
            } else {
                (true, stat & 2 != 0)
            };
            let closing = moving && !opening;
            // The open / close commands: rising edge of OP1 / CL1 (AM = 0), or the OP2 / CL2 pair (AM = 1).
            let (c84, c80);
            if am == 0 {
                c84 = if stat & 0x20 == 0 { op1 } else { am };
                c80 = if stat & 0x40 == 0 { cl1 } else { 0 };
            } else if stat & 1 != 0 {
                c84 = if stat & 0x80 == 0 { op2 } else { 0 };
                c80 = if stat & 0x100 == 0 { cl2 } else { 0 };
            } else if op2 != 0 || cl2 != 0 {
                c84 = if op2 == 0 { 0 } else { u32::from(!opening) };
                c80 = if cl2 == 0 { 0 } else { u32::from(!closing) };
            } else {
                stat &= 0xffff_ffe1;
                oct = 0;
                c84 = 0;
                c80 = 0;
            }
            if stp != 0 {
                l94 = stat & !4;
                stat &= 0xffff_fe1a;
                ds = 6;
            } else if c80 & c84 != 0 {
                l94 = stat & !4;
                stat &= 0xffff_fe1a;
                ds = 13;
            } else if c84 == 0 && c80 == 0 {
                let elapsed = (now.wrapping_sub(state.stamp) & 0xffff) * 5;
                let late = |oct: &mut u32| {
                    limit <= *oct || {
                        *oct = oct.wrapping_add(elapsed);
                        limit <= *oct
                    }
                };
                if opening {
                    let timed_out = late(&mut oct);
                    epilogue = false;
                    if opf != 0 {
                        l94 = (stat & 0xffff_ffe1) | 2;
                        ds = 8;
                        stat = l94;
                        epilogue = true;
                    } else if timed_out {
                        ds = 9;
                        l94 = (stat & 0xffff_fde1) | 0x210;
                        stat = l94 & 0xffff_fe1e;
                    } else {
                        ds = 7;
                        l94 = (stat & 0xffff_ffe1) | 0xe;
                        stat = l94 & 0xffff_fe1e;
                    }
                } else if closing {
                    let timed_out = late(&mut oct);
                    if timed_out && clf == 0 {
                        ds = 12;
                        l94 = (stat & 0xffff_fde1) | 0x10;
                        stat = (stat & 0xffff_fc00) | 0x10;
                    } else if !timed_out && clf == 0 {
                        ds = 10;
                        l94 = (stat & 0xffff_ffe1) | 0xc;
                        stat = (stat & 0xffff_fe00) | 0xc;
                    } else {
                        l94 = stat & 0xffff_ffe1;
                        stat &= 0xffff_fe00;
                        ds = 11;
                    }
                } else if stat & 0x10 == 0 {
                    l94 = stat & 0xffff_fff3;
                    if opf != 0 {
                        ds = 8;
                    } else {
                        ds = if clf == 0 { 5 } else { 11 };
                        stat = l94 & 0xffff_fe1e;
                        epilogue = false;
                    }
                } else {
                    l94 = (stat & 0xffff_ffe3) | 0x10;
                    ds = if stat & 0x200 == 0 { 12 } else { 9 };
                    stat = (stat & 0xffff_fe02) | 0x10;
                }
            } else if c84 == 0 {
                oct = 0;
                if clf == 0 {
                    l94 = (stat & 0xffff_ffe1) | 0xc;
                    ds = 10;
                    stat = (stat & 0xffff_fe00) | 0xc;
                } else {
                    l94 = stat & 0xffff_ffe1;
                    stat &= 0xffff_fe00;
                    ds = 11;
                }
            } else if opf == 0 {
                l94 = (stat & 0xffff_ffe1) | 0xe;
                ds = 7;
                oct = 0;
                stat = l94 & 0xffff_fe1e;
                epilogue = false;
            } else {
                l94 = (stat & 0xffff_ffe1) | 2;
                oct = 0;
                ds = 8;
            }
        }
        // With OPF set the status word is rebuilt from `l94`, and CLF as well gives 13.
        if epilogue && opf != 0 {
            if clf != 0 {
                ds = 13;
            }
            stat = l94 & 0xffff_fe1e;
        }
        let out_stat = (am & 1) | stat;
        state.stat = out_stat | op2 << 7 | cl2 << 8 | op1 << 5 | cl1 << 6;
        state.stamp = now;
        state.moved_ms = oct;
        [
            f64::from((out_stat >> 1) & 1),
            f64::from(u32::from(stat & 6 == 6)),
            f64::from(u32::from(stat & 6 == 4)),
            f64::from(ds),
        ]
    }
}

// ---------------------------------------------------------------------------------------
// PID1
// ---------------------------------------------------------------------------------------

/// `PID1` (无扰 PID): behaviour model of the controller block (PID1 in the controller's `apu`
/// engine), checked against everything measured in the
/// vendor simulation (2026-11-14: reverse acting, direct acting, integral `Ts = 0.5 s` with the integral
/// already in the first auto step, normalisation by `HS - LS`, `SV` taken as `PV` only on the switching
/// execution, saturation at `MH`).
///
/// ```text
/// pct(x) = clamp((x - LS) / (HS - LS) * 100, 0, 100)           SV% and PV% are both clamped
/// e      = SV% - PV%          dd = PV% - 2*PV%(n-1) + PV%(n-2)  (PS = 1: both negated)
/// dQ     = (|e| <= |IS| ? e * KP * Ts / max(TI, 1e-6) : 0)      integral, switched off beyond IS
///        + KP * (e - e_prev)                                      proportional on the change of e
///        + (Ts > 1e-6 ? KP / Ts * TD * dd : 0)                    derivative on the measurement
/// acc   += dQ;   if |acc| > DE { Q = Q_prev + acc; acc = 0 }     DE is an output dead band
/// Q      = clamp(Q, max(ML, 0), min(MH, 100))                     also applied in manual
/// ```
///
/// Manual (`AM ≠ 0`): `Q = MV`, `e = 0`. Manual -> auto: for that execution `SV` is taken as `PV`, `Q`
/// keeps its last value, `acc` and `e_prev` are cleared, and **`PV` is written back to the `SV` input
/// pin**. Auto -> manual: `Q` keeps its last value and **`Q` is written back to the `MV` input pin**.
/// A write-back lands on whatever feeds the pin: the record point, or the output of the block wired to
/// it (so a `MOVE` in front of `SV` undoes it again when it runs next).
///
/// Not taken from the code: the initial state after a download (here: `Q = 0`, previous mode manual).
pub mod pid {
    #[derive(Clone, Debug)]
    pub struct State {
        pv1: f64,
        pv2: f64,
        e1: f64,
        q: f64,
        /// The previous execution was manual (state5 in the controller).
        was_manual: bool,
        acc: f64,
        writebacks: Vec<(usize, f64)>,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                pv1: 0.0,
                pv2: 0.0,
                e1: 0.0,
                q: 0.0,
                was_manual: true,
                acc: 0.0,
                writebacks: Vec::new(),
            }
        }
    }

    impl State {
        /// Input pins the block wrote back during the last step: `(index in ins, value)`.
        pub fn take_writebacks(&mut self) -> Vec<(usize, f64)> {
            std::mem::take(&mut self.writebacks)
        }
    }

    fn pct(x: f64, ls: f64, span: f64) -> f64 {
        ((x - ls) / span * 100.0).clamp(0.0, 100.0)
    }

    /// One execution. `ins[0]` is EN; then `SV PV PS AM MV KP TI TD IS HS LS DE MH ML`. `ts` is the
    /// program period in seconds. Returns `Q`.
    pub fn step(state: &mut State, ins: &[f64], ts: f64) -> f64 {
        state.writebacks.clear();
        let get = |i: usize| ins.get(i).copied().unwrap_or(f64::NAN);
        let (sv, pv, ps, am, mv) = (get(1), get(2), get(3), get(4), get(5));
        let (kp, ti, td, is) = (get(6), get(7), get(8), get(9));
        let (hs, ls, de, mh, ml) = (get(10), get(11), get(12), get(13), get(14));
        if [sv, pv, ps, am, kp, ti, td, is, hs, ls, de, mh, ml]
            .iter()
            .any(|v| v.is_nan())
        {
            return f64::NAN;
        }
        let manual = am != 0.0;
        if manual && mv.is_nan() {
            return f64::NAN;
        }
        let span = hs - ls;
        if span == 0.0 {
            return f64::NAN;
        }
        let mh = mh.min(100.0);
        let ml = ml.max(0.0);
        if !state.acc.is_finite() {
            state.acc = 0.0;
        }
        let pv_pct = pct(pv, ls, span);
        let pv1_pct = pct(state.pv1, ls, span);
        let pv2_pct = pct(state.pv2, ls, span);

        let (mut q, e);
        if manual {
            if state.was_manual {
                q = mv;
            } else {
                // Auto -> manual: hold, and the MV pin takes the output.
                q = state.q;
                state.writebacks.push((5, state.q));
            }
            e = 0.0;
        } else {
            let mut sv_eff = sv;
            let mut e_prev = state.e1;
            if state.was_manual {
                sv_eff = pv;
                state.writebacks.push((1, pv));
                state.acc = 0.0;
                e_prev = 0.0;
            }
            let mut err = pct(sv_eff, ls, span) - pv_pct;
            let mut dd = pv_pct - 2.0 * pv1_pct + pv2_pct;
            if ps != 0.0 {
                err = -err;
                dd = -dd;
            }
            let integral = if err.abs() <= is.abs() {
                err * (ts * kp / ti.max(1e-6))
            } else {
                0.0
            };
            let mut dq = integral + (err - e_prev) * kp;
            if ts > 1e-6 {
                dq += kp / ts * td * dd;
            }
            if dq.is_finite() {
                state.acc += dq;
            }
            q = state.q;
            if de < state.acc.abs() {
                q = state.q + state.acc;
                state.acc = 0.0;
            }
            e = err;
        }
        q = q.min(mh).max(ml);
        state.pv2 = state.pv1;
        state.pv1 = pv;
        state.e1 = e;
        state.q = q;
        state.was_manual = manual;
        q
    }
}

// ---------------------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    And6,
    Or6,
    Move,
    Cmpr,
    MulAdd,
    Mux5,
    Delay,
    Ltch,
    Ton,
    Algfx,
    Sumx,
    Avlmt,
    Dvdrv,
    Pid1,
    /// `条件功能`: `Q = CAS ∧ CND` (THEN), `ELS = CAS ∧ ¬CND` (ELSE).
    Cond,
    /// A function-block instance whose definition is in the document.
    Instance,
    /// Not modelled.
    Opaque,
}

fn kind_of(block: &ApuBlock, document: &ApuDocument) -> Kind {
    if block.type_id == 0 || block.instance_number.is_some() || block.instance_of.is_some() {
        let defined = block.instance_of.as_ref().is_some_and(|name| {
            document
                .pous
                .iter()
                .any(|p| &p.name == name && p.kind == ApuPouKind::FunctionBlock)
        });
        return if defined {
            Kind::Instance
        } else {
            Kind::Opaque
        };
    }
    match block.type_id {
        AND6 => Kind::And6,
        OR6 => Kind::Or6,
        MOVE => Kind::Move,
        CMPR => Kind::Cmpr,
        MULADD => Kind::MulAdd,
        MUX5 => Kind::Mux5,
        DELAY => Kind::Delay,
        LTCH => Kind::Ltch,
        TON => Kind::Ton,
        ALGFX => Kind::Algfx,
        SUMX => Kind::Sumx,
        AVLMT => Kind::Avlmt,
        DVDRV => Kind::Dvdrv,
        PID1 => Kind::Pid1,
        COND => Kind::Cond,
        _ => Kind::Opaque,
    }
}

fn type_label(block: &ApuBlock) -> String {
    block
        .type_name
        .clone()
        .or_else(|| block.instance_of.clone())
        .unwrap_or_else(|| match block.type_id {
            PID1 => "PID1".to_owned(),
            DVDRV => "DVDRV".to_owned(),
            0 => "FB实例".to_owned(),
            id => format!("type#{id}"),
        })
}

#[derive(Clone, Debug)]
enum State {
    None,
    Ton { et: f64 },
    Delay { hist: [f64; 6] },
    Sumx { sum: f64 },
    Avlmt(Avlmt),
    Ltch { q: [f64; 2] },
    Dvdrv(dvdrv::State),
    Pid(pid::State),
}

/// Values of a function block's variables (one set per instance).
#[derive(Clone, Debug, Default)]
struct Vars {
    input: Vec<f64>,
    temp: Vec<f64>,
    output: Vec<f64>,
}

impl Vars {
    fn from_declarations(pou: &ApuPou) -> Self {
        let section = |kind: &str| -> Vec<f64> {
            pou.variables
                .iter()
                .find(|s| s.kind == kind)
                .map(|s| {
                    s.variables
                        .iter()
                        .map(|v| {
                            v.initial
                                .as_deref()
                                .and_then(|text| text.trim().parse::<f64>().ok())
                                .unwrap_or(0.0)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            input: section("VAR_INPUT"),
            temp: section("VAR_TEMP"),
            output: section("VAR_OUTPUT"),
        }
    }

    fn slot(&mut self, section: &str, index: usize) -> Option<&mut f64> {
        match section {
            "VAR_INPUT" => self.input.get_mut(index),
            "VAR_TEMP" => self.temp.get_mut(index),
            "VAR_OUTPUT" => self.output.get_mut(index),
            _ => None,
        }
    }
}

/// Run-time state of one program or of one function-block instance.
struct Scope<'a> {
    pou: &'a ApuPou,
    /// Indices into `pou.blocks`, in run order.
    order: Vec<usize>,
    /// `(block, input index)` -> `(source block, output index)`.
    wires: HashMap<(u32, usize), (u32, usize)>,
    state: HashMap<u32, State>,
    outs: HashMap<u32, Vec<f64>>,
    /// Inputs each block saw the last time it ran (what `Watch::BlockIn` reports).
    seen: HashMap<u32, Vec<f64>>,
    vars: Vars,
    /// Function-block instances by block number.
    instances: HashMap<u32, Scope<'a>>,
}

struct World {
    points: HashMap<u32, f64>,
    /// Points that have a defined value (scenario or a block wrote them).
    defined: HashSet<u32>,
    /// Only actual output assignments, excluding initial values and stimuli.
    written: HashSet<u32>,
    defaulted: BTreeSet<u32>,
}

struct Cx<'a> {
    document: &'a ApuDocument,
    units: Option<&'a UnitOrder>,
    order: OrderMode,
    fb_order: FbOrder,
    delay: DelayMode,
    dot: DotUnit,
}

fn truthy(value: f64) -> f64 {
    if value.is_nan() {
        f64::NAN
    } else if value != 0.0 {
        1.0
    } else {
        0.0
    }
}

fn default_input(block: &ApuBlock, slot: usize) -> f64 {
    match (block.type_id, slot) {
        (_, 0) => 1.0,
        (AND6, _) => 1.0,
        (MUX5, 1) => 1.0,
        // 厂商说明：无输入变量引脚 CAS、CND 默认值为 1。
        (COND, _) => 1.0,
        (MOVE, _) => f64::NAN,
        _ => 0.0,
    }
}

fn initial_state(kind: Kind) -> State {
    match kind {
        Kind::Ton => State::Ton { et: 0.0 },
        Kind::Delay => State::Delay { hist: [0.0; 6] },
        Kind::Sumx => State::Sumx { sum: 0.0 },
        Kind::Avlmt => State::Avlmt(Avlmt::default()),
        Kind::Ltch => State::Ltch { q: [0.0; 2] },
        Kind::Dvdrv => State::Dvdrv(dvdrv::State::default()),
        Kind::Pid1 => State::Pid(pid::State::default()),
        _ => State::None,
    }
}

fn first_unit(order: Option<&UnitOrder>, pou: u32, block: u32) -> Option<u32> {
    order?.blocks.get(&pou)?.get(&block).copied()
}

fn run_order(pou: &ApuPou, cx: &Cx<'_>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..pou.blocks.len()).collect();
    let by_index = |order: &mut Vec<usize>| order.sort_by_key(|&i| pou.blocks[i].index);
    // Code the editor compiled from ST saves its run order (record 16); the file order there is
    // reversed and would read results before they are computed.
    if !pou.execution_order.is_empty() {
        let rank: HashMap<u32, usize> = pou
            .execution_order
            .iter()
            .enumerate()
            .map(|(i, b)| (*b, i))
            .collect();
        order.sort_by_key(|&i| {
            rank.get(&pou.blocks[i].index)
                .copied()
                .unwrap_or(usize::MAX)
        });
        return order;
    }
    if pou.kind == ApuPouKind::FunctionBlock {
        match cx.fb_order {
            FbOrder::Number => by_index(&mut order),
            // The saved order is the document order already.
            FbOrder::File => {}
            FbOrder::List => {
                if let Some(list) = cx.units.and_then(|u| u.function_block_list(pou)) {
                    let rank: HashMap<u32, usize> =
                        list.iter().enumerate().map(|(i, b)| (*b, i)).collect();
                    order.sort_by_key(|&i| {
                        rank.get(&pou.blocks[i].index)
                            .copied()
                            .unwrap_or(usize::MAX)
                    });
                }
            }
            FbOrder::UnitAscending | FbOrder::UnitDescending => {
                match cx.units.and_then(|u| u.function_block_units(pou)) {
                    Some(units) => {
                        let descending = cx.fb_order == FbOrder::UnitDescending;
                        order.sort_by_key(|&i| {
                            let block = &pou.blocks[i];
                            let unit = units.get(&block.index).copied().unwrap_or(0);
                            let key = if descending { u32::MAX - unit } else { unit };
                            (key, block.index)
                        });
                    }
                    None => by_index(&mut order),
                }
            }
        }
        return order;
    }
    match cx.order {
        OrderMode::Index => by_index(&mut order),
        OrderMode::Unit => order.sort_by_key(|&i| {
            let block = &pou.blocks[i];
            match first_unit(cx.units, pou.number, block.index) {
                Some(unit) => (0u8, unit, block.index),
                None => (1u8, 0, block.index),
            }
        }),
    }
    order
}

impl<'a> Scope<'a> {
    fn new(pou: &'a ApuPou, cx: &Cx<'a>) -> Self {
        let wires = pou
            .links
            .iter()
            .map(|l| {
                (
                    (l.target_block, usize::from(l.target_pin)),
                    (l.source_block, l.kind_code.max(0) as usize),
                )
            })
            .collect();
        Self {
            pou,
            order: run_order(pou, cx),
            wires,
            state: pou
                .blocks
                .iter()
                .map(|b| (b.index, initial_state(kind_of(b, cx.document))))
                .collect(),
            outs: pou
                .blocks
                .iter()
                .map(|b| (b.index, vec![0.0; b.outputs.len()]))
                .collect(),
            seen: HashMap::new(),
            vars: Vars::from_declarations(pou),
            instances: HashMap::new(),
        }
    }

    fn input(&mut self, world: &mut World, block: &ApuBlock, slot: usize) -> f64 {
        let Some(pin) = block.inputs.get(slot) else {
            return default_input(block, slot);
        };
        let raw = if let Some(&(src, out)) = self.wires.get(&(block.index, slot)) {
            self.outs
                .get(&src)
                .and_then(|outs| outs.get(out))
                .copied()
                .unwrap_or(f64::NAN)
        } else {
            match pin.kind {
                ApuPinKind::Constant => pin.value.unwrap_or(f64::NAN),
                ApuPinKind::RecordPoint => match u32::try_from(pin.reference) {
                    Ok(reference) => {
                        if !world.defined.contains(&reference) {
                            world.defaulted.insert(reference);
                        }
                        world.points.get(&reference).copied().unwrap_or(0.0)
                    }
                    Err(_) => f64::NAN,
                },
                ApuPinKind::Unconnected => default_input(block, slot),
                ApuPinKind::LocalVariable => match self.pou.local_variable(pin) {
                    Some(local) => self
                        .vars
                        .slot(local.section, local.index)
                        .map_or(f64::NAN, |v| *v),
                    None => f64::NAN,
                },
                ApuPinKind::BlockOutput => pin
                    .block_output()
                    .and_then(|(src, out)| self.outs.get(&src).and_then(|o| o.get(out)).copied())
                    .unwrap_or(f64::NAN),
                ApuPinKind::Unknown => f64::NAN,
            }
        };
        if pin.negated {
            let truth = truthy(raw);
            if truth.is_nan() {
                f64::NAN
            } else {
                1.0 - truth
            }
        } else {
            raw
        }
    }

    /// One execution of every block, in run order.
    fn run(&mut self, cx: &Cx<'a>, world: &mut World, cycle_seconds: f64) {
        for position in 0..self.order.len() {
            let pou = self.pou;
            let block = &pou.blocks[self.order[position]];
            // ST-compiled blocks run only while their `条件功能` block's Q (THEN/ELSE scope) is 1;
            // otherwise they are skipped and their outputs hold. An unknown gate makes them unknown.
            let mut gate_unknown = false;
            if let Some(cond) = block.condition {
                let gate = self
                    .outs
                    .get(&cond)
                    .and_then(|o| o.first())
                    .copied()
                    .unwrap_or(f64::NAN);
                if gate.is_nan() {
                    gate_unknown = true;
                } else if gate == 0.0 {
                    continue;
                }
            }
            let kind = kind_of(block, cx.document);
            let ins: Vec<f64> = (0..block.inputs.len())
                .map(|slot| self.input(world, block, slot))
                .collect();
            let nout = block.outputs.len();
            self.seen.insert(block.index, ins.clone());
            let result = if gate_unknown {
                Some(vec![f64::NAN; nout])
            } else if ins.first().is_some_and(|en| *en == 0.0) {
                // EN = 0: the block does not run, outputs hold.
                None
            } else {
                match kind {
                    Kind::Opaque => Some(vec![f64::NAN; nout]),
                    Kind::Instance => {
                        Some(self.run_instance(cx, world, block, &ins, cycle_seconds))
                    }
                    _ => {
                        let state = self.state.get_mut(&block.index).expect("state");
                        let outputs = execute(kind, &ins, nout, state, cycle_seconds, cx);
                        let writebacks = match state {
                            State::Pid(controller) => controller.take_writebacks(),
                            _ => Vec::new(),
                        };
                        for (slot, value) in writebacks {
                            self.write_back_input(world, block, slot, value);
                        }
                        Some(outputs)
                    }
                }
            };
            let Some(mut outputs) = result else {
                continue;
            };
            for (slot, pin) in block.outputs.iter().enumerate() {
                if pin.negated {
                    let truth = truthy(outputs[slot]);
                    outputs[slot] = if truth.is_nan() {
                        f64::NAN
                    } else {
                        1.0 - truth
                    };
                }
                match pin.kind {
                    ApuPinKind::RecordPoint => {
                        let skip = kind == Kind::Move && outputs[slot].is_nan();
                        if let (Ok(reference), false) = (u32::try_from(pin.reference), skip) {
                            world.written.insert(reference);
                            world.points.insert(reference, outputs[slot]);
                            world.defined.insert(reference);
                        }
                    }
                    ApuPinKind::LocalVariable => {
                        if let Some(local) = self.pou.local_variable(pin) {
                            if let Some(cell) = self.vars.slot(local.section, local.index) {
                                *cell = outputs[slot];
                            }
                        }
                    }
                    _ => {}
                }
            }
            self.outs.insert(block.index, outputs);
        }
    }

    /// A block that stores into one of its input pins (`PID1`'s bumpless transfer) changes whatever
    /// feeds that pin: the record point, the output of the block wired to it, or a function-block variable.
    fn write_back_input(&mut self, world: &mut World, block: &ApuBlock, slot: usize, value: f64) {
        if let Some(&(src, out)) = self.wires.get(&(block.index, slot)) {
            if let Some(cell) = self.outs.get_mut(&src).and_then(|o| o.get_mut(out)) {
                *cell = value;
            }
            return;
        }
        let Some(pin) = block.inputs.get(slot) else {
            return;
        };
        match pin.kind {
            ApuPinKind::RecordPoint => {
                if let Ok(reference) = u32::try_from(pin.reference) {
                    world.points.insert(reference, value);
                    world.defined.insert(reference);
                }
            }
            ApuPinKind::LocalVariable => {
                if let Some(local) = self.pou.local_variable(pin) {
                    if let Some(cell) = self.vars.slot(local.section, local.index) {
                        *cell = value;
                    }
                }
            }
            _ => {}
        }
    }

    /// Run one function-block instance: copy the pins in, run the body, copy the outputs out.
    fn run_instance(
        &mut self,
        cx: &Cx<'a>,
        world: &mut World,
        block: &ApuBlock,
        ins: &[f64],
        cycle_seconds: f64,
    ) -> Vec<f64> {
        let nout = block.outputs.len();
        let Some(fb) = block.instance_of.as_ref().and_then(|name| {
            cx.document
                .pous
                .iter()
                .find(|p| &p.name == name && p.kind == ApuPouKind::FunctionBlock)
        }) else {
            return vec![f64::NAN; nout];
        };
        let mut scope = self
            .instances
            .remove(&block.index)
            .unwrap_or_else(|| Scope::new(fb, cx));
        let declared = fb
            .variables
            .iter()
            .find(|s| s.kind == "VAR_INPUT")
            .map(|s| s.variables.len())
            .unwrap_or(0);
        let defaults = Vars::from_declarations(fb).input;
        for k in 0..declared {
            let pin = block.inputs.get(1 + k);
            let wired = self.wires.contains_key(&(block.index, 1 + k));
            // A pin nothing is attached to keeps the variable's declared initial value.
            let open = pin.is_some_and(|p| p.kind == ApuPinKind::Unconnected) && !wired;
            let value = if open {
                defaults.get(k).copied().unwrap_or(0.0)
            } else {
                ins.get(1 + k).copied().unwrap_or(f64::NAN)
            };
            if let Some(cell) = scope.vars.input.get_mut(k) {
                *cell = value;
            }
        }
        scope.run(cx, world, cycle_seconds);
        let mut outputs: Vec<f64> = scope.vars.output.clone();
        outputs.resize(nout, f64::NAN);
        self.instances.insert(block.index, scope);
        outputs
    }
}

fn int_part(value: f64) -> f64 {
    value.trunc()
}

/// `CMPR` as the controller computes it: `[>, >=, ==, <=, <]` with a tolerance of 1e-6 that is absolute
/// near zero and relative to the operands when both have the same sign (so 1e6 and 1e6 + 0.5 are equal).
/// Operands of opposite sign (further apart than the tolerance) compare exactly.
fn cmpr(a: f64, b: f64) -> [bool; 5] {
    const EPS: f64 = 1e-6;
    let d = a - b;
    let (gt, ge, le, lt);
    if d.abs() >= EPS && a * b < 0.0 {
        let a_negative = a <= 0.0;
        gt = !a_negative;
        ge = !a_negative;
        le = a_negative;
        lt = a_negative;
        return [gt, ge, false, le, lt];
    }
    if d.abs() >= EPS && a * b > 0.0 {
        let e = if a > 0.0 { EPS } else { -EPS };
        gt = b * e < d;
        le = d <= b * e;
        lt = a * e < b - a;
        ge = b - a <= a * e;
        return [gt, ge, le && ge, le, lt];
    }
    lt = a < b - EPS;
    gt = b + EPS < a;
    le = a <= b + EPS;
    ge = !lt;
    [gt, ge, ge && le, le, lt]
}

/// Offline model of AVLMT (algorithm help, section 2.3.1).
/// DLT is a rate. Apply the hard range after limiting the step. QS combines
/// the active constraints, with a separate hysteresis band for each bit.
/// Simultaneous limits and subsecond timing need an independent comparison.
#[derive(Clone, Debug, Default)]
struct Avlmt {
    q: f64,
    status: u8,
}

impl Avlmt {
    fn step(&mut self, pins: &[f64], seconds: f64) -> [f64; 2] {
        let [_, x, min, max, rate, band, ..] = *pins else {
            return [f64::NAN; 2];
        };
        if ![x, min, max, rate, band].iter().all(|v| v.is_finite()) {
            return [f64::NAN; 2];
        }
        if min > max || rate < 0. || rate > max - min || band < 0. || band > rate {
            self.q = x;
            self.status = 15;
            return [x, 15.];
        }
        let step = rate * seconds;
        let diff = x - self.q;
        let mut status = 0;
        for (bit, excess) in [(1, diff.abs() - step), (2, min - x), (4, x - max)] {
            let active = if self.status != 15 && band > 0. && excess.abs() <= band {
                self.status & bit != 0
            } else {
                excess > 0.
            };
            if active {
                status |= bit;
            }
        }
        self.q = x.clamp(self.q - step, self.q + step).clamp(min, max);
        self.status = status;
        [self.q, f64::from(status)]
    }
}

fn algfx(fx: f64, in1: f64, in2: f64) -> f64 {
    // From the controller (T.532 + ALFGX_*): single precision; a function that cannot be evaluated
    // (divide by zero, sqrt of a negative, ln/log of a non-positive, FX outside 1..12) leaves the output at 0;
    // NaN gives 0 and an overflow is clamped to +-f32::MAX.
    if fx.is_nan() {
        return f64::NAN;
    }
    let (a, b) = (in1 as f32, in2 as f32);
    let unsigned = |x: f32| if x > 0.0 { x as u32 } else { 0 };
    let out: Option<f32> = match fx as i64 {
        1 => Some(a.abs()),
        2 => Some(a * a),
        3 => (a >= 0.0).then(|| a.sqrt()),
        4 => (a.abs() > 0.0).then(|| 1.0 / a),
        5 => Some(a.powf(b)),
        6 => Some(a.exp()),
        7 => (a > 0.0).then(|| a.ln()),
        8 => (a > 0.0).then(|| a.log10()),
        9 => Some(a * b),
        10 => (b.abs() > 0.0).then(|| a / b),
        11 => (unsigned(b) != 0).then(|| (unsigned(a) / unsigned(b)) as f32),
        12 => (unsigned(b) != 0).then(|| (unsigned(a) % unsigned(b)) as f32),
        _ => None,
    };
    match out {
        None => 0.0,
        Some(v) if v.is_nan() => 0.0,
        Some(v) => f64::from(v.clamp(-f32::MAX, f32::MAX)),
    }
}

/// One execution of a modelled block. `ins[0]` is EN. Returns the new outputs.
fn execute(
    kind: Kind,
    ins: &[f64],
    nout: usize,
    state: &mut State,
    cycle_seconds: f64,
    cx: &Cx<'_>,
) -> Vec<f64> {
    let any_nan = |range: std::ops::Range<usize>| ins[range].iter().any(|v| v.is_nan());
    let mut out = vec![f64::NAN; nout];
    let mut put = |index: usize, value: f64| {
        if let Some(slot) = out.get_mut(index) {
            *slot = value;
        }
    };
    match kind {
        Kind::And6 => {
            let end = ins.len().min(7);
            put(
                0,
                if any_nan(1..end) {
                    f64::NAN
                } else {
                    f64::from(ins[1..end].iter().all(|v| *v != 0.0))
                },
            );
        }
        Kind::Or6 => {
            let end = ins.len().min(7);
            put(
                0,
                if any_nan(1..end) {
                    f64::NAN
                } else {
                    f64::from(ins[1..end].iter().any(|v| *v != 0.0))
                },
            );
        }
        Kind::Move => {
            for i in 0..nout.min(ins.len().saturating_sub(1)) {
                put(i, ins[1 + i]);
            }
        }
        Kind::MulAdd => {
            let get = |i: usize| ins.get(i).copied().unwrap_or(0.0);
            put(0, get(1) * get(2) + get(3) * get(4) + get(5) * get(6));
        }
        Kind::Cond => {
            // 厂商说明：CAS=1 且 CND=1 → Q=1；CAS=1 且 CND=0 → ELS=1；CAS=0 → Q=ELS=0。
            let (cas, cnd) = (
                truthy(ins.get(1).copied().unwrap_or(1.0)),
                truthy(ins.get(2).copied().unwrap_or(1.0)),
            );
            if !cas.is_nan() && !cnd.is_nan() {
                put(0, cas * cnd);
                put(1, cas * (1.0 - cnd));
            }
        }
        Kind::Mux5 => {
            let sel = ins.get(1).copied().unwrap_or(f64::NAN);
            if !sel.is_nan() {
                let channel = int_part(sel).clamp(1.0, 5.0) as usize;
                put(0, ins.get(1 + channel).copied().unwrap_or(f64::NAN));
            }
        }
        Kind::Cmpr => {
            let (a, b) = (
                ins.get(1).copied().unwrap_or(f64::NAN),
                ins.get(2).copied().unwrap_or(f64::NAN),
            );
            if !a.is_nan() && !b.is_nan() {
                for (i, v) in cmpr(a, b).into_iter().enumerate() {
                    put(i, f64::from(v));
                }
            }
        }
        Kind::Ton => {
            let (input, pt) = (
                ins.get(1).copied().unwrap_or(f64::NAN),
                ins.get(2).copied().unwrap_or(f64::NAN),
            );
            let State::Ton { et } = state else {
                unreachable!("TON state")
            };
            if input.is_nan() || pt.is_nan() {
                *et = f64::NAN;
            } else if input != 0.0 {
                *et = if et.is_nan() { 0.0 } else { *et } + 1.0;
                // The vendor text does not say whether ET keeps counting past PT; it is held.
                *et = et.min(pt.max(0.0));
                put(0, f64::from(*et >= pt));
                put(1, *et);
            } else {
                *et = 0.0;
                put(0, 0.0);
                put(1, 0.0);
            }
        }
        Kind::Delay => {
            let input = ins.get(1).copied().unwrap_or(f64::NAN);
            let State::Delay { hist } = state else {
                unreachable!("DELAY state")
            };
            let previous = *hist;
            let mut next = [0.0; 6];
            next[0] = input;
            next[1..].copy_from_slice(&previous[..5]);
            *hist = next;
            let shown = match cx.delay {
                DelayMode::Current => next,
                DelayMode::Previous => previous,
            };
            for (i, v) in shown.iter().enumerate() {
                put(i, *v);
            }
        }
        Kind::Sumx => {
            let (input, clear) = (
                ins.get(1).copied().unwrap_or(f64::NAN),
                ins.get(2).copied().unwrap_or(f64::NAN),
            );
            let State::Sumx { sum } = state else {
                unreachable!("SUMX state")
            };
            if clear.is_nan() || input.is_nan() {
                *sum = f64::NAN;
            } else if clear != 0.0 {
                *sum = 0.0;
            } else {
                *sum = if sum.is_nan() { 0.0 } else { *sum } + input * cycle_seconds;
            }
            put(0, *sum);
        }
        Kind::Ltch => {
            let (s, r) = (
                ins.get(1).copied().unwrap_or(f64::NAN),
                ins.get(2).copied().unwrap_or(f64::NAN),
            );
            let State::Ltch { q } = state else {
                unreachable!("LTCH state")
            };
            if s.is_nan() || r.is_nan() {
                *q = [f64::NAN; 2];
            } else {
                match (s != 0.0, r != 0.0) {
                    (true, false) => *q = [1.0, 1.0],
                    (false, true) => *q = [0.0, 0.0],
                    (true, true) => *q = [0.0, 1.0],
                    (false, false) => {}
                }
            }
            put(0, q[0]);
            put(1, q[1]);
        }
        Kind::Avlmt => {
            let State::Avlmt(limiter) = state else {
                unreachable!("AVLMT state")
            };
            let [q, qs] = limiter.step(ins, cycle_seconds);
            put(0, q);
            put(1, qs);
        }
        Kind::Algfx => {
            let get = |i: usize| ins.get(i).copied().unwrap_or(f64::NAN);
            put(0, algfx(get(1), get(2), get(3)));
        }
        Kind::Dvdrv => {
            let State::Dvdrv(drive) = state else {
                unreachable!("DVDRV state")
            };
            let step_ticks = (cycle_seconds / 0.005).round() as u32;
            let dot_ms = match cx.dot {
                DotUnit::Cycles => cycle_seconds * 1000.0,
                DotUnit::Seconds => 1000.0,
            };
            let outputs = dvdrv::step(drive, ins, step_ticks, dot_ms);
            for (i, v) in outputs.into_iter().enumerate() {
                put(i, v);
            }
        }
        Kind::Pid1 => {
            let State::Pid(controller) = state else {
                unreachable!("PID1 state")
            };
            put(0, pid::step(controller, ins, cycle_seconds));
        }
        Kind::Instance | Kind::Opaque => {}
    }
    out
}

fn point_name(tags: Option<&TagMap>, reference: u32) -> String {
    tags.and_then(|map| map.get(&reference))
        .map(|info| info.tag.clone())
        .unwrap_or_else(|| format!("点#{reference}"))
}

struct Prog<'a> {
    scope: Scope<'a>,
    cycle: u64,
}

fn lookup<'p, 'a>(progs: &'p [Prog<'a>], pou: &str) -> Result<&'p Prog<'a>> {
    progs
        .iter()
        .find(|p| p.scope.pou.name == pou)
        .with_context(|| format!("program {pou} is not part of the run"))
}

/// Blocks nobody models, `POU#N TYPE`, looking inside the function blocks the program uses.
fn collect_unsupported(
    document: &ApuDocument,
    pou: &ApuPou,
    prefix: &str,
    seen: &mut HashSet<String>,
    out: &mut BTreeSet<String>,
) {
    for block in &pou.blocks {
        match kind_of(block, document) {
            Kind::Opaque => {
                out.insert(format!("{prefix}#{} {}", block.index, type_label(block)));
            }
            Kind::Instance => {
                if let Some(fb) = block
                    .instance_of
                    .as_ref()
                    .and_then(|name| document.pous.iter().find(|p| &p.name == name))
                {
                    if seen.insert(fb.name.clone()) {
                        collect_unsupported(document, fb, &fb.name, seen, out);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Run the request.
pub fn simulate(request: &SimRequest<'_>) -> Result<SimResult> {
    let document = request.document;
    let base_cycle_ms = document
        .configuration
        .as_ref()
        .map(|c| c.base_cycle_ms)
        .filter(|ms| *ms > 0)
        .context("the project has no base cycle")?;
    ensure!(
        request.every >= 1,
        "sampling interval must be at least 1 base cycle"
    );

    let selected: Vec<&ApuPou> = document
        .pous
        .iter()
        .filter(|p| p.kind == ApuPouKind::Program)
        .filter(|p| request.pous.is_empty() || request.pous.iter().any(|n| n == &p.name))
        .collect();
    ensure!(!selected.is_empty(), "no program selected");
    for name in &request.pous {
        ensure!(
            selected.iter().any(|p| &p.name == name),
            "program {name} not found (or it is a function block)"
        );
    }

    let cx = Cx {
        document,
        units: request.units,
        order: request.order,
        fb_order: request.fb_order,
        delay: request.delay,
        dot: request.dot,
    };
    let mut progs: Vec<Prog<'_>> = selected
        .iter()
        .map(|&pou| Prog {
            cycle: u64::from(pou.cycle.unwrap_or(1).max(1)),
            scope: Scope::new(pou, &cx),
        })
        .collect();
    let mut notes = Vec::new();
    match (request.order, request.units) {
        (OrderMode::Unit, Some(units)) => {
            progs.sort_by_key(|p| {
                (
                    units
                        .programs
                        .get(&p.scope.pou.number)
                        .copied()
                        .unwrap_or(u32::MAX),
                    p.scope.pou.number,
                )
            });
            for prog in &progs {
                let mut by_index: Vec<usize> = (0..prog.scope.pou.blocks.len()).collect();
                by_index.sort_by_key(|&i| prog.scope.pou.blocks[i].index);
                if by_index != prog.scope.order {
                    notes.push(format!(
                        "{}: run order (ArithID.def run units) differs from block-number order",
                        prog.scope.pou.name
                    ));
                }
            }
        }
        (OrderMode::Unit, None) => {
            progs.sort_by_key(|p| p.scope.pou.number);
            notes.push(
                "no ArithID.def run units: programs and blocks run in number order".to_owned(),
            );
        }
        (OrderMode::Index, _) => progs.sort_by_key(|p| p.scope.pou.number),
    }
    let uses = |kind: Kind| {
        let mut found = false;
        let mut seen = HashSet::new();
        let mut stack: Vec<&ApuPou> = progs.iter().map(|p| p.scope.pou).collect();
        while let Some(pou) = stack.pop() {
            for block in &pou.blocks {
                found |= kind_of(block, document) == kind;
                if let Some(fb) = block.instance_of.as_ref().and_then(|name| {
                    document
                        .pous
                        .iter()
                        .find(|p| &p.name == name && p.kind == ApuPouKind::FunctionBlock)
                }) {
                    if seen.insert(fb.name.clone()) {
                        stack.push(fb);
                    }
                }
            }
        }
        found
    };
    if uses(Kind::Algfx) {
        for prog in &progs {
            let invalid: Vec<_> = prog
                .scope
                .pou
                .blocks
                .iter()
                .filter(|b| {
                    b.type_id == ALGFX
                        && !prog.scope.wires.contains_key(&(b.index, 1))
                        && b.inputs.get(1).is_some_and(|p| {
                            p.kind == ApuPinKind::Constant
                                && !p.negated
                                && p.value.is_some_and(|fx| !(1..=12).contains(&(fx as i64)))
                        })
                })
                .map(|b| b.index)
                .collect();
            if !invalid.is_empty() {
                notes.push(format!(
                    "{}: ALGFX constant FX outside 1..12, simulated as zero at blocks {invalid:?}",
                    prog.scope.pou.name
                ));
            }
        }
    }
    if uses(Kind::Avlmt) {
        notes.push("AVLMT offline model: initial Q=0, DLT per second, hard bounds after rate limiting, QS hysteresis per bit. Combined limits and timing unverified.".into());
    }
    if uses(Kind::Delay) {
        notes.push(format!(
            "DELAY: Q1 modelled as {}",
            match request.delay {
                DelayMode::Current =>
                    "the current execution's input (verified against the vendor simulation)",
                DelayMode::Previous =>
                    "the previous execution's input (ruled out; comparison only)",
            }
        ));
    }
    if uses(Kind::Instance) {
        notes.push(format!(
            "function-block instances: block order inside the block is {}",
            match request.fb_order {
                FbOrder::Number => "by block number (no evidence; comparison only)",
                FbOrder::File =>
                    "the saved order of the definition (verified against the vendor simulation)",
                FbOrder::List =>
                    "the order of the ArithID.def expansion list (ruled out; comparison only)",
                FbOrder::UnitAscending => "ascending run unit (ruled out; comparison only)",
                FbOrder::UnitDescending => "descending run unit (ruled out; comparison only)",
            }
        ));
    }
    // POUs reachable from the selected programs whose code was compiled from ST.
    let st_blocks: Vec<&str> = {
        let mut visited: HashSet<&str> = HashSet::new();
        let mut stack: Vec<&ApuPou> = progs.iter().map(|p| p.scope.pou).collect();
        let mut names = Vec::new();
        while let Some(pou) = stack.pop() {
            if !visited.insert(pou.name.as_str()) {
                continue;
            }
            if !pou.execution_order.is_empty() {
                names.push(pou.name.as_str());
            }
            for block in &pou.blocks {
                if let Some(fb) = block.instance_of.as_ref().and_then(|name| {
                    document
                        .pous
                        .iter()
                        .find(|p| &p.name == name && p.kind == ApuPouKind::FunctionBlock)
                }) {
                    stack.push(fb);
                }
            }
        }
        names.sort_unstable();
        names
    };
    if !st_blocks.is_empty() {
        notes.push(format!(
            "ST code ({}): blocks run in the saved run order (record 16) and 条件功能 (IF/ELSE) scopes are honoured; inferred from the data dependencies, not yet checked against the vendor simulation",
            st_blocks.join(", ")
        ));
    }
    if uses(Kind::Pid1) {
        notes.push(
            "PID1: the controller's own algorithm (apu PID1), checked against the vendor simulation; the initial state after a download is assumed (Q = 0, previous mode manual)"
                .to_owned(),
        );
    }
    if uses(Kind::Dvdrv) {
        notes.push(format!(
            "DVDRV: manual mode (AM=0); DOT counted in {}",
            match request.dot {
                DotUnit::Cycles =>
                    "executions (ruled out by the vendor simulation; comparison only)",
                DotUnit::Seconds => "seconds (verified against the vendor simulation)",
            }
        ));
    }

    let mut unsupported = BTreeSet::new();
    let mut seen_fb = HashSet::new();
    for prog in &progs {
        collect_unsupported(
            document,
            prog.scope.pou,
            &prog.scope.pou.name,
            &mut seen_fb,
            &mut unsupported,
        );
    }

    let mut world = World {
        points: request.initial.iter().copied().collect(),
        defined: request.initial.iter().map(|(p, _)| *p).collect(),
        written: HashSet::new(),
        defaulted: BTreeSet::new(),
    };
    let mut events = request.events.clone();
    events.sort_by_key(|e| e.tick);
    let mut next_event = 0;

    // Validate watches before running.
    for (name, watch) in &request.watches {
        match watch {
            Watch::Point(_) => {}
            Watch::BlockOut { pou, block, out } => {
                let prog = lookup(&progs, pou)?;
                let b = prog
                    .scope
                    .pou
                    .blocks
                    .iter()
                    .find(|b| b.index == *block)
                    .with_context(|| format!("watch {name}: {pou} has no block #{block}"))?;
                ensure!(
                    *out >= 1 && *out as usize <= b.outputs.len(),
                    "watch {name}: block #{block} has outputs 1..={}",
                    b.outputs.len()
                );
            }
            Watch::BlockIn { pou, block, pin } => {
                let prog = lookup(&progs, pou)?;
                let b = prog
                    .scope
                    .pou
                    .blocks
                    .iter()
                    .find(|b| b.index == *block)
                    .with_context(|| format!("watch {name}: {pou} has no block #{block}"))?;
                ensure!(
                    *pin >= 1 && *pin as usize <= b.inputs.len(),
                    "watch {name}: block #{block} has inputs 1..={}",
                    b.inputs.len()
                );
            }
            Watch::Variable {
                pou,
                block,
                name: var,
            } => {
                let prog = lookup(&progs, pou)?;
                let b = prog
                    .scope
                    .pou
                    .blocks
                    .iter()
                    .find(|b| b.index == *block)
                    .with_context(|| format!("watch {name}: {pou} has no block #{block}"))?;
                let fb = b
                    .instance_of
                    .as_ref()
                    .and_then(|n| document.pous.iter().find(|p| &p.name == n))
                    .with_context(|| {
                        format!("watch {name}: block #{block} is not a function-block instance")
                    })?;
                ensure!(
                    fb.variables
                        .iter()
                        .any(|s| s.variables.iter().any(|v| &v.name == var)),
                    "watch {name}: {} has no variable {var}",
                    fb.name
                );
            }
        }
    }

    let dt = f64::from(base_cycle_ms) / 1000.0;
    let mut plants: Vec<(f64, std::collections::VecDeque<f64>)> = Vec::new();
    for plant in &request.plants {
        ensure!(
            plant.tau_s >= 0.0 && plant.delay_s >= 0.0,
            "a plant needs non-negative tau and delay"
        );
        let steps = (plant.delay_s / dt).round() as usize;
        let u0 = world.points.get(&plant.input).copied().unwrap_or(0.0);
        plants.push((plant.initial, std::iter::repeat_n(u0, steps).collect()));
        world.points.insert(plant.output, plant.initial);
        world.defined.insert(plant.output);
    }
    let mut rows = Vec::new();
    let mut undefined_watches = BTreeSet::new();
    for tick in 0..request.ticks {
        while next_event < events.len() && events[next_event].tick <= tick {
            let event = events[next_event];
            world.points.insert(event.point, event.value);
            world.defined.insert(event.point);
            next_event += 1;
        }
        for prog in &mut progs {
            if tick % prog.cycle != 0 {
                continue;
            }
            let cycle_seconds = (prog.cycle * u64::from(base_cycle_ms)) as f64 / 1000.0;
            prog.scope.run(&cx, &mut world, cycle_seconds);
        }
        for (plant, (y, queue)) in request.plants.iter().zip(plants.iter_mut()) {
            let mut u = world.points.get(&plant.input).copied().unwrap_or(0.0);
            if u.is_nan() {
                u = 0.0;
            }
            if !queue.is_empty() {
                queue.push_back(u);
                u = queue.pop_front().unwrap_or(u);
            }
            let target = plant.gain * u + plant.bias;
            *y = if plant.tau_s <= dt {
                target
            } else {
                *y + (target - *y) * dt / plant.tau_s
            };
            *y = y.clamp(plant.min, plant.max);
            world.points.insert(plant.output, *y);
            world.defined.insert(plant.output);
        }
        if tick % request.every == 0 || tick + 1 == request.ticks {
            let values = request
                .watches
                .iter()
                .map(|(_, watch)| {
                    let value = match watch {
                        Watch::Point(reference) => {
                            if !world.written.contains(reference) {
                                undefined_watches.insert(point_name(request.tags, *reference));
                            }
                            world.points.get(reference).copied().unwrap_or(0.0)
                        }
                        Watch::BlockOut { pou, block, out } => lookup(&progs, pou)
                            .ok()
                            .and_then(|p| p.scope.outs.get(block))
                            .and_then(|o| o.get(*out as usize - 1))
                            .copied()
                            .unwrap_or(f64::NAN),
                        Watch::BlockIn { pou, block, pin } => lookup(&progs, pou)
                            .ok()
                            .and_then(|p| p.scope.seen.get(block))
                            .and_then(|ins| ins.get(*pin as usize - 1))
                            .copied()
                            .unwrap_or(f64::NAN),
                        Watch::Variable { pou, block, name } => lookup(&progs, pou)
                            .ok()
                            .and_then(|p| p.scope.instances.get(block))
                            .and_then(|scope| variable_value(scope, name))
                            .unwrap_or(f64::NAN),
                    };
                    (!value.is_nan()).then_some(value)
                })
                .collect();
            rows.push(SimRow {
                tick,
                time_ms: tick * u64::from(base_cycle_ms),
                values,
            });
        }
    }

    Ok(SimResult {
        undefined_watches,
        columns: request.watches.iter().map(|(n, _)| n.clone()).collect(),
        rows,
        base_cycle_ms,
        programs: progs
            .iter()
            .map(|p| format!("{} (every {} base cycles)", p.scope.pou.name, p.cycle))
            .collect(),
        unsupported: unsupported.into_iter().collect(),
        defaulted_points: world
            .defaulted
            .iter()
            .map(|r| point_name(request.tags, *r))
            .collect(),
        notes,
    })
}

fn variable_value(scope: &Scope<'_>, name: &str) -> Option<f64> {
    for (kind, values) in [
        ("VAR_INPUT", &scope.vars.input),
        ("VAR_TEMP", &scope.vars.temp),
        ("VAR_OUTPUT", &scope.vars.output),
    ] {
        let Some(section) = scope.pou.variables.iter().find(|s| s.kind == kind) else {
            continue;
        };
        if let Some(index) = section.variables.iter().position(|v| v.name == name) {
            return values.get(index).copied();
        }
    }
    None
}

/// Give station-local status pins their own inputs. A status is neither an AV
/// nor a constant. No status is inferred from a live point or a different station.
pub fn status_tags<'a>(
    tags: &'a TagMap,
    document: &ApuDocument,
    station: &str,
) -> Result<std::borrow::Cow<'a, TagMap>> {
    use crate::faceplate::PointAttribute;
    let mut out = std::borrow::Cow::Borrowed(tags);
    let Some(local) = station
        .strip_prefix("Data")
        .and_then(|s| s.parse::<u8>().ok())
        .and_then(|n| n.checked_sub(1))
        .filter(|n| *n < 63)
    else {
        return Ok(out);
    };
    for pin in document
        .pous
        .iter()
        .flat_map(|p| &p.blocks)
        .flat_map(|b| &b.inputs)
    {
        if pin.kind != ApuPinKind::RecordPoint {
            continue;
        }
        let Ok(id) = u32::try_from(pin.reference) else {
            continue;
        };
        if id >> 28 != 0 || ((id >> 16) & 63) != u32::from(local) || out.contains_key(&id) {
            continue;
        }
        let suffix = match PointAttribute::from_number((id >> 22) as u8) {
            PointAttribute::AlarmState => "ALARM",
            PointAttribute::QualityStamp => "QUALITY",
            _ => continue,
        };
        let Some(base) = tags
            .get(&(id & 0xffff))
            .filter(|v| !v.tag.trim().is_empty())
        else {
            continue;
        };
        let tag = format!("{}.{suffix}", base.tag);
        ensure!(
            !tags.values().any(|v| v.tag.eq_ignore_ascii_case(&tag)),
            "ambiguous status tag {tag}"
        );
        out.to_mut().insert(
            id,
            crate::analysis::TagInfo {
                tag,
                comment: format!("InfoID 0x{id:08X}"),
                engineering_low: Some(0.),
                engineering_high: Some(1.),
            },
        );
    }
    Ok(out)
}

/// Case-insensitive `tag -> packed index` lookup over a point table.
pub fn tag_index(tags: &TagMap) -> HashMap<String, u32> {
    tags.iter()
        .map(|(reference, info)| (info.tag.to_lowercase(), *reference))
        .collect()
}

/// A function block wrapped in a one-block PROGRAM so `apu sim` / `apu test` can exercise a
/// subprogram on its own (none of the project's programs has to call it yet).
pub struct FunctionBlockHarness {
    /// The project plus the wrapper program `<FB>__TEST` (one instance, block #1).
    pub document: ApuDocument,
    /// The point table plus one virtual point per `VAR_INPUT` / `VAR_OUTPUT`, named `<FB>.<VAR>`.
    pub tags: TagMap,
    pub program: String,
    /// Declared initial values of the inputs (a test overrides them with `set`).
    pub defaults: Vec<(u32, f64)>,
}

/// Virtual point numbers start here: above every `base.db` packed index (16 bit) and below the
/// InfoID range, so they can never collide with a real point.
const HARNESS_POINT_BASE: u32 = 0x00F0_0000;

pub fn function_block_harness(
    document: &ApuDocument,
    tags: &TagMap,
    name: &str,
    cycle: u32,
) -> Result<FunctionBlockHarness> {
    let fb = document
        .pous
        .iter()
        .find(|p| p.kind == ApuPouKind::FunctionBlock && p.name.eq_ignore_ascii_case(name))
        .with_context(|| format!("no function block (子程序) named {name:?}"))?;
    let section = |kind: &str| {
        fb.variables
            .iter()
            .find(|s| s.kind == kind)
            .map(|s| s.variables.clone())
            .unwrap_or_default()
    };
    let (inputs, outputs) = (section("VAR_INPUT"), section("VAR_OUTPUT"));
    ensure!(
        !outputs.is_empty(),
        "{} has no VAR_OUTPUT; the editor refuses to call it (子程序没有输出，不能被调用)",
        fb.name
    );
    let mut tags = tags.clone();
    let mut defaults = Vec::new();
    let mut next = HARNESS_POINT_BASE;
    let mut virtual_point = |variable: &ApuVariable, direction: &str| -> u32 {
        let reference = next;
        next += 1;
        tags.insert(
            reference,
            super::analysis::TagInfo {
                tag: format!("{}.{}", fb.name, variable.name),
                comment: format!("{} {direction}（测试台虚拟点）", fb.name),
                engineering_low: None,
                engineering_high: None,
            },
        );
        reference
    };
    let point_pin = |direction: ApuPinDirection, reference: u32| ApuPin {
        direction,
        negated: false,
        kind: ApuPinKind::RecordPoint,
        kind_code: 2,
        reference: i64::from(reference),
        info_id: None,
        type_code: 0,
        value: None,
        comment: String::new(),
    };
    let mut in_pins = vec![ApuPin {
        direction: ApuPinDirection::Input,
        negated: false,
        kind: ApuPinKind::Constant,
        kind_code: 1,
        reference: -1,
        info_id: None,
        type_code: 5,
        value: Some(1.0),
        comment: String::new(),
    }];
    for variable in &inputs {
        let reference = virtual_point(variable, "VAR_INPUT");
        if let Some(value) = variable
            .initial
            .as_deref()
            .and_then(|v| v.trim().parse::<f64>().ok())
        {
            defaults.push((reference, value));
        }
        in_pins.push(point_pin(ApuPinDirection::Input, reference));
    }
    let out_pins = outputs
        .iter()
        .map(|variable| {
            point_pin(
                ApuPinDirection::Output,
                virtual_point(variable, "VAR_OUTPUT"),
            )
        })
        .collect();
    let program = format!("{}__TEST", fb.name);
    let number = document.pous.iter().map(|p| p.number).max().unwrap_or(0) + 1;
    let mut harness = document.clone();
    harness.pous.push(ApuPou {
        kind: ApuPouKind::Program,
        name: program.clone(),
        number,
        header_id: 0x10001,
        version: None,
        cycle: Some(cycle.max(1)),
        attribute_id: None,
        description: format!("{} 测试台（snet 生成，不在工程里）", fb.name),
        blocks: vec![ApuBlock {
            index: 1,
            network: 0,
            type_id: 0,
            type_name: None,
            type_name_zh: None,
            instance_of: Some(fb.name.clone()),
            instance_number: Some(fb.number),
            label: String::new(),
            x: 0,
            y: 0,
            inputs: in_pins,
            outputs: out_pins,
            condition: None,
        }],
        links: Vec::new(),
        labels: Vec::new(),
        variable_slots: None,
        variables: Vec::new(),
        language: Some("FBD".to_owned()),
        st_source: None,
        execution_order: Vec::new(),
    });
    Ok(FunctionBlockHarness {
        document: harness,
        tags,
        program,
        defaults,
    })
}

/// Record points that the selected programs write (a sensible default thing to watch).
pub fn written_points(document: &ApuDocument, pous: &[String]) -> Vec<u32> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for pou in document
        .pous
        .iter()
        .filter(|p| p.kind == ApuPouKind::Program)
    {
        if !pous.is_empty() && !pous.iter().any(|n| n == &pou.name) {
            continue;
        }
        for block in &pou.blocks {
            for pin in &block.outputs {
                if let (ApuPinKind::RecordPoint, Ok(reference)) =
                    (pin.kind, u32::try_from(pin.reference))
                {
                    if seen.insert(reference) {
                        out.push(reference);
                    }
                }
            }
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::TagInfo;
    use crate::{ApuConfiguration, ApuLink, ApuPin, ApuPinDirection};
    use std::collections::BTreeMap;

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

    fn cst(value: f64) -> ApuPin {
        pin(
            ApuPinDirection::Input,
            ApuPinKind::Constant,
            -1,
            Some(value),
        )
    }

    #[path = "regression.rs"]
    mod regression_cases;

    fn pt(reference: i64) -> ApuPin {
        pin(
            ApuPinDirection::Input,
            ApuPinKind::RecordPoint,
            reference,
            None,
        )
    }

    fn open() -> ApuPin {
        pin(ApuPinDirection::Input, ApuPinKind::Unconnected, -1, None)
    }

    fn out_open() -> ApuPin {
        pin(ApuPinDirection::Output, ApuPinKind::Unconnected, -1, None)
    }

    fn out_pt(reference: i64) -> ApuPin {
        pin(
            ApuPinDirection::Output,
            ApuPinKind::RecordPoint,
            reference,
            None,
        )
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

    fn en() -> ApuPin {
        cst(1.0)
    }

    fn link(id: u32, src: u32, out0: i64, dst: u32, pin0: u16) -> ApuLink {
        ApuLink {
            id,
            source_block: src,
            target_block: dst,
            target_pin: pin0,
            kind_code: out0,
            points: Vec::new(),
        }
    }

    fn doc(blocks: Vec<ApuBlock>, links: Vec<ApuLink>, cycle: u32) -> ApuDocument {
        ApuDocument {
            format_version: "4".to_owned(),
            configuration: Some(ApuConfiguration {
                name: String::new(),
                base_cycle_ms: 50,
                arith_id_count: 0,
                arith_entry_count: 0,
                saved_at: None,
                saved_at_unix: None,
                project_id: None,
                project_id_hex: None,
                options: Vec::new(),
                extra: Vec::new(),
            }),
            pous: vec![ApuPou {
                kind: ApuPouKind::Program,
                name: "P".to_owned(),
                number: 9,
                header_id: 0x10001,
                version: None,
                cycle: Some(cycle),
                attribute_id: None,
                description: String::new(),
                blocks,
                links,
                labels: Vec::new(),
                variable_slots: None,
                variables: Vec::new(),
                language: Some("FBD".to_owned()),
                st_source: None,
                execution_order: Vec::new(),
            }],
            unknown_records: BTreeMap::new(),
        }
    }

    fn request(
        document: &ApuDocument,
        ticks: u64,
        watches: Vec<(String, Watch)>,
    ) -> SimRequest<'_> {
        SimRequest {
            document,
            pous: Vec::new(),
            tags: None,
            units: None,
            order: OrderMode::Index,
            fb_order: FbOrder::File,
            delay: DelayMode::Current,
            dot: DotUnit::Seconds,
            initial: Vec::new(),
            events: Vec::new(),
            plants: Vec::new(),
            watches,
            ticks,
            every: 1,
        }
    }

    fn column(result: &SimResult, i: usize) -> Vec<Option<f64>> {
        result.rows.iter().map(|r| r.values[i]).collect()
    }

    fn out_watch(block: u32, out: u32) -> Watch {
        Watch::BlockOut {
            pou: "P".to_owned(),
            block,
            out,
        }
    }

    fn from_block(src: u32, out: u32) -> ApuPin {
        ApuPin {
            kind: ApuPinKind::BlockOutput,
            kind_code: 11,
            reference: i64::from((src << 16) | out),
            ..cst(0.0)
        }
    }

    /// `IF P1 > 0 THEN P2 := 10; ELSE P2 := 20; END_IF;` the way the editor compiles ST: a CMPR, a
    /// `条件功能` for THEN, one for ELSE fed by the first one's ELS, wiring through kind-11 pins, and a
    /// saved run order (record 16) that differs from the block numbers.
    #[test]
    fn st_if_else_runs_only_the_active_branch() {
        let mut then_block = block(
            3,
            MULADD,
            vec![en(), cst(10.0), cst(1.0), open(), open(), open(), open()],
            vec![out_pt(2)],
        );
        then_block.condition = Some(2);
        let mut else_block = block(
            5,
            MULADD,
            vec![en(), cst(20.0), cst(1.0), open(), open(), open(), open()],
            vec![out_pt(2)],
        );
        else_block.condition = Some(4);
        let blocks = vec![
            // Saved in reverse, as the editor does; record 16 says 1, 2, 3, 4, 5.
            else_block,
            block(
                4,
                COND,
                vec![en(), from_block(2, 1), cst(1.0)],
                vec![out_open(), out_open()],
            ),
            then_block,
            block(
                2,
                COND,
                vec![en(), cst(1.0), from_block(1, 0)],
                vec![out_open(), out_open()],
            ),
            block(1, CMPR, vec![en(), pt(1), cst(0.0)], vec![out_open(); 5]),
        ];
        let mut d = doc(blocks, Vec::new(), 1);
        d.pous[0].execution_order = vec![1, 2, 3, 4, 5];
        let mut req = request(&d, 4, vec![("P2".into(), Watch::Point(2))]);
        req.order = OrderMode::Unit; // no ArithID: record 16 must still win over block numbers
        req.initial = vec![(1, 5.0)];
        req.events = vec![Event {
            tick: 2,
            point: 1,
            value: -5.0,
        }];
        let result = simulate(&req).unwrap();
        assert_eq!(
            column(&result, 0),
            vec![Some(10.0), Some(10.0), Some(20.0), Some(20.0)]
        );
        assert!(result.notes.iter().any(|n| n.contains("record 16")));
    }

    #[test]
    fn muladd_and_mux5_follow_the_vendor_formulas_and_clamp_sel() {
        // #1: 2*3 + 4*5 + 0*0 = 26 ; #2 MUX5 selects IN(SEL) with SEL clamped to 1..5.
        let b1 = block(
            1,
            MULADD,
            vec![en(), cst(2.0), cst(3.0), cst(4.0), cst(5.0), open(), open()],
            vec![out_open()],
        );
        let mux = |index, sel: f64| {
            block(
                index,
                MUX5,
                vec![
                    en(),
                    cst(sel),
                    cst(10.0),
                    cst(20.0),
                    cst(30.0),
                    cst(40.0),
                    cst(50.0),
                ],
                vec![out_open()],
            )
        };
        let d = doc(
            vec![b1, mux(2, 2.0), mux(3, 0.0), mux(4, 9.0), mux(5, 3.9)],
            Vec::new(),
            1,
        );
        let watches = vec![
            ("sum".into(), out_watch(1, 1)),
            ("sel2".into(), out_watch(2, 1)),
            ("sel0".into(), out_watch(3, 1)),
            ("sel9".into(), out_watch(4, 1)),
            ("sel3.9".into(), out_watch(5, 1)),
        ];
        let result = simulate(&request(&d, 1, watches)).unwrap();
        let row = &result.rows[0].values;
        assert_eq!(row[0], Some(26.0));
        assert_eq!(row[1], Some(20.0));
        assert_eq!(row[2], Some(10.0), "SEL < 1 selects IN1");
        assert_eq!(row[3], Some(50.0), "SEL > 5 selects IN5");
        assert_eq!(row[4], Some(30.0), "SEL is truncated");
    }

    #[test]
    fn algfx_functions_and_undefined_results_are_zero() {
        let f = |index, fx: f64, a: f64, b: f64| {
            block(
                index,
                ALGFX,
                vec![en(), cst(fx), cst(a), cst(b)],
                vec![out_open()],
            )
        };
        let d = doc(
            vec![
                f(1, 10.0, 7.0, 2.0),
                f(2, 10.0, 7.0, 0.0),
                f(3, 1.0, -4.0, 0.0),
                f(4, 11.0, 7.9, 2.0),
                f(5, 12.0, 7.0, 3.0),
                f(6, 3.0, -1.0, 0.0),
                f(7, 5.0, 2.0, 10.0),
            ],
            Vec::new(),
            1,
        );
        let watches = (1..=7)
            .map(|i| (format!("f{i}"), out_watch(i, 1)))
            .collect();
        let r = simulate(&request(&d, 1, watches)).unwrap();
        assert_eq!(
            r.rows[0].values,
            vec![
                Some(3.5),
                Some(0.0),
                Some(4.0),
                Some(3.0),
                Some(1.0),
                Some(0.0),
                Some(1024.0)
            ]
        );
    }

    #[test]
    fn a_plant_follows_its_input_with_a_lag_and_a_dead_time() {
        let d = doc(Vec::new(), Vec::new(), 1);
        let run = |delay_s: f64| {
            let mut req = request(&d, 100, vec![("y".to_owned(), Watch::Point(2))]);
            // The input steps to 5 at the first cycle (the dead-time buffer starts at the initial input, 0).
            req.events = vec![Event {
                tick: 0,
                point: 1,
                value: 5.0,
            }];
            req.plants = vec![Plant {
                output: 2,
                input: 1,
                gain: 2.0,
                bias: 0.0,
                tau_s: 1.0,
                delay_s,
                initial: 0.0,
                min: f64::NEG_INFINITY,
                max: f64::INFINITY,
            }];
            column(&simulate(&req).unwrap(), 0)
        };
        // dt = 50 ms, tau = 1 s: y(n) = 10 (1 - 0.95^n).
        let y = run(0.0);
        assert_close(y[0].unwrap(), 0.5);
        assert_close(y[99].unwrap(), 10.0 * (1.0 - 0.95_f64.powi(100)));
        // One second of dead time = 20 cycles in which the output does not move.
        let y = run(1.0);
        assert_eq!(y[0], Some(0.0));
        assert_eq!(y[19], Some(0.0));
        assert_close(y[20].unwrap(), 0.5);
    }

    #[test]
    fn cmpr_uses_the_controllers_tolerance() {
        // [>, >=, ==, <=, <]
        assert_eq!(cmpr(2.0, 1.0), [true, true, false, false, false]);
        assert_eq!(cmpr(1.0, 2.0), [false, false, false, true, true]);
        assert_eq!(cmpr(1.0, 1.0), [false, true, true, true, false]);
        // Absolute tolerance near zero, relative for large same-sign operands.
        assert_eq!(cmpr(0.0, 5e-7), [false, true, true, true, false]);
        assert_eq!(cmpr(1e6, 1e6 + 0.5), [false, true, true, true, false]);
        assert_eq!(cmpr(-1e6, -1e6 - 0.5), [false, true, true, true, false]);
        assert_eq!(cmpr(1e6, 1e6 + 5.0), [false, false, false, true, true]);
        // Opposite signs compare exactly.
        assert_eq!(cmpr(-3.0, 4.0), [false, false, false, true, true]);
        assert_eq!(cmpr(3.0, -4.0), [true, true, false, false, false]);
    }

    #[test]
    fn cmpr_outputs_the_five_comparisons_and_and6_defaults_open_inputs_to_one() {
        let cmp = block(
            1,
            CMPR,
            vec![en(), cst(8.9), cst(8.4)],
            vec![out_open(), out_open(), out_open(), out_open(), out_open()],
        );
        // AND6 with only IN1 wired (others open -> 1), OR6 with everything open -> 0.
        let and = block(
            2,
            AND6,
            vec![en(), cst(1.0), open(), open(), open(), open(), open()],
            vec![out_open()],
        );
        let or = block(
            3,
            OR6,
            vec![en(), open(), open(), open(), open(), open(), open()],
            vec![out_open()],
        );
        let d = doc(vec![cmp, and, or], Vec::new(), 1);
        let watches = (1..=5)
            .map(|o| (format!("c{o}"), out_watch(1, o)))
            .chain([
                ("and".into(), out_watch(2, 1)),
                ("or".into(), out_watch(3, 1)),
            ])
            .collect();
        let r = simulate(&request(&d, 1, watches)).unwrap();
        // GT GE EQ LE LT = 1 1 0 0 0 (the vendor example IN1=8.9, IN2=8.4).
        assert_eq!(
            r.rows[0].values,
            vec![
                Some(1.0),
                Some(1.0),
                Some(0.0),
                Some(0.0),
                Some(0.0),
                Some(1.0),
                Some(0.0)
            ]
        );
    }

    #[test]
    fn ton_counts_cycles_not_seconds_and_resets_when_the_input_drops() {
        let ton = block(
            1,
            TON,
            vec![en(), pt(1), cst(3.0)],
            vec![out_open(), out_open()],
        );
        let d = doc(vec![ton], Vec::new(), 1);
        let mut req = request(
            &d,
            8,
            vec![
                ("q".into(), out_watch(1, 1)),
                ("et".into(), out_watch(1, 2)),
            ],
        );
        req.events = vec![
            Event {
                tick: 0,
                point: 1,
                value: 1.0,
            },
            Event {
                tick: 5,
                point: 1,
                value: 0.0,
            },
        ];
        let r = simulate(&req).unwrap();
        // IN=1 from tick 0: ET 1,2,3 -> Q=1 at the third execution; IN=0 at tick 5 clears both.
        assert_eq!(
            column(&r, 0)[..6],
            [
                Some(0.0),
                Some(0.0),
                Some(1.0),
                Some(1.0),
                Some(1.0),
                Some(0.0)
            ]
        );
        assert_eq!(
            column(&r, 1)[..6],
            [
                Some(1.0),
                Some(2.0),
                Some(3.0),
                Some(3.0),
                Some(3.0),
                Some(0.0)
            ]
        );
    }

    #[test]
    fn delay_feedback_is_the_first_order_filter_the_project_uses() {
        // F = a*x + (1-a)*DELAY.Q1(F); the MULADD runs before the DELAY, like CALC.
        let a = 0.25;
        let f = block(
            1,
            MULADD,
            vec![en(), cst(a), pt(1), cst(1.0 - a), open(), open(), open()],
            vec![out_open()],
        );
        let delay = block(
            2,
            DELAY,
            vec![en(), open()],
            vec![
                out_open(),
                out_open(),
                out_open(),
                out_open(),
                out_open(),
                out_open(),
            ],
        );
        let links = vec![link(512, 2, 0, 1, 4), link(513, 1, 0, 2, 1)];
        let d = doc(vec![f, delay], links, 1);
        let mut req = request(&d, 4, vec![("f".into(), out_watch(1, 1))]);
        req.initial = vec![(1, 8.0)];
        let r = simulate(&req).unwrap();
        // y1 = 2, y2 = 2*0.75+2 = 3.5, y3 = 4.625 ...
        let ys: Vec<f64> = column(&r, 0).into_iter().map(Option::unwrap).collect();
        assert!(
            (ys[0] - 2.0).abs() < 1e-12
                && (ys[1] - 3.5).abs() < 1e-12
                && (ys[2] - 4.625).abs() < 1e-12,
            "{ys:?}"
        );

        // The block-library reading adds one more cycle of lag.
        let mut req = request(&d, 4, vec![("f".into(), out_watch(1, 1))]);
        req.initial = vec![(1, 8.0)];
        req.delay = DelayMode::Previous;
        let lagged: Vec<f64> = column(&simulate(&req).unwrap(), 0)
            .into_iter()
            .map(Option::unwrap)
            .collect();
        assert!((lagged[1] - 2.0).abs() < 1e-12, "{lagged:?}");
    }

    #[test]
    fn sumx_integrates_over_the_program_period_and_clears() {
        let s = block(1, SUMX, vec![en(), cst(3600.0), pt(1)], vec![out_open()]);
        // Period 10 base cycles of 50 ms = 0.5 s: 3600 units/h... the block simply does IN * 0.5.
        let d = doc(vec![s], Vec::new(), 10);
        let mut req = request(&d, 31, vec![("sum".into(), out_watch(1, 1))]);
        req.events = vec![Event {
            tick: 25,
            point: 1,
            value: 1.0,
        }];
        let r = simulate(&req).unwrap();
        let sums = column(&r, 0);
        assert_eq!(sums[0], Some(1800.0), "runs at tick 0 only every 10 ticks");
        assert_eq!(sums[9], Some(1800.0));
        assert_eq!(sums[10], Some(3600.0));
        assert_eq!(sums[20], Some(5400.0));
        assert_eq!(sums[30], Some(0.0), "CLR=1 zeroes the sum");
    }

    #[test]
    fn ltch_truth_table() {
        let l = block(
            1,
            LTCH,
            vec![en(), pt(1), pt(2)],
            vec![out_open(), out_open()],
        );
        let d = doc(vec![l], Vec::new(), 1);
        let mut req = request(
            &d,
            5,
            vec![
                ("rs".into(), out_watch(1, 1)),
                ("sr".into(), out_watch(1, 2)),
            ],
        );
        req.events = vec![
            Event {
                tick: 0,
                point: 1,
                value: 1.0,
            }, // S=1 R=0 -> 1 1
            Event {
                tick: 1,
                point: 1,
                value: 0.0,
            }, // hold
            Event {
                tick: 2,
                point: 2,
                value: 1.0,
            }, // R=1 -> 0 0
            Event {
                tick: 3,
                point: 1,
                value: 1.0,
            }, // S=1 R=1 -> RS 0, SR 1
            Event {
                tick: 4,
                point: 1,
                value: 0.0,
            },
            Event {
                tick: 4,
                point: 2,
                value: 0.0,
            }, // hold 0 1
        ];
        let r = simulate(&req).unwrap();
        assert_eq!(
            column(&r, 0),
            [Some(1.0), Some(1.0), Some(0.0), Some(0.0), Some(0.0)]
        );
        assert_eq!(
            column(&r, 1),
            [Some(1.0), Some(1.0), Some(0.0), Some(1.0), Some(1.0)]
        );
    }

    #[test]
    fn unsupported_blocks_make_their_outputs_unknown_and_unknown_propagates() {
        let pid = block(1, 999, vec![en(), open()], vec![out_open()]);
        let add = block(
            2,
            MULADD,
            vec![en(), cst(1.0), open(), cst(1.0), cst(2.0), open(), open()],
            vec![out_open()],
        );
        let d = doc(vec![pid, add], vec![link(512, 1, 0, 2, 2)], 1);
        let r = simulate(&request(
            &d,
            1,
            vec![
                ("pid".into(), out_watch(1, 1)),
                ("sum".into(), out_watch(2, 1)),
            ],
        ))
        .unwrap();
        assert_eq!(r.rows[0].values, vec![None, None]);
        assert_eq!(r.unsupported, vec!["P#1 type#999".to_owned()]);
    }

    #[test]
    fn a_block_with_en_zero_holds_and_a_run_order_decides_who_sees_this_cycle() {
        // #2 reads #1's output through a link; run order [2, 1] makes it see last cycle's value.
        let one = block(1, MOVE, vec![en(), cst(7.0)], vec![out_open()]);
        let two = block(2, MOVE, vec![en(), open()], vec![out_open()]);
        let d = doc(vec![one, two], vec![link(512, 1, 0, 2, 1)], 1);
        let watches = vec![("seen".into(), out_watch(2, 1))];
        let by_index = simulate(&request(&d, 2, watches.clone())).unwrap();
        assert_eq!(column(&by_index, 0), [Some(7.0), Some(7.0)]);

        let mut units = UnitOrder::default();
        units
            .blocks
            .insert(9, [(1, 20), (2, 10)].into_iter().collect());
        let mut req = request(&d, 2, watches);
        req.order = OrderMode::Unit;
        req.units = Some(&units);
        let by_unit = simulate(&req).unwrap();
        assert_eq!(
            column(&by_unit, 0),
            [Some(0.0), Some(7.0)],
            "reader runs first -> one cycle late"
        );
        assert!(by_unit.notes.iter().any(|n| n.contains("differs")));

        // EN = 0 keeps the previous outputs.
        let held = block(1, MOVE, vec![pt(5), cst(7.0)], vec![out_open()]);
        let d = doc(vec![held], Vec::new(), 1);
        let mut req = request(&d, 3, vec![("q".into(), out_watch(1, 1))]);
        req.initial = vec![(5, 1.0)];
        req.events = vec![Event {
            tick: 1,
            point: 5,
            value: 0.0,
        }];
        let r = simulate(&req).unwrap();
        assert_eq!(column(&r, 0), [Some(7.0), Some(7.0), Some(7.0)]);
    }

    #[test]
    fn watching_an_input_shows_what_the_block_saw_not_what_the_point_holds_now() {
        // #1 reads point 7; #2 (runs later) writes point 7 = 5. Block #1 sees last cycle's value.
        let reader = block(1, MOVE, vec![en(), pt(7)], vec![out_open()]);
        let writer = block(2, MOVE, vec![en(), cst(5.0)], vec![out_pt(7)]);
        let d = doc(vec![reader, writer], Vec::new(), 1);
        let watches = vec![
            (
                "seen".into(),
                Watch::BlockIn {
                    pou: "P".into(),
                    block: 1,
                    pin: 2,
                },
            ),
            ("now".into(), Watch::Point(7)),
        ];
        let mut req = request(&d, 3, watches);
        req.initial = vec![(7, 1.0)];
        let r = simulate(&req).unwrap();
        assert_eq!(column(&r, 0), [Some(1.0), Some(5.0), Some(5.0)]);
        assert_eq!(column(&r, 1), [Some(5.0), Some(5.0), Some(5.0)]);
    }

    #[test]
    fn points_nobody_set_read_as_zero_but_are_reported() {
        let add = block(
            1,
            MULADD,
            vec![en(), cst(1.0), pt(3), open(), open(), open(), open()],
            vec![out_pt(4)],
        );
        let d = doc(vec![add], Vec::new(), 1);
        let tags: TagMap = [(
            3u32,
            TagInfo {
                tag: "SENSOR".to_owned(),
                comment: String::new(),
                engineering_low: None,
                engineering_high: None,
            },
        )]
        .into_iter()
        .collect();
        let mut req = request(&d, 1, vec![("out".into(), Watch::Point(4))]);
        req.tags = Some(&tags);
        let r = simulate(&req).unwrap();
        assert_eq!(r.defaulted_points, vec!["SENSOR".to_owned()]);
        assert_eq!(r.rows[0].values[0], Some(0.0));
        assert_eq!(written_points(&d, &[]), vec![4]);
    }

    /// Inputs of DVDRV in vendor order after EN: OM DF ESD OE AM STP OP1 OP2 CL1 CL2 OPF CLF DOT.
    #[allow(clippy::too_many_arguments)]
    fn drive_ins(
        om: f64,
        df: f64,
        esd: f64,
        oe: f64,
        op1: f64,
        cl1: f64,
        opf: f64,
        clf: f64,
        dot: f64,
    ) -> Vec<f64> {
        vec![
            1.0, om, df, esd, oe, 0.0, 0.0, op1, 0.0, cl1, 0.0, opf, clf, dot,
        ]
    }

    #[test]
    fn dvdrv_opens_on_the_rising_edge_and_succeeds_when_the_feedback_arrives() {
        let mut state = dvdrv::State::default();
        let step = |state: &mut dvdrv::State, ins: &[f64]| dvdrv::step(state, ins, 100, 500.0);
        // Idle, ready.
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 3.0)
            ),
            [0.0, 0.0, 0.0, 5.0]
        );
        // OP1 rises: QOC = QOP = 1, DS = opening.
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 3.0)
            ),
            [1.0, 1.0, 0.0, 7.0]
        );
        // OP1 stays high: no new trigger. Feedback arrives: QOP drops, QOC stays, DS = open.
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 3.0)
            ),
            [1.0, 0.0, 0.0, 8.0]
        );
        // Hold.
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 3.0)
            ),
            [1.0, 0.0, 0.0, 8.0]
        );
        // CL1 rises: QOC = 0, QCL = 1; closed feedback: QCL = 0, DS = closed.
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 3.0)
            ),
            [0.0, 0.0, 1.0, 10.0]
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 3.0)
            ),
            [0.0, 0.0, 0.0, 11.0]
        );
    }

    #[test]
    fn dvdrv_succeeds_on_the_trigger_execution_when_the_feedback_is_already_there() {
        let step = |state: &mut dvdrv::State, ins: &[f64]| dvdrv::step(state, ins, 100, 500.0);
        // Vendor simulation: SR1 = 1 together with the run feedback -> Q = 1, QOP = 0, DS = 8 at once.
        let mut state = dvdrv::State::default();
        step(
            &mut state,
            &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 6.0),
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 6.0)
            ),
            [1.0, 0.0, 0.0, 8.0]
        );
        // Stop with the closed feedback absent: closing, then (CLF still 0) the stop pulse drops.
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 6.0)
            ),
            [0.0, 0.0, 1.0, 10.0]
        );
        // Closing succeeds the moment the feedback is there, also on the trigger execution.
        let mut state = dvdrv::State::default();
        step(
            &mut state,
            &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 6.0),
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 6.0)
            ),
            [0.0, 0.0, 0.0, 11.0]
        );
    }

    #[test]
    fn dvdrv_status_follows_the_feedbacks_when_nothing_is_being_driven() {
        let step = |state: &mut dvdrv::State, ins: &[f64]| dvdrv::step(state, ins, 100, 500.0);
        let mut state = dvdrv::State::default();
        let ds = |state: &mut dvdrv::State, opf: f64, clf: f64| {
            step(
                state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, opf, clf, 6.0),
            )[3]
        };
        assert_eq!(ds(&mut state, 0.0, 0.0), 5.0);
        assert_eq!(ds(&mut state, 1.0, 0.0), 8.0);
        assert_eq!(ds(&mut state, 0.0, 1.0), 11.0);
        assert_eq!(ds(&mut state, 1.0, 1.0), 13.0);
        // A fault code is latched (vendor simulation: DS = 9 and ERR = 1 stayed for further steps with the
        // closed feedback present) until a new command replaces it.
        let mut state = dvdrv::State::default();
        let closed_not_open = drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 2.0);
        let start_unanswered = drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 2.0);
        step(&mut state, &closed_not_open);
        step(&mut state, &start_unanswered);
        step(&mut state, &start_unanswered);
        for _ in 0..4 {
            assert_eq!(step(&mut state, &start_unanswered)[3], 9.0);
        }
        // A new start with the feedback present clears it.
        step(
            &mut state,
            &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 2.0),
        );
        let restart = drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 2.0);
        assert_eq!(step(&mut state, &restart)[3], 8.0);
    }

    #[test]
    fn dvdrv_times_out_and_the_overrides_win() {
        let step = |state: &mut dvdrv::State, ins: &[f64]| dvdrv::step(state, ins, 100, 500.0);
        // No feedback within DOT = 2 executions after the trigger: open fault, outputs off.
        let mut state = dvdrv::State::default();
        step(
            &mut state,
            &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 2.0),
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 2.0)
            ),
            [1.0, 1.0, 0.0, 7.0]
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 2.0)
            )[3],
            7.0
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 2.0)
            ),
            [0.0, 0.0, 0.0, 9.0]
        );

        // Local (OM = 0), fault (DF = 1), emergency stop (ESD = 1), operation forbidden (OE = 0, outputs hold).
        let mut state = dvdrv::State::default();
        step(
            &mut state,
            &drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 3.0),
        );
        step(
            &mut state,
            &drive_ins(1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 3.0),
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 3.0)
            ),
            [1.0, 1.0, 0.0, 4.0],
            "OE = 0 holds"
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 3.0)
            ),
            [0.0, 0.0, 1.0, 3.0],
            "ESD: QCL = 1"
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 3.0)
            ),
            [0.0, 0.0, 0.0, 2.0],
            "DF beats ESD"
        );
        assert_eq!(
            step(
                &mut state,
                &drive_ins(0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 3.0)
            ),
            [0.0, 0.0, 0.0, 1.0],
            "OM = 0 beats everything"
        );
    }

    #[test]
    fn dvdrv_stop_and_interlock_mode_follow_the_controller_code() {
        // From the controller code, not yet measured in the vendor simulation.
        let step = |state: &mut dvdrv::State, ins: &[f64]| dvdrv::step(state, ins, 100, 500.0);
        let mut state = dvdrv::State::default();
        let idle = drive_ins(1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 3.0);
        assert_eq!(step(&mut state, &idle), [0.0, 0.0, 0.0, 5.0]);
        // STP != 0: DS = 6, nothing driven.
        let mut stp = idle.clone();
        stp[6] = 1.0;
        assert_eq!(step(&mut state, &stp), [0.0, 0.0, 0.0, 6.0]);
        // AM = 1: OP2 opens (DS 7, QOC and QOP), the feedback ends it (DS 8).
        let mut am = idle.clone();
        am[5] = 1.0;
        am[8] = 1.0;
        assert_eq!(step(&mut state, &am), [1.0, 1.0, 0.0, 7.0]);
        am[11] = 1.0;
        assert_eq!(step(&mut state, &am), [1.0, 0.0, 0.0, 8.0]);
        // OP2 and CL2 rising together: both commands, DS 13.
        let mut state = dvdrv::State::default();
        step(&mut state, &idle);
        let mut both = idle.clone();
        both[5] = 1.0;
        both[8] = 1.0;
        both[10] = 1.0;
        assert_eq!(step(&mut state, &both)[3], 13.0);
        // A missing input is unknown.
        let mut bad = idle.clone();
        bad[1] = f64::NAN;
        assert!(step(&mut state, &bad).iter().all(|v| v.is_nan()));
    }

    #[test]
    fn a_function_block_instance_runs_its_body_with_its_own_variables() {
        use crate::{ApuPouKind, ApuVariable, ApuVariableSection};
        let var = |name: &str, initial: &str| ApuVariable {
            name: name.to_owned(),
            address: None,
            data_type: Some("INT".to_owned()),
            retain: false,
            initial: Some(initial.to_owned()),
            comment: None,
        };
        let local = |direction, kind_code: i64, reference: i64| {
            let mut p = pin(direction, ApuPinKind::LocalVariable, reference, None);
            p.kind_code = kind_code;
            p
        };
        // FB F: VAR_INPUT A (default 7), B; VAR_OUTPUT Q. Body: Q = A + B via MULADD (K1 = K2 = 1).
        let body = block(
            1,
            MULADD,
            vec![
                en(),
                cst(1.0),
                local(ApuPinDirection::Input, 4, 1), // VAR_INPUT[0] = A (1-based)
                cst(1.0),
                local(ApuPinDirection::Input, 4, 2), // VAR_INPUT[1] = B
                open(),
                open(),
            ],
            vec![local(ApuPinDirection::Output, 5, 0)], // VAR_OUTPUT[0] = Q (0-based)
        );
        let mut fb = doc(vec![body], Vec::new(), 1).pous.remove(0);
        fb.name = "F".to_owned();
        fb.kind = ApuPouKind::FunctionBlock;
        fb.number = 0;
        fb.variables = vec![
            ApuVariableSection {
                kind: "VAR_INPUT".to_owned(),
                variables: vec![var("A", "7"), var("B", "0")],
            },
            ApuVariableSection {
                kind: "VAR_OUTPUT".to_owned(),
                variables: vec![var("Q", "0")],
            },
        ];
        // Instance: A left open (keeps its declared 7), B from point 5; Q written to point 6.
        let mut instance = block(1, 0, vec![en(), open(), pt(5)], vec![out_pt(6)]);
        instance.instance_of = Some("F".to_owned());
        let mut d = doc(vec![instance], Vec::new(), 1);
        d.pous.insert(0, fb);

        let watches = vec![
            ("q".into(), Watch::Point(6)),
            (
                "A".into(),
                Watch::Variable {
                    pou: "P".into(),
                    block: 1,
                    name: "A".into(),
                },
            ),
            (
                "Q".into(),
                Watch::Variable {
                    pou: "P".into(),
                    block: 1,
                    name: "Q".into(),
                },
            ),
        ];
        let mut req = request(&d, 3, watches);
        req.initial = vec![(5, 3.0)];
        req.events = vec![Event {
            tick: 2,
            point: 5,
            value: 10.0,
        }];
        let r = simulate(&req).unwrap();
        assert_eq!(
            column(&r, 0),
            [Some(10.0), Some(10.0), Some(17.0)],
            "7 (default A) + B"
        );
        assert_eq!(column(&r, 1), [Some(7.0), Some(7.0), Some(7.0)]);
        assert!(r.unsupported.is_empty(), "{:?}", r.unsupported);

        // A watch on an unknown variable or on a non-instance is refused.
        let bad = vec![(
            "x".into(),
            Watch::Variable {
                pou: "P".into(),
                block: 1,
                name: "NOPE".into(),
            },
        )];
        assert!(simulate(&request(&d, 1, bad)).is_err());
    }

    /// Inputs of PID1 after EN: SV PV PS AM MV KP TI TD IS HS LS DE MH ML.
    #[allow(clippy::too_many_arguments)]
    fn pid_ins(
        sv: f64,
        pv: f64,
        ps: f64,
        am: f64,
        mv: f64,
        kp: f64,
        ti: f64,
        hs: f64,
        ls: f64,
    ) -> Vec<f64> {
        vec![
            1.0, sv, pv, ps, am, mv, kp, ti, 0.0, 100.0, hs, ls, 0.0, 100.0, 0.0,
        ]
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-3, "{actual} != {expected}");
    }

    #[test]
    fn pid1_bumpless_switch_reverse_acting_proportional_step() {
        // Vendor simulation, PRG001 PID #1: KP = 1, TI = 100000, SV = PV = 8, PS = 0, MV = 30.
        let mut st = pid::State::default();
        let ts = 0.5;
        for _ in 0..3 {
            assert_close(
                pid::step(
                    &mut st,
                    &pid_ins(8.0, 8.0, 0.0, 1.0, 30.0, 1.0, 100000.0, 100.0, 0.0),
                    ts,
                ),
                30.0,
            );
        }
        let auto = |st: &mut pid::State, pv: f64| {
            pid::step(
                st,
                &pid_ins(8.0, pv, 0.0, 0.0, 30.0, 1.0, 100000.0, 100.0, 0.0),
                ts,
            )
        };
        assert_close(auto(&mut st, 8.0), 30.0); // 1
        assert_close(auto(&mut st, 8.0), 30.0); // 2
        assert_close(auto(&mut st, 6.0), 32.0); // 3: PV down by 2 -> Q up by 2
        for _ in 0..3 {
            assert_close(auto(&mut st, 6.0), 32.0); // 4 5 6
        }
    }

    #[test]
    fn pid1_takes_sv_as_pv_only_on_the_switching_execution() {
        // Measured: SV = 50, PV = 8, KP = 5 -> 30 on the switching step, then the SV pin is read again:
        // e = 42, dQ = 210, limited to MH = 100.
        let mut st = pid::State::default();
        let ts = 0.5;
        pid::step(
            &mut st,
            &pid_ins(50.0, 8.0, 0.0, 1.0, 30.0, 5.0, 100000.0, 100.0, 0.0),
            ts,
        );
        let auto = |st: &mut pid::State, pv: f64| {
            pid::step(
                st,
                &pid_ins(50.0, pv, 0.0, 0.0, 30.0, 5.0, 100000.0, 100.0, 0.0),
                ts,
            )
        };
        assert_close(auto(&mut st, 8.0), 30.0);
        assert_close(auto(&mut st, 8.0), 100.0);
        assert_close(auto(&mut st, 6.0), 100.0);
        assert_close(auto(&mut st, 6.0), 100.0);
    }

    #[test]
    fn pid1_direct_acting_follows_pv() {
        // Measured (PS = 1): PV down by 2 -> Q down by 2.
        let mut st = pid::State::default();
        let ts = 0.5;
        pid::step(
            &mut st,
            &pid_ins(8.0, 8.0, 1.0, 1.0, 30.0, 1.0, 100000.0, 100.0, 0.0),
            ts,
        );
        assert_close(
            pid::step(
                &mut st,
                &pid_ins(8.0, 8.0, 1.0, 0.0, 30.0, 1.0, 100000.0, 100.0, 0.0),
                ts,
            ),
            30.0,
        );
        assert_close(
            pid::step(
                &mut st,
                &pid_ins(8.0, 6.0, 1.0, 0.0, 30.0, 1.0, 100000.0, 100.0, 0.0),
                ts,
            ),
            28.0,
        );
        assert_close(
            pid::step(
                &mut st,
                &pid_ins(8.0, 6.0, 1.0, 0.0, 30.0, 1.0, 100000.0, 100.0, 0.0),
                ts,
            ),
            28.0,
        );
    }

    #[test]
    fn pid1_integral_uses_the_program_period_and_acts_on_the_first_step() {
        // Measured: KP = 2, TI = 10, SV = 10, PV 10 -> 5 (e = 5): 40.5, then +0.5 per execution (Ts = 0.5 s).
        let mut st = pid::State::default();
        let ts = 0.5;
        let ins = |pv: f64, am: f64| pid_ins(10.0, pv, 0.0, am, 30.0, 2.0, 10.0, 100.0, 0.0);
        pid::step(&mut st, &ins(10.0, 1.0), ts);
        assert_close(pid::step(&mut st, &ins(10.0, 0.0), ts), 30.0);
        let q: Vec<f64> = (0..6)
            .map(|_| pid::step(&mut st, &ins(5.0, 0.0), ts))
            .collect();
        for (i, expected) in [40.5, 41.0, 41.5, 42.0, 42.5, 43.0].into_iter().enumerate() {
            assert_close(q[i], expected);
        }
    }

    #[test]
    fn pid1_normalises_the_error_by_hs_minus_ls() {
        // Measured on PID #92 (HS = 100, LS = -100, PS = 1): PV -20 -> -40 moves Q 30 -> 20 (not 10).
        let mut st = pid::State::default();
        let ts = 0.5;
        let ins =
            |pv: f64, am: f64| pid_ins(-20.0, pv, 1.0, am, 30.0, 1.0, 100000.0, 100.0, -100.0);
        pid::step(&mut st, &ins(-20.0, 1.0), ts);
        assert_close(pid::step(&mut st, &ins(-20.0, 0.0), ts), 30.0);
        assert_close(pid::step(&mut st, &ins(-40.0, 0.0), ts), 20.0);
    }

    #[test]
    fn pid1_clamps_manual_and_auto_output_to_ml_and_mh() {
        let ts = 0.5;
        let with_limits = |sv: f64, pv: f64, am: f64, mv: f64, mh: f64, ml: f64| {
            let mut v = pid_ins(sv, pv, 0.0, am, mv, 10.0, 100000.0, 100.0, 0.0);
            v[13] = mh;
            v[14] = ml;
            v
        };
        // Manual output is limited too (from the controller code), MH is capped at 100 and ML floored at 0.
        let mut st = pid::State::default();
        assert_close(
            pid::step(&mut st, &with_limits(8.0, 8.0, 1.0, 150.0, 100.0, 0.0), ts),
            100.0,
        );
        assert_close(
            pid::step(&mut st, &with_limits(8.0, 8.0, 1.0, 80.0, 50.0, 0.0), ts),
            50.0,
        );
        assert_close(
            pid::step(&mut st, &with_limits(8.0, 8.0, 1.0, 5.0, 100.0, 10.0), ts),
            10.0,
        );
        assert_close(
            pid::step(&mut st, &with_limits(8.0, 8.0, 1.0, 30.0, 500.0, -20.0), ts),
            30.0,
        );
        // Auto: the output follows its limits (MH = 50 caps, ML = 10 floors).
        let mut st = pid::State::default();
        pid::step(&mut st, &with_limits(8.0, 8.0, 1.0, 30.0, 50.0, 10.0), ts);
        pid::step(&mut st, &with_limits(8.0, 8.0, 0.0, 30.0, 50.0, 10.0), ts);
        assert_close(
            pid::step(&mut st, &with_limits(8.0, 7.0, 0.0, 30.0, 50.0, 10.0), ts),
            40.0,
        );
        assert_close(
            pid::step(&mut st, &with_limits(8.0, 1.0, 0.0, 30.0, 50.0, 10.0), ts),
            50.0,
        );
        assert_close(
            pid::step(&mut st, &with_limits(8.0, 90.0, 0.0, 30.0, 50.0, 10.0), ts),
            10.0,
        );
        // A missing input is unknown.
        let mut manual = pid_ins(8.0, 8.0, 0.0, 1.0, f64::NAN, 1.0, 10.0, 100.0, 0.0);
        manual[5] = f64::NAN;
        assert!(pid::step(&mut st, &manual, ts).is_nan());
    }

    #[test]
    fn pid1_derivative_acts_on_the_second_difference_of_the_measurement() {
        // From the controller code: dQ += KP / Ts * TD * (PV% - 2 PV%(n-1) + PV%(n-2)).
        // KP = 1, TD = 2, Ts = 0.5 s -> a factor 4 on the second difference; TI is huge.
        let ts = 0.5;
        let ins = |pv: f64, am: f64| {
            let mut v = pid_ins(50.0, pv, 0.0, am, 60.0, 1.0, 100000.0, 100.0, 0.0);
            v[8] = 2.0;
            v
        };
        let mut st = pid::State::default();
        assert_close(pid::step(&mut st, &ins(50.0, 1.0), ts), 60.0);
        assert_close(pid::step(&mut st, &ins(50.0, 1.0), ts), 60.0);
        assert_close(pid::step(&mut st, &ins(50.0, 0.0), ts), 60.0); // bumpless
                                                                     // PV 50 -> 40: e = 10 (+10), dd = 40 - 100 + 50 = -10 (-40): Q 60 -> 30.
        assert_close(pid::step(&mut st, &ins(40.0, 0.0), ts), 30.0);
        // PV stays: e unchanged, dd = 40 - 80 + 50 = +10 (+40): Q -> 70.
        assert_close(pid::step(&mut st, &ins(40.0, 0.0), ts), 70.0);
        // dd = 40 - 80 + 40 = 0.
        assert_close(pid::step(&mut st, &ins(40.0, 0.0), ts), 70.0);
        // PS = 1 negates e and dd.
        let direct = |pv: f64, am: f64| {
            let mut v = pid_ins(50.0, pv, 1.0, am, 60.0, 1.0, 100000.0, 100.0, 0.0);
            v[8] = 2.0;
            v
        };
        let mut st = pid::State::default();
        for _ in 0..2 {
            pid::step(&mut st, &direct(50.0, 1.0), ts);
        }
        pid::step(&mut st, &direct(50.0, 0.0), ts);
        assert_close(pid::step(&mut st, &direct(40.0, 0.0), ts), 90.0);
    }

    #[test]
    fn pid1_dead_band_accumulates_increments_until_they_exceed_de() {
        // DE = 5: the increments are summed and only applied once |sum| > 5, then the sum restarts.
        let ts = 0.5;
        let ins = |pv: f64, am: f64| {
            let mut v = pid_ins(8.0, pv, 0.0, am, 30.0, 1.0, 100000.0, 100.0, 0.0);
            v[12] = 5.0;
            v
        };
        let mut st = pid::State::default();
        pid::step(&mut st, &ins(8.0, 1.0), ts);
        assert_close(pid::step(&mut st, &ins(8.0, 0.0), ts), 30.0);
        assert_close(pid::step(&mut st, &ins(6.0, 0.0), ts), 30.0); // dQ = 2, held back
        assert_close(pid::step(&mut st, &ins(2.0, 0.0), ts), 36.0); // dQ = 4 more: 6 > 5 applied
        assert_close(pid::step(&mut st, &ins(2.0, 0.0), ts), 36.0);
    }

    #[test]
    fn pid1_integral_is_switched_off_beyond_is_in_percent_of_the_range() {
        // SV = 70, PV = 10: |e| = 60 %. With IS = 100 the integral acts (KP*Ts/TI*e = 3), with IS = 50 it does not.
        let ts = 0.5;
        let run = |is: f64| {
            let ins = |am: f64| {
                let mut v = pid_ins(70.0, 10.0, 0.0, am, 30.0, 1.0, 10.0, 100.0, 0.0);
                v[9] = is;
                v
            };
            let mut st = pid::State::default();
            pid::step(&mut st, &ins(1.0), ts);
            pid::step(&mut st, &ins(0.0), ts);
            pid::step(&mut st, &ins(0.0), ts)
        };
        assert_close(run(100.0), 93.0);
        assert_close(run(50.0), 90.0);
    }

    #[test]
    fn pid1_writes_pv_back_to_sv_and_q_back_to_mv_on_the_mode_switches() {
        let ts = 0.5;
        let mut st = pid::State::default();
        pid::step(
            &mut st,
            &pid_ins(50.0, 8.0, 0.0, 1.0, 30.0, 5.0, 100000.0, 100.0, 0.0),
            ts,
        );
        assert!(st.take_writebacks().is_empty());
        // Manual -> auto: PV goes into the SV pin (pin 1 after EN).
        pid::step(
            &mut st,
            &pid_ins(50.0, 8.0, 0.0, 0.0, 30.0, 5.0, 100000.0, 100.0, 0.0),
            ts,
        );
        assert_eq!(st.take_writebacks(), vec![(1, 8.0)]);
        pid::step(
            &mut st,
            &pid_ins(8.0, 8.0, 0.0, 0.0, 30.0, 5.0, 100000.0, 100.0, 0.0),
            ts,
        );
        assert!(st.take_writebacks().is_empty());
        // Auto -> manual: Q goes into the MV pin (pin 5), and Q holds even though MV says otherwise.
        let q = pid::step(
            &mut st,
            &pid_ins(8.0, 8.0, 0.0, 1.0, 77.0, 5.0, 100000.0, 100.0, 0.0),
            ts,
        );
        assert_close(q, 30.0);
        assert_eq!(st.take_writebacks(), vec![(5, 30.0)]);
        // The next manual execution follows the MV pin.
        assert_close(
            pid::step(
                &mut st,
                &pid_ins(8.0, 8.0, 0.0, 1.0, 77.0, 5.0, 100000.0, 100.0, 0.0),
                ts,
            ),
            77.0,
        );
    }

    /// PID #1 of PRG001 as a program: SV from point 1 (directly, or through a MOVE that runs after the PID).
    fn pid_program(with_move: bool) -> ApuDocument {
        let sv_pin = if with_move { open() } else { pt(1) };
        let pid_block = block(
            1,
            PID1,
            vec![
                en(),
                sv_pin,
                pt(2),
                pt(3),
                pt(4),
                pt(5),
                pt(6),
                pt(7),
                pt(8),
                cst(100.0),
                cst(100.0),
                cst(0.0),
                cst(0.0),
                cst(100.0),
                cst(0.0),
            ],
            vec![out_open()],
        );
        if with_move {
            let mv = block(2, MOVE, vec![en(), pt(1)], vec![out_open()]);
            doc(vec![pid_block, mv], vec![link(512, 2, 0, 1, 1)], 10)
        } else {
            doc(vec![pid_block], Vec::new(), 10)
        }
    }

    #[test]
    fn a_move_in_front_of_sv_undoes_the_bumpless_transfer_a_direct_point_keeps_it() {
        // SV = 50, PV = 8, KP = 5, manual 30 -> auto at the second execution (vendor simulation: 30, then 100 with
        // the MOVE; with the SV pin on the record point the write-back changes the point itself).
        let run = |with_move: bool| {
            let d = pid_program(with_move);
            let watches = vec![
                ("q".to_owned(), out_watch(1, 1)),
                ("sv".to_owned(), Watch::Point(1)),
            ];
            let mut req = request(&d, 31, watches);
            req.every = 10;
            req.initial = vec![
                (1, 50.0),
                (2, 8.0),
                (3, 0.0),
                (4, 1.0),
                (5, 30.0),
                (6, 5.0),
                (7, 100000.0),
                (8, 0.0),
            ];
            req.events = vec![Event {
                tick: 10,
                point: 4,
                value: 0.0,
            }];
            let r = simulate(&req).unwrap();
            (column(&r, 0), column(&r, 1))
        };
        let (q, sv) = run(true);
        assert_eq!(
            q[..4],
            [Some(30.0), Some(30.0), Some(100.0), Some(100.0)],
            "{q:?}"
        );
        assert_eq!(sv[1], Some(50.0), "the operator's SV point is untouched");
        let (q, sv) = run(false);
        assert_eq!(
            q[..4],
            [Some(30.0), Some(30.0), Some(30.0), Some(30.0)],
            "{q:?}"
        );
        assert_eq!(sv[1], Some(8.0), "PV was written into the SV point");
    }

    #[test]
    fn bad_requests_are_refused() {
        let d = doc(
            vec![block(1, MOVE, vec![en(), cst(1.0)], vec![out_open()])],
            Vec::new(),
            1,
        );
        assert!(simulate(&request(&d, 1, vec![("x".into(), out_watch(9, 1))])).is_err());
        assert!(simulate(&request(&d, 1, vec![("x".into(), out_watch(1, 4))])).is_err());
        let mut req = request(&d, 1, Vec::new());
        req.pous = vec!["NOPE".to_owned()];
        assert!(simulate(&req).is_err());
        let mut req = request(&d, 1, Vec::new());
        req.every = 0;
        assert!(simulate(&req).is_err());
    }
}
