//! Apply history-configuration edits to a COPY of a project's `DataNN/His/hdb.cfg`
//! (nothing is written in place; the output directory must be new or empty).
//!
//! ```text
//! cargo run -p snet-protocol --example hdb_cfg_edit -- <project> <out-dir> <op> [<op> ...]
//!
//! ops (station/packed are numbers, packed may be 0x-prefixed):
//!   add-period=<seconds>            del-period=<index>
//!   add-group=<name>,<period>       rename-group=<index>,<name>     del-group=<index>
//!   add-point=<station>,<packed>,<group>[,<qs 0|1>[,<precision>]]
//!   del-point=<station>,<packed>    move-point=<station>,<packed>,<group>
//!   qs=<station>,<packed>,<0|1>     precision=<station>,<packed>,<value>
//!   keep=<n|none>                   save-path=<path>
//! ```
//!
//! The result has NOT been verified against a vendor save; the reference saves to
//! compare with are listed in local notes.

use anyhow::{bail, Context, Result};
use snet_protocol::history_config::{edit_hdb_cfg_copy, HdbOp};
use std::path::Path;

fn num(s: &str) -> Result<u32> {
    let s = s.trim();
    match s.strip_prefix("0x") {
        Some(hex) => Ok(u32::from_str_radix(hex, 16)?),
        None => Ok(s.parse()?),
    }
}

fn parse_op(text: &str) -> Result<HdbOp> {
    let (name, value) = text.split_once('=').context("operation is name=value")?;
    let v: Vec<&str> = value.split(',').collect();
    let need = |n: usize| -> Result<()> {
        if v.len() < n {
            bail!("{name} needs {n} comma-separated values");
        }
        Ok(())
    };
    Ok(match name {
        "add-period" => HdbOp::AddPeriod {
            seconds: num(v[0])?,
        },
        "del-period" => HdbOp::DeletePeriod {
            index: num(v[0])? as u8,
        },
        "add-group" => {
            need(2)?;
            HdbOp::AddGroup {
                name: v[0].to_owned(),
                period: num(v[1])? as u8,
            }
        }
        "rename-group" => {
            need(2)?;
            HdbOp::RenameGroup {
                index: num(v[0])? as u8,
                name: v[1].to_owned(),
            }
        }
        "del-group" => HdbOp::DeleteGroup {
            index: num(v[0])? as u8,
        },
        "add-point" => {
            need(3)?;
            HdbOp::AddPoint {
                station: num(v[0])? as u16,
                packed: num(v[1])? as u16,
                group: num(v[2])? as u8,
                qs_follow: v.get(3).map_or(Ok(true), |s| num(s).map(|n| n != 0))?,
                precision: v.get(4).map_or(Ok(0.0), |s| s.parse::<f32>())?,
            }
        }
        "del-point" => {
            need(2)?;
            HdbOp::RemovePoint {
                station: num(v[0])? as u16,
                packed: num(v[1])? as u16,
            }
        }
        "move-point" => {
            need(3)?;
            HdbOp::SetPointGroup {
                station: num(v[0])? as u16,
                packed: num(v[1])? as u16,
                group: num(v[2])? as u8,
            }
        }
        "qs" => {
            need(3)?;
            HdbOp::SetPointQsFollow {
                station: num(v[0])? as u16,
                packed: num(v[1])? as u16,
                on: num(v[2])? != 0,
            }
        }
        "precision" => {
            need(3)?;
            HdbOp::SetPointPrecision {
                station: num(v[0])? as u16,
                packed: num(v[1])? as u16,
                precision: v[2].parse()?,
            }
        }
        "keep" => HdbOp::SetFileKeep {
            keep: if v[0] == "none" {
                None
            } else {
                Some(num(v[0])?)
            },
        },
        "save-path" => HdbOp::SetSavePath {
            path: value.to_owned(),
        },
        other => bail!("unknown operation {other}"),
    })
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        bail!("usage: hdb_cfg_edit <project> <out-dir> <op> [<op> ...] (see the file header)");
    }
    let ops = args[2..]
        .iter()
        .map(|a| parse_op(a))
        .collect::<Result<Vec<_>>>()?;
    let summary = edit_hdb_cfg_copy(Path::new(&args[0]), Path::new(&args[1]), "Data63", &ops)?;
    println!("written {}", summary.written.display());
    println!(
        "points {} -> {}, version counter {} -> {}",
        summary.points_before,
        summary.points_after,
        summary.version_counter_before,
        summary.version_counter_after
    );
    for (op, outcome) in args[2..].iter().zip(&summary.outcomes) {
        println!(
            "{op}: changed={} index={:?}",
            outcome.changed, outcome.index
        );
        for w in outcome.warnings.iter().skip(1) {
            println!("  warning: {w}");
        }
    }
    if !summary.counter_problems.is_empty() {
        println!("counter problems: {:#?}", summary.counter_problems);
    }
    println!("NOTE: {}", snet_protocol::history_config::NOT_VERIFIED);
    Ok(())
}
