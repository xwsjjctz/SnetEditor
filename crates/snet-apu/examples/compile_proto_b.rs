//! Compiler feasibility study, step B (not product code): derive the 0x44-byte unit
//! headers from `CtrlPrjSrc.iec` + `ArithID.def` + `Dodef_0.sfb` and compare field by field with
//! the vendor-compiled units in `eng00002.prj.ext`.
//!
//! Provenance review pending. This prototype was described as a port. Its
//! output comparisons establish agreement only for the fields checked.
//!
//! Covered: ordinary library blocks of PROGRAMs, and the expansion of FUNCTION_BLOCK instances
//! (body blocks of the definition, one copy per instance, ids from the `ArithID.def` tail).
//! Not covered: root/task/program/interface units, scheduling links (+0x40/+0x42), ST-compiled
//! code, anything that is not a plain library block.
//!
//! `cargo run -p snet-apu --example compile_proto_b -- <DataNN dir> <System dir> [-v]`
//! `DUMP_UNITS=1,2,3` prints decoded vendor units. Read-only.

use snet_apu::iec::{parse_document, ApuBlock, ApuPinKind, ApuPou, ApuPouKind};
use snet_protocol::decode_project_file;
#[path = "compile_proto_a.rs"]
#[allow(dead_code)]
mod a;

use std::{collections::HashMap, env, fs, path::PathBuf};

// ---------------------------------------------------------------- Dodef_0.sfb
#[derive(Clone, Debug, Default)]
struct Leg {
    dtype: u32,
    value: f64,
    prsv: u16,
    flags: u16,
}
#[derive(Clone, Debug, Default)]
struct Method {
    name: String,
    legs: [Vec<Leg>; 3], // in, out, inner
}

fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn rd16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}

/// Loader layout of `Dodef_%d.sfb` (observed in the samples): `u16 groups`, groups of 0x4c,
/// `u16 methods`, then per method a 0x704-byte head (+0x6d4/+0x6d8/+0x6dc = leg counts) followed
/// by 0x28-byte legs (input legs may carry `u16@+0x24` enum entries of 0x14 bytes).
fn parse_dodef(b: &[u8]) -> HashMap<u32, Method> {
    let mut p = 0;
    let groups = rd16(b, p) as usize;
    p += 2 + groups * 0x4c;
    let n = rd16(b, p) as usize;
    p += 2;
    let mut out = HashMap::new();
    for _ in 0..n {
        let raw = &b[p..p + 0x704];
        p += 0x704;
        let id = rd32(raw, 0);
        let name: String = raw[0xc..0x1c]
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as char)
            .collect();
        let counts = [
            rd32(raw, 0x6d4) as usize,
            rd32(raw, 0x6d8) as usize,
            rd32(raw, 0x6dc) as usize,
        ];
        let mut m = Method {
            name,
            ..Default::default()
        };
        for g in 0..3 {
            for _ in 0..counts[g] {
                let l = &b[p..p + 0x28];
                p += 0x28;
                let dtype = rd32(l, 0x10);
                let raw_value = f64::from_le_bytes(l[0x18..0x20].try_into().unwrap());
                let value = if dtype == 0 {
                    raw_value
                } else {
                    raw_value.trunc()
                };
                m.legs[g].push(Leg {
                    dtype,
                    value,
                    prsv: rd16(l, 0x20),
                    flags: rd16(l, 0x22),
                });
                if g == 0 {
                    p += rd16(l, 0x24) as usize * 0x14;
                }
            }
        }
        out.insert(id, m);
    }
    assert!(p <= b.len(), "dodef overrun {p} > {}", b.len());
    eprintln!("dodef: {n} methods, parsed to {p} of {} bytes", b.len());
    out
}

// ---------------------------------------------------------------- ArithID.def
type Blocks = HashMap<u32, Vec<u32>>;

struct Arith {
    /// pou number -> task unit (first list)
    programs: HashMap<u32, u32>,
    /// pou number -> program unit (second list)
    pou_units: HashMap<u32, u32>,
    /// pou number -> block index -> run units
    sections: HashMap<u32, Blocks>,
    /// FB instance expansions keyed by the instance's first interface unit: FB block index -> units
    expansions: HashMap<u32, Blocks>,
}

fn parse_arith(arith: &[u8]) -> Arith {
    let w: Vec<u32> = arith[0x40..]
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect();
    let n = w[0] as usize;
    let programs = (0..n).map(|k| (w[1 + 3 * k], w[3 + 3 * k])).collect();
    let base2 = 1 + 3 * n;
    let n2 = w[base2] as usize;
    let pou_units = (0..n2)
        .map(|k| (w[base2 + 1 + 3 * k], w[base2 + 3 + 3 * k]))
        .collect();
    let mut p = 0;
    for _ in 0..2 {
        p += 1 + 3 * w[p] as usize;
    }
    let count = w[p] as usize;
    p += 1;
    let mut sections = HashMap::new();
    for _ in 0..count {
        let pou = w[p];
        let blocks = w[p + 1] as usize;
        p += 2;
        let mut m = HashMap::new();
        for _ in 0..blocks {
            let idx = w[p];
            let n = w[p + 1] as usize;
            m.insert(idx, w[p + 2..p + 2 + n].to_vec());
            p += 2 + n;
        }
        sections.insert(pou, m);
    }
    // tail: [record count] then (instance object, interface unit, n, (block, units, ids..)*n)*
    let mut expansions = HashMap::new();
    // (no record count: the records run to the end of the file)
    let declared = w[p] as usize;
    p += 1;
    let mut records = 0;
    'rec: while p + 3 <= w.len() {
        let (iface, nb) = (w[p], w[p + 1] as usize);
        let mut q = p + 2;
        let mut m = HashMap::new();
        if nb == 0 || nb > 512 {
            break;
        }
        for _ in 0..nb {
            if q + 2 > w.len() {
                break 'rec;
            }
            let (idx, n) = (w[q], w[q + 1] as usize);
            if n == 0 || n > 64 || q + 2 + n > w.len() {
                break 'rec;
            }
            m.insert(idx, w[q + 2..q + 2 + n].to_vec());
            q += 2 + n;
        }
        records += 1;
        expansions.insert(iface, m);
        p = q;
    }
    eprintln!(
        "ArithID.def: {} programs, {} sections, {} expansion records (declared {declared}), parsed to word {p} of {}",
        n,
        count,
        records,
        w.len()
    );
    Arith {
        programs,
        pou_units,
        sections,
        expansions,
    }
}

// ---------------------------------------------------------------- expected unit
#[derive(Default, Clone)]
struct Exp {
    id: u16,
    ty: u16,
    cnt: [u8; 3],
    valtype: u16,
    stat: u8,
    not: u8,
    linktype: u16,
    data: [u32; 8],
    prev: u16,
    next: u16,
    crt: u32,
    mdf: u32,
}

fn enc_const(v: f64, vt: u32) -> u32 {
    match vt {
        1 => v.max(0.0) as u32,
        2 => u32::from(v > 0.0),
        _ => (v as f32).to_bits(),
    }
}

/// Where a pin of kind 4/5/6 (POU variable) points: FB instance interface unit + group/index.
struct Iface {
    first_unit: u32,
}

/// Construct the proposed block and link fields for a single unit.
fn expected_units(
    b: &ApuBlock,
    m: &Method,
    units: &[u32],
    incoming: &HashMap<(u32, u16), (u32, i64)>,
    blocks: &Blocks,
    iface: Option<&Iface>,
    vsn: (u32, u32),
    ty: u16,
) -> Vec<Exp> {
    let (nin, nout) = (b.inputs.len(), b.outputs.len());
    let ninner = m.legs[2].len();
    let total = nin + nout + ninner;
    let leg = |g: usize, i: usize| -> Leg {
        let v = &m.legs[g];
        if v.is_empty() {
            Leg::default()
        } else {
            v[i.min(v.len() - 1)].clone()
        }
    };
    let mut exps: Vec<Exp> = units
        .iter()
        .enumerate()
        .map(|(j, &u)| Exp {
            id: u as u16,
            ty,
            cnt: [nin as u8, nout as u8, ninner as u8],
            prev: if j == 0 { 0 } else { units[j - 1] as u16 },
            next: if j + 1 == units.len() {
                0
            } else {
                units[j + 1] as u16
            },
            crt: vsn.0,
            mdf: vsn.1,
            ..Default::default()
        })
        .collect();
    for p in 0..total {
        let (g, i) = if p < nin {
            (0, p)
        } else if p < nin + nout {
            (1, p - nin)
        } else {
            (2, p - nin - nout)
        };
        let l = leg(g, i);
        let (u, s) = (p / 8, p % 8);
        let e = &mut exps[u];
        let vt = match l.dtype {
            3 => 1,
            5 => 2,
            _ => 0,
        };
        e.valtype |= (vt as u16) << (s * 2);
        if l.prsv == 2 {
            e.stat |= 1 << s;
        }
        // Library default (const), or "empty" if the leg allows no link
        let (mut lt, mut data) = (0u32, enc_const(l.value, vt));
        if l.flags & 1 != 0 {
            lt = 2;
            data = 0xFFFF_FFFF;
        }
        let first = |blk: u32| blocks.get(&blk).map(|u| u[0]);
        if b.type_id == 90 && g == 0 && env::var("DBG90").is_ok() {
            let pin = &b.inputs[i];
            eprintln!(
                "IFBLK #{} pin {i}: kind {} ({:?}) ref {} value {:?} type_code {}",
                b.index, pin.kind_code, pin.kind, pin.reference, pin.value, pin.type_code
            );
        }
        if g == 0 {
            let pin = &b.inputs[i];
            if pin.negated {
                e.not |= 1 << s;
            }
            match pin.kind {
                ApuPinKind::Constant => {
                    lt = 0;
                    data = enc_const(pin.value.unwrap_or(0.0), vt);
                }
                ApuPinKind::RecordPoint => {
                    lt = 1;
                    data = pin.reference as u32;
                }
                ApuPinKind::Unknown if pin.kind_code == 12 => {
                    // Case 0xc: integer constant carried in the reference field
                    lt = 0;
                    data = enc_const(pin.reference as f64, vt);
                }
                ApuPinKind::Unconnected | ApuPinKind::Unknown => {
                    // drawn link: target pin is 0-based incl. EN, link "kind" = source output index
                    if let Some(&(src, kc)) = incoming.get(&(b.index, i as u16)) {
                        if let Some(su) = first(src) {
                            lt = 2;
                            data = (su << 16) | (1 << 13) | kc as u32;
                        }
                    } else {
                        lt = 2;
                        data = 0xFFFF_FFFF;
                    }
                }
                ApuPinKind::BlockOutput => {
                    let (sb, so) = pin.block_output().unwrap();
                    if let Some(su) = first(sb) {
                        lt = 2;
                        data = (su << 16) | (1 << 13) | so as u32;
                    }
                }
                ApuPinKind::LocalVariable => {
                    if let Some(f) = iface {
                        // 4 VAR_INPUT (1-based; interface pin 0 is EN), 5 VAR_OUTPUT, 6 VAR_TEMP
                        let (group, idx) = match pin.kind_code {
                            4 => (0u32, pin.reference as u32),
                            5 => (1, pin.reference as u32),
                            _ => (2, pin.reference as u32),
                        };
                        lt = 2;
                        data = (f.first_unit << 16) | (group << 13) | idx;
                    } else {
                        lt = 2;
                        data = 0xFFFF_FFFF; // program-level POU variables: not modelled
                    }
                }
            }
        } else if g == 1 {
            let pin = &b.outputs[i];
            if pin.negated {
                e.not |= 1 << s;
            }
            if pin.kind == ApuPinKind::RecordPoint {
                lt = 1;
                data = pin.reference as u32;
            } else if let (ApuPinKind::LocalVariable, Some(f)) = (pin.kind, iface) {
                // output written into the instance's VAR_OUTPUT (5) / VAR_TEMP (6)
                let group = if pin.kind_code == 5 { 1u32 } else { 2 };
                lt = 2;
                data = (f.first_unit << 16) | (group << 13) | pin.reference as u32;
            } else {
                lt = 0;
                data = enc_const(l.value, vt); // library default of the output leg (IFBLK Q = 1)
            }
        }
        e.linktype |= ((lt & 3) as u16) << (s * 2);
        e.data[s] = data;
    }
    exps
}

struct Stats {
    stats: HashMap<&'static str, (usize, usize)>,
    shown: HashMap<&'static str, usize>,
    verbose: bool,
}
impl Stats {
    fn bump(&mut self, name: &'static str, ok: bool, detail: &dyn Fn() -> String) {
        let e = self.stats.entry(name).or_default();
        e.0 += 1;
        if !ok {
            let s = self.shown.entry(name).or_default();
            *s += 1;
            if *s <= if self.verbose { 25 } else { 4 } {
                println!("  MISMATCH {name}: {}", detail());
            }
        } else {
            e.1 += 1;
        }
    }
}

fn compare(
    st: &mut Stats,
    vendor: &HashMap<u16, Unit>,
    covered: &mut HashMap<u16, Exp>,
    exps: &[Exp],
    tag: &str,
    prefix: &'static str,
    total_pins: usize,
) {
    let nm = |s: &str| -> &'static str { Box::leak(format!("{prefix}/{s}").into_boxed_str()) };
    let n: [&'static str; 12] = [
        "type",
        "counts",
        "crt",
        "mdf",
        "valtype",
        "static",
        "not",
        "linktype",
        "data-const",
        "data-rdb",
        "data-arith",
        "chain",
    ]
    .map(nm);
    for (j, e) in exps.iter().enumerate() {
        let Some(v) = vendor.get(&e.id) else {
            st.bump("unit-missing", false, &|| format!("unit {}", e.id));
            continue;
        };
        covered.insert(e.id, e.clone());
        let tag = format!("{tag} unit#{j}({})", e.id);
        let uv = |o| rd16(&v.raw, o);
        st.bump(n[0], uv(2) == e.ty, &|| {
            format!("{tag}: vendor {} ours {}", uv(2), e.ty)
        });
        st.bump(n[1], v.raw[0xc..0xf] == e.cnt, &|| {
            format!("{tag}: vendor {:?} ours {:?}", &v.raw[0xc..0xf], e.cnt)
        });
        st.bump(n[2], rd32(&v.raw, 4) == e.crt, &|| {
            format!("{tag}: vendor {} ours {}", rd32(&v.raw, 4), e.crt)
        });
        st.bump(n[3], rd32(&v.raw, 8) == e.mdf, &|| {
            format!("{tag}: vendor {} ours {}", rd32(&v.raw, 8), e.mdf)
        });
        st.bump(n[4], uv(0x14) == e.valtype, &|| {
            format!("{tag}: vendor {:04x} ours {:04x}", uv(0x14), e.valtype)
        });
        st.bump(n[5], v.raw[0x16] == e.stat, &|| {
            format!("{tag}: vendor {:02x} ours {:02x}", v.raw[0x16], e.stat)
        });
        st.bump(n[6], v.raw[0x17] == e.not, &|| {
            format!("{tag}: vendor {:02x} ours {:02x}", v.raw[0x17], e.not)
        });
        st.bump(n[7], uv(0x18) == e.linktype, &|| {
            format!("{tag}: vendor {:04x} ours {:04x}", uv(0x18), e.linktype)
        });
        let used = total_pins.saturating_sub(j * 8).min(8);
        for s in 0..used {
            let vd = rd32(&v.raw, 0x1c + s * 4);
            let name = match (uv(0x18) >> (s * 2)) & 3 {
                0 => n[8],
                1 => n[9],
                _ => n[10],
            };
            st.bump(name, vd == e.data[s], &|| {
                format!(
                    "{tag} pin {}: vendor {vd:#010x} ours {:#010x}",
                    j * 8 + s,
                    e.data[s]
                )
            });
        }
        st.bump(n[11], uv(0x3c) == e.prev && uv(0x3e) == e.next, &|| {
            format!(
                "{tag}: vendor {}/{} ours {}/{}",
                uv(0x3c),
                uv(0x3e),
                e.prev,
                e.next
            )
        });
    }
}

#[derive(Clone)]
struct Unit {
    raw: Vec<u8>,
}
impl Unit {
    fn u16(&self, o: usize) -> u16 {
        rd16(&self.raw, o)
    }
    fn id(&self) -> u16 {
        self.u16(0)
    }
}

/// Interface unit of a FUNCTION_BLOCK instance: the legs are the
/// definition's variables instead of library legs (EN, VAR_INPUT / VAR_OUTPUT / VAR_TEMP).
fn interface_method(def: &ApuPou) -> Method {
    let var_leg = |v: &snet_apu::iec::ApuVariable| {
        let dtype = match v
            .data_type
            .as_deref()
            .map(str::to_ascii_uppercase)
            .as_deref()
        {
            Some("BOOL") => 5,
            Some("REAL") | Some("LREAL") | None => 0,
            _ => 3,
        };
        Leg {
            dtype,
            value: 0.0,
            prsv: if v.retain { 2 } else { 0 },
            flags: 0,
        }
    };
    let section = |kind: &str| -> Vec<Leg> {
        def.variables
            .iter()
            .filter(|s| s.kind == kind)
            .flat_map(|s| s.variables.iter().map(var_leg))
            .collect()
    };
    let mut ins = vec![Leg {
        dtype: 5,
        value: 1.0,
        prsv: 0,
        flags: 0,
    }];
    ins.extend(section("VAR_INPUT"));
    Method {
        name: format!("IFACE:{}", def.name),
        legs: [ins, section("VAR_OUTPUT"), section("VAR_TEMP")],
    }
}

/// Root / task / program units: pins are library defaults with a few overrides.
fn synthetic(id: u32, ty: u16, m: &Method, overrides: &[(usize, f64)], vsn: (u32, u32)) -> Exp {
    let mut e = Exp {
        id: id as u16,
        ty,
        cnt: [
            m.legs[0].len() as u8,
            m.legs[1].len() as u8,
            m.legs[2].len() as u8,
        ],
        crt: vsn.0,
        mdf: vsn.1,
        ..Default::default()
    };
    let flat: Vec<&Leg> = m.legs.iter().flatten().collect();
    assert!(flat.len() <= 8);
    for (p, l) in flat.iter().enumerate() {
        let vt = match l.dtype {
            3 => 1,
            5 => 2,
            _ => 0,
        };
        e.valtype |= (vt as u16) << (p * 2);
        if l.prsv == 2 {
            e.stat |= 1 << p;
        }
        let v = overrides
            .iter()
            .find(|(q, _)| *q == p)
            .map_or(l.value, |(_, v)| *v);
        e.data[p] = enc_const(v, vt);
    }
    e
}

fn is_library_block(b: &ApuBlock) -> bool {
    !b.instance_number.is_some_and(|n| n != u32::MAX)
}

fn drawn_links(pou: &ApuPou) -> HashMap<(u32, u16), (u32, i64)> {
    pou.links
        .iter()
        .map(|l| {
            (
                (l.target_block, l.target_pin),
                (l.source_block, l.kind_code),
            )
        })
        .collect()
}

fn main() {
    let dir = PathBuf::from(env::args().nth(1).expect("DataNN dir"));
    let sys = PathBuf::from(env::args().nth(2).expect("System dir"));
    let verbose = env::args().any(|a| a == "-v");
    let src = decode_project_file(&fs::read(dir.join("apu/CtrlPrjSrc.iec")).unwrap()).unwrap();
    let doc = parse_document(&src).unwrap();
    let arith = parse_arith(&fs::read(dir.join("apu/ArithID.def")).unwrap());
    let lib = parse_dodef(&fs::read(sys.join("Dodef_0.sfb")).unwrap());
    let ext = fs::read(dir.join("apu/eng00002.prj.ext")).unwrap();
    let count = rd16(&ext, 0x2e) as usize;
    let mut vendor: HashMap<u16, Unit> = HashMap::new();
    for i in 0..count {
        let at = 0x5c + i * 0x198;
        let u = Unit {
            raw: ext[at..at + 0x198].to_vec(),
        };
        vendor.insert(u.id(), u);
    }
    let mut st = Stats {
        stats: HashMap::new(),
        shown: HashMap::new(),
        verbose,
    };
    let mut covered: HashMap<u16, Exp> = HashMap::new();
    let (mut prog_blocks, mut prog_skipped, mut fb_instances, mut fb_blocks, mut fb_skipped) =
        (0, 0, 0, 0, 0);
    for pou in &doc.pous {
        if pou.kind != ApuPouKind::Program {
            continue;
        }
        let Some(sec) = arith.sections.get(&pou.number) else {
            continue;
        };
        let incoming = drawn_links(pou);
        let slot_vsn: HashMap<u32, (u32, u32)> = pou
            .variable_slots
            .as_ref()
            .map(|s| {
                s.entries
                    .iter()
                    .map(|e| (e.block_index, (e.a as u32, e.b as u32)))
                    .collect()
            })
            .unwrap_or_default();
        for b in &pou.blocks {
            let Some(units) = sec.get(&b.index) else {
                continue;
            };
            let vsn = slot_vsn.get(&b.index).copied().unwrap_or((0, 0));
            if is_library_block(b) {
                let Some(m) = lib.get(&b.type_id) else {
                    prog_skipped += 1;
                    continue;
                };
                let total = b.inputs.len() + b.outputs.len() + m.legs[2].len();
                if total.div_ceil(8) != units.len() {
                    prog_skipped += 1;
                    continue;
                }
                prog_blocks += 1;
                let exps = expected_units(b, m, units, &incoming, sec, None, vsn, b.type_id as u16);
                let tag = format!("{} #{} {}", pou.name, b.index, m.name);
                compare(&mut st, &vendor, &mut covered, &exps, &tag, "prog", total);
            } else {
                // FUNCTION_BLOCK instance: expand the definition's blocks
                let Some(exp_units) = arith.expansions.get(&units[0]) else {
                    fb_skipped += 1;
                    continue;
                };
                let Some(def) = doc.pous.iter().find(|p| {
                    p.kind == ApuPouKind::FunctionBlock && Some(p.number) == b.instance_number
                }) else {
                    fb_skipped += 1;
                    continue;
                };
                fb_instances += 1;
                // the instance's own interface units (type 0x95)
                {
                    let im = interface_method(def);
                    let total = b.inputs.len() + b.outputs.len() + im.legs[2].len();
                    if total.div_ceil(8) == units.len() {
                        let exps = expected_units(b, &im, units, &incoming, sec, None, vsn, 0x95);
                        let tag = format!("{} #{} interface of {}", pou.name, b.index, def.name);
                        compare(&mut st, &vendor, &mut covered, &exps, &tag, "iface", total);
                    }
                }
                let def_links = drawn_links(def);
                let iface = Iface {
                    first_unit: units[0],
                };
                // body blocks carry the instance's creation version in both fields
                let body_vsn = (vsn.0, vsn.0);
                for fb in &def.blocks {
                    let Some(us) = exp_units.get(&fb.index) else {
                        continue;
                    };
                    let Some(m) = lib.get(&fb.type_id) else {
                        fb_skipped += 1;
                        continue;
                    };
                    if !is_library_block(fb) {
                        fb_skipped += 1;
                        continue;
                    }
                    let total = fb.inputs.len() + fb.outputs.len() + m.legs[2].len();
                    if total.div_ceil(8) != us.len() {
                        fb_skipped += 1;
                        continue;
                    }
                    fb_blocks += 1;
                    let exps = expected_units(
                        fb,
                        m,
                        us,
                        &def_links,
                        exp_units,
                        Some(&iface),
                        body_vsn,
                        fb.type_id as u16,
                    );
                    let tag = format!(
                        "{} #{} -> {} #{} {}",
                        pou.name, b.index, def.name, fb.index, m.name
                    );
                    compare(&mut st, &vendor, &mut covered, &exps, &tag, "fb", total);
                }
            }
        }
    }
    // root unit (id 1), per-program task unit (0x89) and program unit (0x95, EN only)
    if let Some(task_m) = lib.get(&0x89) {
        let interval = f64::from(doc.configuration.as_ref().map_or(0, |c| c.base_cycle_ms));
        let root = synthetic(1, 0x89, task_m, &[(4, interval)], (0, 0));
        compare(&mut st, &vendor, &mut covered, &[root], "root", "task", 8);
        let program_m = Method {
            name: "PROGRAM".into(),
            legs: [
                vec![Leg {
                    dtype: 5,
                    value: 1.0,
                    prsv: 0,
                    flags: 0,
                }],
                vec![],
                vec![],
            ],
        };
        for pou in doc.pous.iter().filter(|p| p.kind == ApuPouKind::Program) {
            let (Some(&task), Some(&prog)) = (
                arith.programs.get(&pou.number),
                arith.pou_units.get(&pou.number),
            ) else {
                continue;
            };
            let h: Vec<u32> = pou
                .variable_slots
                .as_ref()
                .map(|s| s.header.iter().map(|&v| v as u32).collect())
                .unwrap_or_default();
            if h.len() < 4 {
                continue;
            }
            // Model pin 5 of type 0x89 using the last input's default.
            // Check this assumption against the compiled unit.
            let pin5 = task_m.legs[0].last().map_or(0.0, |l| l.value);
            let t = synthetic(
                task,
                0x89,
                task_m,
                &[(4, f64::from(pou.cycle.unwrap_or(1))), (5, pin5)],
                (h[0], h[1]),
            );
            compare(&mut st, &vendor, &mut covered, &[t], &pou.name, "task", 8);
            let pr = synthetic(prog, 0x95, &program_m, &[], (h[2], h[3]));
            compare(
                &mut st,
                &vendor,
                &mut covered,
                &[pr],
                &pou.name,
                "prgunit",
                1,
            );
        }
    }
    println!(
        "program library blocks compared: {prog_blocks} (skipped {prog_skipped}); FB instances expanded: {fb_instances}, body blocks compared: {fb_blocks} (skipped {fb_skipped})"
    );
    println!("units covered: {} of {}", covered.len(), vendor.len());
    if let Ok(list) = env::var("DUMP_UNITS") {
        for id in list.split(',').filter_map(|s| s.parse::<u16>().ok()) {
            let Some(u) = vendor.get(&id) else { continue };
            let r = &u.raw;
            println!(
                "unit {id}: type {:#x} crt {} mdf {} cnt {:?} prev {} next {} snext {} child {} parent {} sprev {} tpl {:#x} valtype {:04x} stat {:02x} not {:02x} lt {:04x}",
                u.u16(2),
                rd32(r, 4),
                rd32(r, 8),
                &r[0xc..0xf],
                u.u16(0x3c),
                u.u16(0x3e),
                u.u16(0x40),
                u.u16(0x42),
                u.u16(0x170),
                u.u16(0x172),
                u.u16(0x16c),
                u.u16(0x14),
                r[0x16],
                r[0x17],
                u.u16(0x18)
            );
            for s in 0..8 {
                print!(" [{s}: {:#010x}]", rd32(r, 0x1c + s * 4));
            }
            println!();
        }
    }
    // ---- scheduling order: vendor task->program->first block chain vs. source (file) order
    let (mut total, mut same_file) = (0, 0);
    for pou in &doc.pous {
        if pou.kind != ApuPouKind::Program {
            continue;
        }
        let (Some(sec), Some(&task)) = (
            arith.sections.get(&pou.number),
            arith.programs.get(&pou.number),
        ) else {
            continue;
        };
        let unit_block: HashMap<u32, u32> = sec
            .iter()
            .flat_map(|(b, us)| us.iter().map(move |u| (*u, *b)))
            .collect();
        let mut chain = Vec::new();
        let mut cur = vendor.get(&(task as u16)).map(|u| u.u16(0x42)).unwrap_or(0);
        cur = vendor.get(&cur).map(|u| u.u16(0x42)).unwrap_or(0); // task -> program unit -> first block
        let mut guard = 0;
        while cur != 0 && guard < 100_000 {
            guard += 1;
            chain.push(unit_block.get(&u32::from(cur)).copied().unwrap_or(u32::MAX));
            cur = vendor.get(&cur).map(|u| u.u16(0x40)).unwrap_or(0);
        }
        let file: Vec<u32> = pou.blocks.iter().map(|b| b.index).collect();
        total += 1;
        same_file += usize::from(chain == file);
    }
    println!(
        "schedule order: {same_file}/{total} programs have chain (task -> program -> next...) == block order in the file"
    );
    let mut keys: Vec<_> = st.stats.keys().copied().collect();
    keys.sort();
    for k in keys {
        let (n, ok) = st.stats[k];
        println!("{k:18} {ok}/{n} ({:.2}%)", 100.0 * ok as f64 / n as f64);
    }
    let mut by_type: std::collections::BTreeMap<u16, (usize, usize)> = Default::default();
    for (id, u) in &vendor {
        let e = by_type.entry(u.u16(2)).or_default();
        e.0 += 1;
        if covered.contains_key(id) {
            e.1 += 1;
        }
    }
    println!("vendor units by type (total, covered):");
    for (t, (n, c)) in &by_type {
        println!(
            "  type {t:#x} {:8} total {n:5} covered {c:5}",
            lib.get(&u32::from(*t))
                .map(|m| m.name.as_str())
                .unwrap_or("?")
        );
    }

    // ---- scheduling links (+0x40 next, +0x42 first child) of every unit, derived from the run order
    let mut snext: HashMap<u16, u16> = HashMap::new();
    let mut child: HashMap<u16, u16> = HashMap::new();
    {
        let scope = |parent: u32,
                     pou: &ApuPou,
                     heads: &dyn Fn(u32) -> Option<u32>,
                     snext: &mut HashMap<u16, u16>,
                     child: &mut HashMap<u16, u16>| {
            let order: Vec<&ApuBlock> = if pou.execution_order.is_empty() {
                pou.blocks.iter().collect()
            } else {
                pou.execution_order
                    .iter()
                    .filter_map(|i| pou.blocks.iter().find(|b| b.index == *i))
                    .collect()
            };
            let mut top: Vec<u32> = Vec::new();
            let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
            for b in order {
                let Some(h) = heads(b.index) else { continue };
                match b.condition {
                    None => top.push(h),
                    Some(c) => kids.entry(c).or_default().push(h),
                }
            }
            if let Some(&f) = top.first() {
                child.insert(parent as u16, f as u16);
            }
            for w in top.windows(2) {
                snext.insert(w[0] as u16, w[1] as u16);
            }
            for (c, list) in kids {
                if let Some(ch) = heads(c) {
                    child.insert(ch as u16, list[0] as u16);
                    for w in list.windows(2) {
                        snext.insert(w[0] as u16, w[1] as u16);
                    }
                }
            }
        };
        let programs: Vec<&ApuPou> = doc
            .pous
            .iter()
            .filter(|p| p.kind == ApuPouKind::Program)
            .collect();
        let mut prev_task: Option<u32> = None;
        for pou in &programs {
            let (Some(&task), Some(&prog)) = (
                arith.programs.get(&pou.number),
                arith.pou_units.get(&pou.number),
            ) else {
                continue;
            };
            match prev_task {
                None => {
                    child.insert(1, task as u16);
                }
                Some(t) => {
                    snext.insert(t as u16, task as u16);
                }
            }
            prev_task = Some(task);
            child.insert(task as u16, prog as u16);
            let Some(sec) = arith.sections.get(&pou.number) else {
                continue;
            };
            scope(
                prog,
                pou,
                &|b| sec.get(&b).map(|u| u[0]),
                &mut snext,
                &mut child,
            );
            for b in &pou.blocks {
                if is_library_block(b) {
                    continue;
                }
                let Some(units) = sec.get(&b.index) else {
                    continue;
                };
                let (Some(exp_units), Some(def)) = (
                    arith.expansions.get(&units[0]),
                    doc.pous.iter().find(|p| {
                        p.kind == ApuPouKind::FunctionBlock && Some(p.number) == b.instance_number
                    }),
                ) else {
                    continue;
                };
                scope(
                    units[0],
                    def,
                    &|x| exp_units.get(&x).map(|u| u[0]),
                    &mut snext,
                    &mut child,
                );
            }
        }
        let (mut ok_n, mut tot_n, mut ok_c, mut tot_c) = (0, 0, 0, 0);
        let mut shown = 0;
        for (id, v) in &vendor {
            let head = v.u16(0x3c) == 0;
            let (en, ec) = (
                snext.get(id).copied().unwrap_or(0),
                child.get(id).copied().unwrap_or(0),
            );
            if head {
                tot_n += 1;
                tot_c += 1;
                ok_n += usize::from(v.u16(0x40) == en);
                ok_c += usize::from(v.u16(0x42) == ec);
                if (v.u16(0x40) != en || v.u16(0x42) != ec) && shown < 5 {
                    shown += 1;
                    println!(
                        "  sched mismatch unit {id} type {:#x}: next vendor {} ours {en}; child vendor {} ours {ec}",
                        v.u16(2),
                        v.u16(0x40),
                        v.u16(0x42)
                    );
                }
            }
        }
        println!("sched links of head units: next {ok_n}/{tot_n}, first-child {ok_c}/{tot_c}");
        let stale = vendor
            .values()
            .filter(|v| v.u16(0x3c) != 0 && (v.u16(0x40) != 0 || v.u16(0x42) != 0))
            .count();
        let non_head = vendor.values().filter(|v| v.u16(0x3c) != 0).count();
        println!(
            "continuation units with non-zero +0x40/+0x42 in the vendor file (stale values, not derivable from source): {stale} of {non_head}"
        );
    }

    // ---- end to end: structctl.db records of the derived units, produced by the ported
    // structctl writer from *source-derived* unit headers (vendor units are used only
    // to look up the counts of link targets that are not derived: root/task/program/interface).
    let mut ids: Vec<u16> = vendor.keys().copied().collect();
    ids.sort_unstable();
    let mut units = Vec::new();
    for id in &ids {
        let mut raw = vendor[id].raw.clone();
        if let Some(e) = covered.get(id) {
            raw[2..4].copy_from_slice(&e.ty.to_le_bytes());
            raw[4..8].copy_from_slice(&e.crt.to_le_bytes());
            raw[8..12].copy_from_slice(&e.mdf.to_le_bytes());
            raw[0xc..0xf].copy_from_slice(&e.cnt);
            raw[0x14..0x16].copy_from_slice(&e.valtype.to_le_bytes());
            raw[0x16] = e.stat;
            raw[0x17] = e.not;
            raw[0x18..0x1a].copy_from_slice(&e.linktype.to_le_bytes());
            for s in 0..8 {
                raw[0x1c + s * 4..0x20 + s * 4].copy_from_slice(&e.data[s].to_le_bytes());
            }
            raw[0x3c..0x3e].copy_from_slice(&e.prev.to_le_bytes());
            raw[0x3e..0x40].copy_from_slice(&e.next.to_le_bytes());
        }
        units.push(a::Unit { raw });
    }
    let by_id = units.iter().enumerate().map(|(i, u)| (u.id(), i)).collect();
    let set = a::Set {
        units,
        by_id,
        stn: rd16(&ext, 0x2c),
    };
    let ours = a::build_structctl(&set, 65536.0);
    let vendor_st = fs::read(dir.join("rdb/structctl.db")).unwrap();
    let (mut same, mut total_rec) = (0, 0);
    let mut first_diffs = 0;
    for (i, id) in ids.iter().enumerate() {
        if !covered.contains_key(id) {
            continue;
        }
        total_rec += 1;
        let at = 0x48 + i * 136;
        if ours[at..at + 136] == vendor_st[at..at + 136] {
            same += 1;
        } else if first_diffs < 3 {
            first_diffs += 1;
            let diff: Vec<String> = (0..136)
                .filter(|&j| ours[at + j] != vendor_st[at + j])
                .map(|j| format!("+{j}:{:02x}/{:02x}", ours[at + j], vendor_st[at + j]))
                .collect();
            println!(
                "record of unit {id} (type {:#x}) differs: {}",
                covered[id].ty,
                diff.join(" ")
            );
        }
    }
    // ---- eng00002.prj (the file the controller `apu` loads) and eng00001.prj, assembled from the derived units
    if covered.len() != ids.len() {
        println!(
            "eng0000x assembly skipped: only {} of {} units could be derived from the source (source and compiled output disagree: not compiled after the last edit?)",
            covered.len(),
            ids.len()
        );
    } else {
        'asm: {
            let arith_bytes = fs::read(dir.join("apu/ArithID.def")).unwrap();
            let project_id = doc
                .configuration
                .as_ref()
                .and_then(|c| c.project_id)
                .unwrap_or(0);
            let version_id = rd32(&arith_bytes, 0x18);
            let stn = rd16(&ext, 0x2c);
            let mut unit_bytes: Vec<[u8; 0x44]> = Vec::new();
            for id in &ids {
                let e = &covered[id];
                let mut r = [0u8; 0x44];
                r[0..2].copy_from_slice(&e.id.to_le_bytes());
                r[2..4].copy_from_slice(&e.ty.to_le_bytes());
                r[4..8].copy_from_slice(&e.crt.to_le_bytes());
                r[8..12].copy_from_slice(&e.mdf.to_le_bytes());
                r[0xc..0xf].copy_from_slice(&e.cnt);
                r[0x14..0x16].copy_from_slice(&e.valtype.to_le_bytes());
                r[0x16] = e.stat;
                r[0x17] = e.not;
                r[0x18..0x1a].copy_from_slice(&e.linktype.to_le_bytes());
                for s in 0..8 {
                    r[0x1c + s * 4..0x20 + s * 4].copy_from_slice(&e.data[s].to_le_bytes());
                }
                r[0x3c..0x3e].copy_from_slice(&e.prev.to_le_bytes());
                r[0x3e..0x40].copy_from_slice(&e.next.to_le_bytes());
                if e.prev == 0 {
                    r[0x40..0x42]
                        .copy_from_slice(&snext.get(id).copied().unwrap_or(0).to_le_bytes());
                    r[0x42..0x44]
                        .copy_from_slice(&child.get(id).copied().unwrap_or(0).to_le_bytes());
                }
                unit_bytes.push(r);
            }
            // tail: 3 x u32 0, program count + per program (program unit u16, var count u16, crt vsn u32 [, var crt idx...]), 2 x u32 0
            let programs: Vec<&ApuPou> = doc
                .pous
                .iter()
                .filter(|p| p.kind == ApuPouKind::Program)
                .collect();
            let mut prog_tail = Vec::new();
            prog_tail.extend_from_slice(&(programs.len() as u32).to_le_bytes());
            for p in &programs {
                let unit = arith.pou_units.get(&p.number).copied().unwrap_or(0xFFFF);
                let nvars: usize = p.variables.iter().map(|s| s.variables.len()).sum();
                let h2 = p
                    .variable_slots
                    .as_ref()
                    .and_then(|s| s.header.get(2))
                    .copied()
                    .unwrap_or(0) as u32;
                prog_tail.extend_from_slice(&(unit as u16).to_le_bytes());
                prog_tail.extend_from_slice(&((1 + nvars) as u16).to_le_bytes());
                prog_tail.extend_from_slice(&h2.to_le_bytes());
                // (program-level variable creation indices are not modelled: none in the samples)
            }
            let mut file = vec![0u8; 0x5c];
            let fmt = b"UWinIEC V2.01, FMT20180831";
            file[..fmt.len()].copy_from_slice(fmt);
            file[0x20..0x28].copy_from_slice(&project_id.to_le_bytes());
            file[0x2c..0x2e].copy_from_slice(&stn.to_le_bytes());
            file[0x2e..0x30].copy_from_slice(&(ids.len() as u16).to_le_bytes());
            file[0x30..0x34].copy_from_slice(&version_id.to_le_bytes());
            for u in &unit_bytes {
                file.extend_from_slice(u);
            }
            let sizes = [4u32, 4, 4, prog_tail.len() as u32, 4, 4];
            for (k, s) in sizes.iter().enumerate() {
                file[0x34 + k * 4..0x38 + k * 4].copy_from_slice(&s.to_le_bytes());
            }
            file.extend_from_slice(&[0u8; 12]);
            file.extend_from_slice(&prog_tail);
            file.extend_from_slice(&[0u8; 8]);
            let len = file.len() as u32;
            file[0x28..0x2c].copy_from_slice(&len.to_le_bytes());
            let Ok(v2) = fs::read(dir.join("apu/eng00002.prj")) else {
                println!(
                    "eng00002.prj missing in this snapshot (the vendor editor deletes its outputs when a compile fails)"
                );
                break 'asm;
            };
            // classify differing bytes
            let known_garbage = |i: usize| i == 0x1f || (0x4c..0x5c).contains(&i);
            let (mut garbage, mut stale, mut other) = (0usize, 0usize, 0usize);
            let n_units = ids.len();
            let units_end = 0x5c + n_units * 0x44;
            let mut other_examples = Vec::new();
            for i in 0..file.len().max(v2.len()) {
                if file.get(i) == v2.get(i) {
                    continue;
                }
                if known_garbage(i) {
                    garbage += 1;
                } else if i >= 0x5c && i < units_end {
                    let u = (i - 0x5c) / 0x44;
                    let off = (i - 0x5c) % 0x44;
                    let head = unit_bytes[u][0x3c] == 0 && unit_bytes[u][0x3d] == 0;
                    if !head && (0x40..0x44).contains(&off) {
                        stale += 1;
                    } else {
                        other += 1;
                        if other_examples.len() < 6 {
                            other_examples.push(format!(
                                "unit {} +{:#x}: ours {:02x} vendor {:02x}",
                                ids[u], off, file[i], v2[i]
                            ));
                        }
                    }
                } else {
                    other += 1;
                    if other_examples.len() < 6 {
                        other_examples.push(format!(
                            "file +{i:#x}: ours {:02x?} vendor {:02x?}",
                            file.get(i),
                            v2.get(i)
                        ));
                    }
                }
            }
            println!(
                "eng00002.prj: ours {} bytes vs vendor {} bytes; differing bytes: {} uninitialized-memory header bytes (0x1f, 0x4c..0x5b), {} stale +0x40/+0x42 of continuation units, {} other",
                file.len(),
                v2.len(),
                garbage,
                stale,
                other
            );
            for e in &other_examples {
                println!("   other diff: {e}");
            }
            let total_diff = garbage + stale + other;
            println!(
                "eng00002.prj byte-equality: {:.4}% ({} of {} bytes differ)",
                100.0 * (1.0 - total_diff as f64 / v2.len() as f64),
                total_diff,
                v2.len()
            );
            // eng00001.prj records from the same units
            let mut raw_units = Vec::new();
            for (k, id) in ids.iter().enumerate() {
                let mut full = vec![0u8; 0x198];
                full[..0x44].copy_from_slice(&unit_bytes[k]);
                let _ = id;
                raw_units.push(a::Unit { raw: full });
            }
            let by_id2 = raw_units
                .iter()
                .enumerate()
                .map(|(i, u)| (u.id(), i))
                .collect();
            let set2 = a::Set {
                units: raw_units,
                by_id: by_id2,
                stn,
            };
            let recs = a::build_eng1_records(&set2);
            let e1 = fs::read(dir.join("apu/eng00001.prj")).unwrap_or_else(|_| vec![0; 0x60]);
            let rec_diff = (0..recs.len().max(e1.len().saturating_sub(0x60)))
                .filter(|&i| recs.get(i) != e1.get(0x60 + i))
                .count();
            println!(
                "eng00001.prj records (0x20 per scheduled block head): ours {} bytes vs vendor {} bytes, {} differing bytes",
                recs.len(),
                e1.len() - 0x60,
                rec_diff
            );
            // eng00001.prj header: which bytes can we set from known fields?
            let mut h = [0u8; 0x60];
            h[4..12].copy_from_slice(&project_id.to_le_bytes());
            h[0xc..0x10].copy_from_slice(&version_id.to_le_bytes());
            for (o, v) in [
                (0x10usize, 8u32),
                (0x14, 1),
                (0x18, 0x3fff),
                (0x1c, 1),
                (0x20, u32::from(stn)),
                (0x24, 0xFFFF_FFFF),
                (0x28, 0),
                (0x2c, 0x4000),
                (0x30, 0),
            ] {
                h[o..o + 4].copy_from_slice(&v.to_le_bytes());
            }
            let heads = recs.len() / 0x20;
            h[0x34..0x38].copy_from_slice(&(ids.len() as u32).to_le_bytes());
            h[0x38..0x3c].copy_from_slice(
                &doc.configuration
                    .as_ref()
                    .map_or(0, |c| c.base_cycle_ms)
                    .to_le_bytes(),
            );
            h[0x3c..0x40].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
            let hdr_diff: Vec<usize> = (0..0x60).filter(|&i| h[i] != e1[i]).collect();
            let non_garbage: Vec<&usize> = hdr_diff
                .iter()
                .filter(|&&i| !(i < 4 || (0x40..0x60).contains(&i)))
                .collect();
            println!(
                "eng00001.prj header: {} of 96 bytes differ, of which {} are outside the uninitialized-memory zones (0x00..0x03, 0x40..0x5f) [{} chain heads]",
                hdr_diff.len(),
                non_garbage.len(),
                heads
            );
        }
    }
    let whole_diff = (0..ours.len().max(vendor_st.len()))
        .filter(|&i| ours.get(i) != vendor_st.get(i))
        .count();
    println!(
        "structctl.db WHOLE FILE: ours {} bytes vs vendor {} bytes, {} differing bytes",
        ours.len(),
        vendor_st.len(),
        whole_diff
    );
    println!(
        "structctl.db end-to-end: {same}/{total_rec} records of source-derived units are byte-identical to the vendor file ({:.2}%); {} of {} records not derived from source",
        100.0 * same as f64 / total_rec.max(1) as f64,
        ids.len() - total_rec,
        ids.len()
    );
}
