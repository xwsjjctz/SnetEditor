//! Hardware / I/O design of a control station: `DataNN/cfg/DesignIO.cfg` (read-only).
//!
//! The file is the vendor's per-station I/O runtime record (`0x8CA4` bytes, plain, CRC32 in
//! `DesignIO.cfg.hash`). Layout (UWin 1.07a) from the saved files (local notes):
//!
//! ```text
//! +0x008  char[32] station name      +0x028 u32 SNet base address   +0x02C u32 controllers
//! +0x394  64 module slots × 0x200:
//!         +0x00 u8 bus address  +0x01 u8 board type  +0x19 u8 series (5 = UW500)
//!         +0x2D u8 terminal-base type  +0x2E u8 redundancy bits  +0x2F u8 poll time
//!         +0x40 16 × 28-byte analog channel records (analog boards only):
//!               +0 u8 flags (≥ 0x20: +6 holds the channel-module code)
//!               +1 u8 signal type (& 0xE0: 0x20 AI, 0x40 AO; low 5 bits: range)
//! ```
//!
//! The channel record is the same as in the Type-1 I/O scan (`crate::io`), so the signal
//! names come from the same table.

use crate::io::{analog_format, IoKind};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const DESIGN_IO_LEN: usize = 0x8CA4;
const MODULES: usize = 0x394;
const MODULE_LEN: usize = 0x200;
const SLOTS: usize = 64;
const CHANNELS: usize = 0x40;
const CHANNEL_LEN: usize = 28;
/// Vendor series code of the UW500 family; the only one with a name table here.
pub const SERIES_UW500: u8 = 5;

#[derive(Clone, Debug, Serialize)]
pub struct IoDesign {
    pub station_name: String,
    pub snet_address: u32,
    pub controllers: u32,
    pub modules: Vec<IoDesignModule>,
}

#[derive(Clone, Debug, Serialize)]
pub struct IoDesignModule {
    /// Slot 0..63; this is what record points store as their module number.
    pub slot: u8,
    /// I/O bus address (slot 0 is address 8 in both sample projects).
    pub bus_address: u8,
    pub board_type: u8,
    pub series: u8,
    /// Vendor board name (`UW5231` …), UW500 series only.
    pub board: Option<&'static str>,
    pub terminal_type: u8,
    pub terminal: Option<&'static str>,
    /// `+0x2E`: `& 0x0C` and `& 0x03` are the two redundancy fields the vendor tool reads
    /// (0 = single).
    pub redundancy: u8,
    /// `+0x2F` (poll time): 100 on analog, 40 on digital boards here.
    pub poll_time: u8,
    /// What the board carries, from its type (DI/DO counts are fixed by the board).
    pub io: BoardIo,
    pub channels: Vec<IoDesignChannel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardIo {
    /// 16 configurable analog channels (records at +0x40).
    Analog,
    Digital {
        inputs: u8,
        outputs: u8,
    },
    Other,
}

#[derive(Clone, Debug, Serialize)]
pub struct IoDesignChannel {
    pub channel: u8,
    pub kind: IoKind,
    pub signal_type: u8,
    /// Range name (`4～20mA电流`, `Pt100热电阻` …); `None` for an unknown code.
    pub signal: Option<&'static str>,
    pub flags: u8,
    /// `+6` when `flags ≥ 0x20` (UW5231 channels carry a plug-in channel module).
    pub channel_module: Option<u8>,
}

impl IoDesign {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == DESIGN_IO_LEN,
            "DesignIO.cfg is {} bytes, expected {DESIGN_IO_LEN}",
            bytes.len()
        );
        let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let name = &bytes[0x08..0x28];
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let mut modules = Vec::new();
        for slot in 0..SLOTS {
            let block = &bytes[MODULES + slot * MODULE_LEN..MODULES + (slot + 1) * MODULE_LEN];
            if block.iter().all(|&b| b == 0) {
                continue;
            }
            modules.push(IoDesignModule::parse(slot as u8, block));
        }
        Ok(Self {
            station_name: encoding_rs::GBK.decode(&name[..end]).0.into_owned(),
            snet_address: u32_at(0x28),
            controllers: u32_at(0x2C),
            modules,
        })
    }
}

impl IoDesignModule {
    fn parse(slot: u8, block: &[u8]) -> Self {
        let (board_type, series) = (block[1], block[0x19]);
        let uw500 = series == SERIES_UW500;
        let io = if uw500 {
            board_io(board_type)
        } else {
            BoardIo::Other
        };
        let channels = if io == BoardIo::Analog {
            (0..16u8)
                .map(|c| {
                    let start = CHANNELS + usize::from(c) * CHANNEL_LEN;
                    IoDesignChannel::parse(c, &block[start..start + CHANNEL_LEN])
                })
                .collect()
        } else {
            Vec::new()
        };
        Self {
            slot,
            bus_address: block[0],
            board_type,
            series,
            board: uw500.then(|| uw500_board(board_type)).flatten(),
            terminal_type: block[0x2D],
            terminal: uw500.then(|| uw500_terminal(block[0x2D])).flatten(),
            redundancy: block[0x2E],
            poll_time: block[0x2F],
            io,
            channels,
        }
    }

    /// One-line summary such as `16 × AO 4～20mA电流` or `32 DI`.
    pub fn summary(&self) -> String {
        match self.io {
            BoardIo::Digital { inputs, outputs } => match (inputs, outputs) {
                (i, 0) => format!("{i} DI"),
                (0, o) => format!("{o} DO"),
                (i, o) => format!("{i} DI + {o} DO"),
            },
            BoardIo::Analog => {
                let mut groups: Vec<(String, usize)> = Vec::new();
                for channel in &self.channels {
                    let label = format!(
                        "{} {}",
                        kind_label(channel.kind),
                        channel
                            .signal
                            .map_or_else(|| format!("type {}", channel.signal_type), str::to_owned)
                    );
                    match groups.iter_mut().find(|(l, _)| *l == label) {
                        Some((_, n)) => *n += 1,
                        None => groups.push((label, 1)),
                    }
                }
                groups
                    .iter()
                    .map(|(label, n)| format!("{n} × {label}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
            BoardIo::Other => String::new(),
        }
    }

    /// Signal type without channel counts, e.g. `AO 4～20mA电流`, `AI Pt100热电阻`, `DI`;
    /// a mixed analog board lists each kind once (`AI 4～20mA电流, AO 4～20mA电流`).
    pub fn signal_label(&self) -> String {
        match self.io {
            BoardIo::Digital { inputs, outputs } => match (inputs, outputs) {
                (_, 0) => "DI".into(),
                (0, _) => "DO".into(),
                _ => "DI + DO".into(),
            },
            BoardIo::Analog => {
                let mut labels: Vec<String> = Vec::new();
                for channel in &self.channels {
                    let label = format!(
                        "{} {}",
                        kind_label(channel.kind),
                        channel
                            .signal
                            .map_or_else(|| format!("type {}", channel.signal_type), str::to_owned)
                    );
                    if !labels.contains(&label) {
                        labels.push(label);
                    }
                }
                labels.join(", ")
            }
            BoardIo::Other => String::new(),
        }
    }

    /// Number of point-linkable channels.
    pub fn channel_count(&self) -> Option<u8> {
        match self.io {
            BoardIo::Analog => Some(16),
            BoardIo::Digital { inputs, outputs } => Some(inputs + outputs),
            BoardIo::Other => None,
        }
    }
}

impl IoDesignChannel {
    fn parse(channel: u8, record: &[u8]) -> Self {
        let signal_type = record[1];
        let kind = match signal_type & 0xE0 {
            0x20 => IoKind::Ai,
            0x40 => IoKind::Ao,
            _ => IoKind::Unknown,
        };
        Self {
            channel,
            kind,
            signal_type,
            signal: analog_format(kind, signal_type, 0).map(|(name, _, _)| name),
            flags: record[0],
            channel_module: (record[0] >= 0x20).then_some(record[6]),
        }
    }
}

/// `DataNN` folders of a project that hold `cfg/DesignIO.cfg`, as
/// `(folder name, zero-based station index, path)`, sorted by folder name.
/// `wanted` keeps only that folder (case-insensitive, e.g. `Data01`).
pub fn design_files(project: &Path, wanted: Option<&str>) -> Result<Vec<(String, u8, PathBuf)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(project).with_context(|| format!("reading {}", project.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(number) = name
            .strip_prefix("Data")
            .and_then(|n| n.parse::<u8>().ok())
            .filter(|&n| n > 0)
        else {
            continue;
        };
        let path = entry.path().join("cfg").join("DesignIO.cfg");
        if path.is_file() && wanted.is_none_or(|w| w.eq_ignore_ascii_case(&name)) {
            found.push((name, number - 1, path));
        }
    }
    found.sort();
    if found.is_empty() {
        match wanted {
            Some(w) => bail!("{w}/cfg/DesignIO.cfg not found in {}", project.display()),
            None => bail!("no DataNN/cfg/DesignIO.cfg in {}", project.display()),
        }
    }
    Ok(found)
}

pub fn kind_label(kind: IoKind) -> &'static str {
    match kind {
        IoKind::Ai => "AI",
        IoKind::Ao => "AO",
        IoKind::Di => "DI",
        IoKind::Do => "DO",
        IoKind::Unknown => "?",
    }
}

/// UW500 series board names, as the vendor configuration tool names them.
pub fn uw500_board(board_type: u8) -> Option<&'static str> {
    Some(match board_type {
        0x01 => "UW5211",
        0x02 => "UW5212",
        0x03 => "UW5221",
        0x04 => "UW5231",
        0x05 => "UW5213",
        0x06 => "UW5214",
        0x35 => "UW5335",
        0x36 => "UW5336",
        0x41 => "UW5311",
        0x42 => "UW5321",
        0x43 => "UW5331",
        0x44 => "UW5341",
        0x45 => "UW5332",
        0x46 => "UW5322",
        0x72 => "UW5850_C",
        0x75 => "UW5811S",
        0x91 => "UW5131",
        0x93 => "UW5850_D",
        0x95 => "UW5850_M",
        _ => return None,
    })
}

/// Channel layout by board, from the vendor descriptions in `Setting/iominfo0.ini`
/// (`16路…模拟量`, `32路数字量输入` …). Only boards whose layout is plain are listed.
fn board_io(board_type: u8) -> BoardIo {
    match board_type {
        0x01..=0x06 => BoardIo::Analog,
        0x41 | 0x44 => BoardIo::Digital {
            inputs: 32,
            outputs: 0,
        },
        0x42 => BoardIo::Digital {
            inputs: 0,
            outputs: 32,
        },
        0x46 => BoardIo::Digital {
            inputs: 0,
            outputs: 16,
        },
        0x45 => BoardIo::Digital {
            inputs: 16,
            outputs: 16,
        },
        _ => BoardIo::Other,
    }
}

/// UW500 terminal bases / power modules, as the vendor configuration tool names them.
pub fn uw500_terminal(terminal_type: u8) -> Option<&'static str> {
    Some(match terminal_type {
        0x01 => "UW5171",
        0x02 => "UW5172",
        0x03 => "UW5173",
        0x04 => "UW5174",
        0x05 => "UW5175",
        0x11 => "UW5271",
        0x12 => "UW5272",
        0x13 => "UW5273",
        0x14 => "UW5274",
        0x15 => "UW5275",
        0x17 => "UW5277",
        0x18 => "UW5278",
        0x19 => "UW5274_H",
        0x31 => "UW5371",
        0x32 => "UW5372",
        0x33 => "UW5373",
        0x34 => "UW5374",
        0x35 => "UW5375",
        0x36 => "UW5376",
        0x37 => "UW5377",
        0x41 => "UW5381",
        0x42 => "UW5382",
        0x43 => "UW5381_G",
        0x44 => "UW5381_E",
        0x45 => "UW5385",
        0x46 => "UW5385_E",
        0x51 => "UW5471",
        0x52 => "UW5472",
        0x53 => "UW5481",
        0x54 => "UW5482",
        0x55 => "UW5411",
        0x56 => "UW5412",
        0x57 => "UW5413",
        0x71 => "UW5850",
        0x72 => "UW5871S",
        0x73 => "UW5876S",
        0x95 => "UW5395",
        0x96 => "UW5396",
        0x97 => "UW5395_A",
        0xE1 => "UW5483",
        0xE2 => "UW5484",
        0xE3 => "UW5485",
        0xE4 => "UW5136",
        0xE5 => "UW5137",
        0xE6 => "UW5138",
        0xE7 => "UW5137_T",
        0xEA => "UW5472SD",
        0xEB => "UW5484SA",
        0xEC => "UW5484SB",
        _ => return None,
    })
}

/// `[UWxxxx] comment=` lines of `Setting/iominfo0.ini` (GBK).
pub fn board_comments(ini: &[u8]) -> std::collections::HashMap<String, String> {
    let text = encoding_rs::GBK.decode(ini).0;
    let mut out = std::collections::HashMap::new();
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_owned();
        } else if let Some(comment) = line.strip_prefix("comment=") {
            if !comment.is_empty() {
                out.insert(section.clone(), comment.to_owned());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_modules_and_channels() {
        let mut bytes = vec![0u8; DESIGN_IO_LEN];
        bytes[0x08..0x0B].copy_from_slice(b"CS1");
        bytes[0x28] = 4;
        bytes[0x2C] = 2;
        // Slot 0: UW5231 with AO 4-20 mA channels on a UW5271 base.
        let m = MODULES;
        bytes[m] = 8;
        bytes[m + 1] = 4;
        bytes[m + 0x19] = 5;
        bytes[m + 0x2D] = 0x11;
        bytes[m + 0x2F] = 100;
        for c in 0..16 {
            let r = m + CHANNELS + c * CHANNEL_LEN;
            bytes[r] = 0x20;
            bytes[r + 1] = 0x42;
            bytes[r + 6] = 6;
        }
        // Slot 2: UW5311 DI.
        let m = MODULES + 2 * MODULE_LEN;
        bytes[m] = 10;
        bytes[m + 1] = 0x41;
        bytes[m + 0x19] = 5;
        bytes[m + 0x2D] = 0x31;
        let design = IoDesign::parse(&bytes).unwrap();
        assert_eq!(design.station_name, "CS1");
        assert_eq!((design.snet_address, design.controllers), (4, 2));
        assert_eq!(design.modules.len(), 2);
        let ao = &design.modules[0];
        assert_eq!(
            (ao.board, ao.terminal, ao.poll_time),
            (Some("UW5231"), Some("UW5271"), 100)
        );
        assert_eq!(ao.channels[3].kind, IoKind::Ao);
        assert_eq!(ao.channels[3].signal, Some("4～20mA电流"));
        assert_eq!(ao.channels[3].channel_module, Some(6));
        assert_eq!(ao.summary(), "16 × AO 4～20mA电流");
        assert_eq!(ao.signal_label(), "AO 4～20mA电流");
        let di = &design.modules[1];
        assert_eq!((di.slot, di.bus_address, di.board), (2, 10, Some("UW5311")));
        assert_eq!(di.summary(), "32 DI");
        assert_eq!(di.signal_label(), "DI");
        assert_eq!(di.channel_count(), Some(32));
        assert!(IoDesign::parse(&bytes[..100]).is_err());
    }

    #[test]
    fn reads_board_comments() {
        let ini = encoding_rs::GBK
            .encode("[UW5231]\r\ntype=io\r\nmodel=AM5231\r\ncomment=16路模拟量混合输入输出模件\r\n")
            .0;
        assert_eq!(
            board_comments(&ini).get("UW5231").map(String::as_str),
            Some("16路模拟量混合输入输出模件")
        );
    }
}
