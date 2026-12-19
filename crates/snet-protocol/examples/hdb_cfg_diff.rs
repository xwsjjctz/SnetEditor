//! Field-level diff of two `hdb.cfg` files (BlackBox containers are decrypted first; the
//! ciphertext of two saves always differs, the plaintext is what matters).
//!
//! ```text
//! cargo run -p snet-protocol --example hdb_cfg_diff -- <a hdb.cfg> <b hdb.cfg>
//! ```
//!
//! Exit code 0 = identical plaintext, 1 = differences (listed by field), so a vendor save and
//! a file written by `hdb_cfg_edit` can be compared directly.

use anyhow::Result;
use snet_protocol::history::{HdbCfgLayout, HdbConfig};
use snet_protocol::history_config::HdbCfgImage;

const HEADER: usize = 0x48C;
const PERIODS: usize = 0x48C;
const GROUPS: usize = 0x1080;
const POINTS: usize = 0x2868;

fn plain(path: &str) -> Result<Vec<u8>> {
    let bytes = std::fs::read(path)?;
    if bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1") {
        Ok(snet_protocol::decode_project_file(&bytes)?)
    } else {
        Ok(bytes)
    }
}

fn hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(args.len() == 2, "usage: hdb_cfg_diff <a> <b>");
    let (a, b) = (plain(&args[0])?, plain(&args[1])?);
    let mut differences = 0;
    let mut say = |text: String| {
        differences += 1;
        println!("{text}");
    };
    for (name, at, len, count) in [("header", 0usize, HEADER, 1usize)] {
        let _ = (name, count);
        for o in (at..at + len).step_by(4) {
            if a.get(o..o + 4) != b.get(o..o + 4) {
                say(format!(
                    "header +{o:#05x}: {} | {}",
                    a.get(o..o + 4).map_or("-".into(), hex),
                    b.get(o..o + 4).map_or("-".into(), hex)
                ));
            }
        }
    }
    for i in 0..255 {
        let (x, y) = (&a[PERIODS + i * 12..][..12], &b[PERIODS + i * 12..][..12]);
        if x != y {
            say(format!("record type {i}: {} | {}", hex(x), hex(y)));
        }
        let (x, y) = (&a[GROUPS + i * 24..][..24], &b[GROUPS + i * 24..][..24]);
        if x != y {
            say(format!("group {i}: {} | {}", hex(x), hex(y)));
        }
    }
    let ia = HdbCfgImage::parse(&a)?;
    let ib = HdbCfgImage::parse(&b)?;
    if ia.layout() != HdbCfgLayout::Sparse || ib.layout() != HdbCfgLayout::Sparse {
        say("one of the files is not a version 2 (sparse) hdb.cfg".into());
    }
    let (pa, pb) = (ia.points(), ib.points());
    for p in &pa {
        match pb
            .iter()
            .find(|q| (q.station, q.packed_index) == (p.station, p.packed_index))
        {
            None => say(format!(
                "point {}/{:#06x}: only in a ({p:?})",
                p.station, p.packed_index
            )),
            Some(q) if q != p => say(format!(
                "point {}/{:#06x}: {p:?} | {q:?}",
                p.station, p.packed_index
            )),
            _ => {}
        }
    }
    for q in &pb {
        if !pa
            .iter()
            .any(|p| (p.station, p.packed_index) == (q.station, q.packed_index))
        {
            say(format!(
                "point {}/{:#06x}: only in b ({q:?})",
                q.station, q.packed_index
            ));
        }
    }
    let order_a: Vec<_> = pa.iter().map(|p| (p.station, p.packed_index)).collect();
    let order_b: Vec<_> = pb.iter().map(|p| (p.station, p.packed_index)).collect();
    let common_a: Vec<_> = order_a.iter().filter(|k| order_b.contains(k)).collect();
    let common_b: Vec<_> = order_b.iter().filter(|k| order_a.contains(k)).collect();
    if common_a != common_b {
        say("the common points are stored in a different order".into());
    }
    let _ = (POINTS, HdbConfig::parse(&a)?, HdbConfig::parse(&b)?);
    if differences == 0 {
        println!("identical plaintext ({} bytes)", a.len());
        Ok(())
    } else {
        println!("{differences} difference(s)");
        std::process::exit(1)
    }
}
