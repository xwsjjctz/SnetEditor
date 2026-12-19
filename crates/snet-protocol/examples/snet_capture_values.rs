//! Dump the latest decoded current/quality/alarm values of an SNet capture.
//!
//! Usage: cargo run --example snet_capture_values -- <capture.snetcap> > values.csv
//!
//! The capture is read only; decoding uses the same pure-Rust path as the
//! connector, so the result can be compared offline with a live snapshot.

use snet_protocol::{
    parse_rdb_frame, read_capture, PureRustBlackBox, RdbBlock, SnetFrame, StatusKind,
};
use std::collections::BTreeMap;
use std::fmt::Write as _;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let path = arguments
        .next()
        .ok_or("usage: snet_capture_values <capture.snetcap>")?;
    if arguments.next().is_some() {
        return Err("usage: snet_capture_values <capture.snetcap>".into());
    }

    let records = read_capture(&path)?;
    let mut current: BTreeMap<u16, u32> = BTreeMap::new();
    let mut quality: BTreeMap<u16, u16> = BTreeMap::new();
    let mut alarm: BTreeMap<u16, u16> = BTreeMap::new();
    let mut rejected = 0usize;

    for record in &records {
        let frame = match SnetFrame::parse(&record.datagram) {
            Ok(frame) => frame,
            Err(_) => {
                rejected += 1;
                continue;
            }
        };
        if frame.header.message_type() != 2 {
            continue;
        }
        match parse_rdb_frame(&frame, Some(&PureRustBlackBox)) {
            Ok(RdbBlock::Current(block)) => {
                for sample in &block.samples {
                    current.insert(sample.address.packed_index, sample.raw);
                }
            }
            Ok(RdbBlock::Status(block)) => {
                let target = if block.kind == StatusKind::Quality {
                    &mut quality
                } else {
                    &mut alarm
                };
                for sample in &block.samples {
                    target.insert(sample.address.packed_index, sample.raw);
                }
            }
            Err(_) => rejected += 1,
        }
    }

    let mut output = String::new();
    writeln!(output, "index,current,quality,alarm")?;
    for (index, raw) in &current {
        writeln!(
            output,
            "{index},{raw},{},{}",
            quality.get(index).map_or(String::new(), u16::to_string),
            alarm.get(index).map_or(String::new(), u16::to_string)
        )?;
    }
    print!("{output}");
    eprintln!(
        "records={} rejected={} current={} quality={} alarm={}",
        records.len(),
        rejected,
        current.len(),
        quality.len(),
        alarm.len()
    );
    Ok(())
}
