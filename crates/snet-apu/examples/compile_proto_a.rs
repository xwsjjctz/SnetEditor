//! Compiler feasibility study, step A (not product code): re-derive `structctl.db` and the
//! record area of `eng00001.prj` from the **vendor-compiled unit table**
//! (`eng00002.prj.ext`, 0x198 bytes per unit). Read-only.
//!
//! Provenance review pending. This prototype was described as a port. Matching
//! saved records cannot establish independent derivation of the layout.
//!
//! `cargo run -p snet-apu --example compile_proto_a -- <DataNN dir>`

use std::{collections::HashMap, env, fs, path::PathBuf};

const UNIT_EXT: usize = 0x198;
const HDR: usize = 0x5c;

#[derive(Clone)]
pub struct Unit {
    pub raw: Vec<u8>,
}

impl Unit {
    fn u16(&self, o: usize) -> u16 {
        u16::from_le_bytes([self.raw[o], self.raw[o + 1]])
    }
    fn u32(&self, o: usize) -> u32 {
        u32::from_le_bytes(self.raw[o..o + 4].try_into().unwrap())
    }
    pub fn id(&self) -> u16 {
        self.u16(0)
    }
    pub fn ty(&self) -> u16 {
        self.u16(2)
    }
    pub fn n_in(&self) -> usize {
        self.raw[0xc] as usize
    }
    pub fn n_out(&self) -> usize {
        self.raw[0xd] as usize
    }
    pub fn n_inner(&self) -> usize {
        self.raw[0xe] as usize
    }
    pub fn valtype(&self, s: usize) -> u32 {
        (u32::from(self.u16(0x14)) >> (s * 2)) & 3
    }
    pub fn is_static(&self, s: usize) -> bool {
        self.raw[0x16] >> s & 1 != 0
    }
    pub fn is_not(&self, s: usize) -> bool {
        self.raw[0x17] >> s & 1 != 0
    }
    pub fn link_data(&self, s: usize) -> u32 {
        self.u32(0x1c + s * 4)
    }
    pub fn link_type(&self, s: usize) -> u32 {
        let mut t = (u32::from(self.u16(0x18)) >> (s * 2)) & 3;
        if t == 2 && self.link_data(s) == 0xFFFF_FFFF {
            t = 4;
        }
        t
    }
    pub fn prev(&self) -> u16 {
        self.u16(0x3c)
    }
    pub fn next(&self) -> u16 {
        self.u16(0x3e)
    }
    pub fn sched_next(&self) -> u16 {
        self.u16(0x40)
    }
    pub fn sched_child(&self) -> u16 {
        self.u16(0x42)
    }
    pub fn const_value(&self, s: usize) -> f64 {
        if self.valtype(s) == 0 {
            f64::from(f32::from_bits(self.link_data(s)))
        } else {
            f64::from(self.link_data(s))
        }
    }
}

pub struct Set {
    pub units: Vec<Unit>,
    pub by_id: HashMap<u16, usize>,
    pub stn: u16,
}

impl Set {
    pub fn get(&self, id: u16) -> Option<&Unit> {
        self.by_id.get(&id).map(|&i| &self.units[i])
    }
    fn var_idx(&self, unit: u16, group: u32, idx: u32) -> Option<u32> {
        let u = self.get(unit)?;
        let (i, o) = (u.n_in() as u32, u.n_out() as u32);
        let l = u.n_inner() as u32;
        Some(match group {
            0 => idx,
            1 => idx + i,
            2 => idx + i + o,
            3 => idx + i + o + l,
            _ => return None,
        })
    }
}

pub fn load_ext(bytes: &[u8]) -> Set {
    let stn = u16::from_le_bytes([bytes[0x2c], bytes[0x2d]]);
    let count = u16::from_le_bytes([bytes[0x2e], bytes[0x2f]]) as usize;
    let mut units = Vec::new();
    for i in 0..count {
        let at = HDR + i * UNIT_EXT;
        units.push(Unit {
            raw: bytes[at..at + UNIT_EXT].to_vec(),
        });
    }
    let by_id = units.iter().enumerate().map(|(i, u)| (u.id(), i)).collect();
    Set { units, by_id, stn }
}

fn struct_pin_info_id(stn: u16, unit0: u32, var: u32) -> u32 {
    ((u32::from(stn & 0x3f) | 0x80) << 16 | (unit0 & 0xbfff)) << 6 | (var & 0x3f)
}

fn blank_slot() -> [u8; 16] {
    let mut s = [0u8; 16];
    s[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    s
}

/// Construct the proposed structctl body without the file header.
pub fn build_structctl(set: &Set, k89: f64) -> Vec<u8> {
    let mut out = vec![0u8; 0x48];
    // header: u32 stn at +0 is `this+0x10` (a station value, not verified), count at +4.
    out[0..4].copy_from_slice(&u32::from(set.stn).to_le_bytes());
    out[4..8].copy_from_slice(&(set.units.len() as u32).to_le_bytes());
    for u in &set.units {
        let mut r = vec![0u8; 136];
        r[0..2].copy_from_slice(&(u.id().wrapping_sub(1)).to_le_bytes());
        r[2] = (u.n_in() + u.n_out()) as u8;
        r[3] = u.n_inner() as u8;
        let p = if u.prev() == 0 { 0xFFFF } else { u.prev() - 1 };
        let n = if u.next() == 0 { 0xFFFF } else { u.next() - 1 };
        r[4..6].copy_from_slice(&p.to_le_bytes());
        r[6..8].copy_from_slice(&n.to_le_bytes());
        for s in 0..8 {
            r[8 + s * 16..8 + s * 16 + 16].copy_from_slice(&blank_slot());
            r[8 + s * 16..8 + s * 16 + 4].copy_from_slice(&[0, 0, 0, 0]);
        }
        for s in 0..8usize {
            let lt = u.link_type(s);
            let mut pos = s;
            let mut head = Some(u);
            while let Some(h) = head {
                if h.prev() == 0 {
                    break;
                }
                head = set.get(h.prev());
                pos += 8;
            }
            let Some(h) = head else { break };
            if h.n_in() + h.n_out() + h.n_inner() <= pos {
                break;
            }
            let q = 8 + s * 16;
            r[q] = 1;
            r[q + 1] = u8::from(h.n_in() + h.n_out() <= pos);
            r[q + 2] = u8::from(u.valtype(s) != 0);
            r[q + 3] = (u8::from(u.is_static(s)) << 1) | u8::from(u.is_not(s));
            r[q + 4..q + 8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            match lt {
                0 | 4 => {
                    let v = u.const_value(s);
                    r[q + 8..q + 16].copy_from_slice(&v.to_le_bytes());
                }
                1 => r[q + 4..q + 8].copy_from_slice(&u.link_data(s).to_le_bytes()),
                2 => {
                    let d = u.link_data(s);
                    let (a, b, c) = ((d >> 16) as u16, (d >> 13) & 7, d & 0x1fff);
                    if let Some(i) = set.var_idx(a, b, c) {
                        let id = struct_pin_info_id(set.stn, u32::from(a) - 1, i);
                        r[q + 4..q + 8].copy_from_slice(&id.to_le_bytes());
                    }
                }
                _ => {}
            }
        }
        let first = r[4..6] == [0xFF, 0xFF];
        let f = |slot: usize| 8 + slot * 16 + 2;
        match u.ty() {
            0x48 if first => r[f(1)] = 1,
            0x4b if first => r[f(6)] = 0,
            0x52..=0x54 if first => {
                for s in 1..=4 {
                    r[f(s)] = 0;
                }
            }
            0x6e => {
                if first {
                    r[f(5)] = 1;
                } else {
                    r[f(0)] = 1;
                }
            }
            0x70 if first => {
                r[f(2)] = 1;
                r[f(4)] = 1;
            }
            0xba if !first => {
                r[f(0)] = 0;
                r[f(1)] = 0;
            }
            0x89 => {
                let copy = r.clone();
                let s = |i: usize| 8 + i * 16;
                r[2] = 4;
                r[3] = 2;
                r[s(3)..s(3) + 16].copy_from_slice(&copy[s(5)..s(5) + 16]);
                r[s(4)..s(4) + 16].copy_from_slice(&copy[s(6)..s(6) + 16]);
                let v4 = f64::from_le_bytes(copy[s(4) + 8..s(4) + 16].try_into().unwrap());
                let v6 = f64::from_le_bytes(copy[s(6) + 8..s(6) + 16].try_into().unwrap());
                if env::var("DBG89").is_ok() {
                    eprintln!("unit {} v4 {v4} v6 {v6}", u.id());
                }
                r[s(4) + 8..s(4) + 16].copy_from_slice(&(v4 * k89 + v6).to_le_bytes());
                r[s(4) + 3] = 0;
                r[s(5)..s(5) + 16].copy_from_slice(&copy[s(7)..s(7) + 16]);
            }
            _ => {}
        }
        out.extend_from_slice(&r);
    }
    out
}

/// Emit one 0x20-byte record per chain head for comparison with `eng00001.prj`.
pub fn build_eng1_records(set: &Set) -> Vec<u8> {
    let mut idx: HashMap<u16, u16> = HashMap::new();
    let mut n = 1u16;
    for u in &set.units {
        if u.prev() == 0 {
            idx.insert(u.id(), n);
            n += 1;
        }
    }
    let mut out = Vec::new();
    for u in &set.units {
        if u.prev() != 0 {
            continue;
        }
        let mut r = [0u8; 0x20];
        let (mut ty, mut ni, mut no, mut nn) =
            (u.ty(), u.n_in() as u8, u.n_out() as u8, u.n_inner() as u16);
        let pin2 = u.const_value(2);
        let iv = if pin2 >= 0.0 { pin2 as u32 } else { 0 };
        match ty {
            0x219 => {
                ty = match iv {
                    0 => 0x201,
                    1 => 0x202,
                    2 => 0x203,
                    3 => 0x204,
                    _ => ty,
                }
            }
            0x21a => {
                ty = match iv {
                    0 => 0x205,
                    1 => 0x206,
                    2 => 0x207,
                    3 => 0x208,
                    4 => 0x209,
                    5 => 0x20a,
                    _ => ty,
                }
            }
            0x89 => {
                ty = 0xffff;
                ni = 3;
                no = 1;
                nn = 2;
            }
            0x95 => ty = 500,
            _ => {}
        }
        r[0..2].copy_from_slice(&ty.to_le_bytes());
        r[2..4].copy_from_slice(&idx.get(&u.id()).copied().unwrap_or(0).to_le_bytes());
        r[4..6].copy_from_slice(&idx.get(&u.sched_next()).copied().unwrap_or(0).to_le_bytes());
        r[8] = ni;
        r[9] = no;
        r[10..12].copy_from_slice(&nn.to_le_bytes());
        let d4 = struct_pin_info_id(set.stn, u32::from(u.id()) - 1, 0);
        r[12..16].copy_from_slice(&d4.to_le_bytes());
        r[16..18].copy_from_slice(
            &idx.get(&u.sched_child())
                .copied()
                .unwrap_or(0)
                .to_le_bytes(),
        );
        out.extend_from_slice(&r);
    }
    out
}

fn cmp(label: &str, a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let diff = (0..n).filter(|&i| a[i] != b[i]).count() + a.len().abs_diff(b.len());
    println!(
        "{label}: ours {} bytes, vendor {} bytes, differing bytes {} ({:.4}% equal)",
        a.len(),
        b.len(),
        diff,
        100.0 * (1.0 - diff as f64 / a.len().max(b.len()).max(1) as f64)
    );
    diff
}

fn main() {
    let dir = PathBuf::from(env::args().nth(1).expect("DataNN dir"));
    let k89: f64 = env::var("K89")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(65536.0);
    let ext = fs::read(dir.join("apu/eng00002.prj.ext")).unwrap();
    let set = load_ext(&ext);
    println!("{} units, stn {}", set.units.len(), set.stn);
    let st = fs::read(dir.join("rdb/structctl.db")).unwrap();
    let ours = build_structctl(&set, k89);
    cmp("structctl.db (from vendor units)", &ours, &st);
    // per-record mismatch report
    let mut bad = 0;
    for i in 0..set.units.len() {
        let a = &ours[0x48 + i * 136..0x48 + (i + 1) * 136];
        let b = &st[0x48 + i * 136..0x48 + (i + 1) * 136];
        if a != b {
            bad += 1;
            if bad <= 6 {
                println!(
                    "record {i} (unit {}, type {:#x}) differs:",
                    set.units[i].id(),
                    set.units[i].ty()
                );
                for j in 0..136 {
                    if a[j] != b[j] {
                        print!(" +{j}:{:02x}/{:02x}", a[j], b[j]);
                    }
                }
                println!();
            }
        }
    }
    println!("records differing: {bad} of {}", set.units.len());
    let e1 = fs::read(dir.join("apu/eng00001.prj")).unwrap();
    let recs = build_eng1_records(&set);
    cmp(
        "eng00001.prj record area (from vendor units)",
        &recs,
        &e1[0x60..],
    );
    let prj = fs::read(dir.join("apu/eng00002.prj")).unwrap();
    // eng00002.prj units == first 0x44 bytes of each ext unit
    let mut buf = Vec::new();
    for u in &set.units {
        buf.extend_from_slice(&u.raw[..0x44]);
    }
    cmp(
        "eng00002.prj unit area == ext[..0x44]",
        &buf,
        &prj[HDR..HDR + buf.len()],
    );
}
