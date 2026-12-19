//! Offline editing of a control station's hardware design (`DataNN/cfg/DesignIO.cfg`).
//!
//! **Status: not yet verified against a vendor save.** Existing files have
//! passed unchanged round trips. The derivation of the editing rules needs
//! review. Each edit is flagged unverified until independently compared with
//! the corresponding editor operation.
//!
//! The file is the vendor's `0x8CA4`-byte per-station record: a `0x394`-byte header, 64
//! module slots of `0x200` bytes and a `0x910`-byte tail. This module keeps all three
//! regions byte for byte ([`DesignIoImage`]) so that parse → serialize is the identity, and
//! only touches the fields the vendor's own add / delete / edit code touches.
//!
//! Redundant modules occupy consecutive slots (`+0x2E & 0x0C` = 0 single / 4 double /
//! 8 triple, `& 3` = member index) and every channel / terminal / poll-time edit is written
//! to all members, exactly as the vendor tool does.

use crate::{
    crc32,
    io::{analog_format, IoKind},
    io_design::{uw500_board, uw500_terminal, DESIGN_IO_LEN},
};
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};

pub const SLOT_COUNT: usize = 64;
pub const HEADER_LEN: usize = 0x394;
pub const MODULE_LEN: usize = 0x200;
pub const CHANNEL_OFFSET: usize = 0x40;
pub const CHANNEL_LEN: usize = 28;
pub const ANALOG_CHANNELS: usize = 16;
/// Station-type word (`+0x70` read as an int); 5 = UW500 family here.
pub const STATION_TYPE_OFFSET: usize = 0x70;
/// Bus address of slot 0 (the add dialog stores `slot + 8`).
pub const BUS_ADDRESS_BASE: u8 = 8;
const MODULES_END: usize = HEADER_LEN + SLOT_COUNT * MODULE_LEN;

/// Field offsets inside one module block.
pub mod field {
    pub const BUS_ADDRESS: usize = 0x00;
    pub const BOARD_TYPE: usize = 0x01;
    /// u16 bitmask of configured analog channels (analog boards).
    pub const ANALOG_MASK: usize = 0x06;
    /// u32 channel bitmask of digital boards.
    pub const DIGITAL_MASK: usize = 0x0C;
    pub const SERIES: usize = 0x19;
    /// bit 0x80 = module configured.
    pub const FLAGS: usize = 0x2C;
    pub const TERMINAL: usize = 0x2D;
    pub const REDUNDANCY: usize = 0x2E;
    pub const POLL_TIME: usize = 0x2F;
}

/// Offsets inside one 28-byte analog channel record.
pub mod rec {
    pub const FLAGS: usize = 0x00;
    pub const SIGNAL: usize = 0x01;
    pub const CHANNEL_MODULE: usize = 0x06;
    /// AI: default link type from the signal group.
    pub const AI_LINK: usize = 0x0E;
    /// AI: u16 default `wHighLimit` / `wLowLimit` of the range.
    pub const AI_HIGH_LIMIT: usize = 0x14;
    pub const AI_LOW_LIMIT: usize = 0x16;
    /// AO: default link type.
    pub const AO_LINK: usize = 0x18;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Redundancy {
    Single,
    Double,
    Triple,
}

impl Redundancy {
    /// Value of `+0x2E & 0x0C`.
    pub fn bits(self) -> u8 {
        match self {
            Self::Single => 0,
            Self::Double => 4,
            Self::Triple => 8,
        }
    }

    pub fn from_bits(bits: u8) -> Option<Self> {
        match bits & 0x0C {
            0 => Some(Self::Single),
            4 => Some(Self::Double),
            8 => Some(Self::Triple),
            _ => None,
        }
    }

    /// Number of consecutive slots the module occupies.
    pub fn copies(self) -> usize {
        usize::from(self.bits() >> 2) + 1
    }
}

/// One redundant module group (one cabinet position, `copies()` slots).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ModuleGroup {
    pub base_slot: u8,
    pub redundancy: Redundancy,
}

impl ModuleGroup {
    pub fn slots(&self) -> impl Iterator<Item = u8> {
        let base = self.base_slot;
        (0..self.redundancy.copies() as u8).map(move |i| base + i)
    }
}

/// Coarse board class the vendor tool uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VendorBoardKind {
    /// kind 0: analog (16 channel records).
    Analog,
    /// kind 1: digital (bitmask at +0x0C).
    Digital,
    /// kind 2: communication / Modbus (`UW5131`, `UW5850_D/M`).
    Comm,
    /// kind 5: DEH (`UW5335`, `UW5336`).
    Deh,
    /// kinds 3, 4, 6: other families (`0x51/0x52`, `0x61/0x62`, `0x73/0x74`).
    Other(u8),
}

pub fn vendor_board_kind(board_type: u8) -> Option<VendorBoardKind> {
    Some(match board_type {
        1..=8 | 0x11..=0x13 | 0x15..=0x1A | 0x72 | 0x75 => VendorBoardKind::Analog,
        0x35 | 0x36 => VendorBoardKind::Deh,
        0x41..=0x48 | 0x4A | 0x54 | 0x57..=0x5F => VendorBoardKind::Digital,
        0x51 | 0x52 => VendorBoardKind::Other(4),
        0x61 | 0x62 => VendorBoardKind::Other(3),
        0x73 | 0x74 => VendorBoardKind::Other(6),
        0x91 | 0x93 | 0x95 => VendorBoardKind::Comm,
        _ => return None,
    })
}

/// Boards this module can add / re-type: the six 16-channel analog boards and the digital
/// boards `0x41..=0x46`. Everything else needs a vendor reference save first.
pub fn supported_board(board_type: u8) -> bool {
    matches!(board_type, 1..=6 | 0x41..=0x46)
}

/// Default `+0x2F` poll time written by the add dialog: 100 for analog, 40 for digital / DEH
/// (`((type != 0x75) - 1 & 0xC4) + 100`).
pub fn default_poll_time(board_type: u8) -> u8 {
    match vendor_board_kind(board_type) {
        Some(VendorBoardKind::Digital | VendorBoardKind::Deh) => 40,
        _ if board_type == 0x75 => 40,
        _ => 100,
    }
}

/// Terminal bases the add dialog offers per board and redundancy.
/// `None` = the dialog code has no entry for the pair (not validated, not necessarily illegal).
pub fn allowed_terminals(board_type: u8, redundancy: Redundancy) -> Option<&'static [u8]> {
    use Redundancy::{Double, Single, Triple};
    Some(match (board_type, redundancy) {
        (1 | 2, Single) => &[0x14],
        (1 | 2, Double) => &[0x15],
        (1 | 2, Triple) => &[0x13],
        (4, Single) => &[0x11],
        (4, Double) => &[0x12, 0x17],
        (4, Triple) => &[0x13],
        (5, Single) => &[0x11],
        (5, Double) => &[0x12],
        (5, Triple) => &[0x13],
        (6, Single | Double) => &[0x11],
        (6, Triple) => &[0x13],
        (0x41, Single) => &[0x31, 0x34, 0x36],
        (0x41, Double) => &[0x32],
        (0x41, Triple) => &[0x33],
        (0x44, Single) => &[0x34, 0x35],
        (0x46, Single) => &[0x41, 0x45],
        (0x46, Double) => &[0x42],
        _ => return None,
    })
}

/// Digital boards only accept these terminals.
fn digital_terminal_ok(board_type: u8, terminal: u8) -> bool {
    match board_type {
        0x41 => matches!(terminal, 0x31 | 0x34 | 0x36),
        0x46 => matches!(terminal, 0x41 | 0x45),
        0x44 => matches!(terminal, 0x34 | 0x35),
        _ => true,
    }
}

/// `+0x0C` value the add dialog stores for a digital board.
fn digital_mask(board_type: u8) -> u32 {
    match board_type {
        0x42 => 0xFFFF_FFFF,
        0x45 => 0xFFFF_0000,
        0x46 => 0x0000_FFFF,
        _ => 0,
    }
}

/// Default analog channel (`signal type`, link at +0x0E) the add dialog writes per board.
/// `None` for boards without defaults (UW5231: blank until configured).
fn default_channel(board_type: u8) -> Option<(u8, u8, usize)> {
    match board_type {
        1 | 2 => Some((0x29, 0, rec::AI_LINK)),
        3 => Some((0x40, 0, rec::AO_LINK)),
        5 => Some((0x20, 5, rec::AI_LINK)),
        6 => Some((0x27, 4, rec::AI_LINK)),
        _ => None,
    }
}

/// Signal group of an AI signal type.
fn ai_group(t: u8) -> u8 {
    match t & 0x1F {
        0..=5 | 0x0F | 0x10 => 2,
        6 | 7 | 0x0E | 0x15 | 0x16 | 0x19 => 3,
        8 | 9 | 0x17 | 0x1A => 0,
        10..=13 | 0x11..=0x14 | 0x18 => 1,
        _ => 0xFF,
    }
}

/// Signal group of an AO signal type.
fn ao_group(t: u8) -> u8 {
    match t & 0x1F {
        0..=3 | 5 | 0x1C => 0,
        4 | 0x0E..=0x11 | 0x15..=0x17 | 0x1A => 1,
        6..=11 | 0x13 | 0x14 => 2,
        0x0C | 0x0D | 0x12 | 0x18 | 0x19 | 0x1B => 3,
        _ => 0xFF,
    }
}

/// Default link type of an AI/AO signal type.
pub fn default_link(signal_type: u8) -> u8 {
    match signal_type & 0xE0 {
        0x20 => match ai_group(signal_type) {
            2 => 5,
            3 => 4,
            1 => 3,
            _ => 0,
        },
        0x40 => match ao_group(signal_type) {
            2 => 3,
            3 => 2,
            1 => 1,
            _ => 0,
        },
        // No table is available for types 0xA0 / 0xC0 / 0xE0.
        _ => 0,
    }
}

/// `(wHighLimit, wLowLimit)` per range (AI and AO); every range not listed carries the
/// default `(0xCCCD, 0x3333)`.
pub fn default_limits(signal_type: u8) -> (u16, u16) {
    const DEFAULT: (u16, u16) = (0xCCCD, 0x3333);
    const TEMPERATURE: [(u16, u16); 8] = [
        (0xC200, 0x55C0),
        (0x72C0, 0x1CC0),
        (0x86C0, 0x21C0),
        (0x97C0, 0x2600),
        (0xC140, 0x3980),
        (0x3980, 0x1880),
        (0x6500, 0x1DC0),
        (0x2040, 0x1140),
    ];
    let t = usize::from(signal_type & 0x1F);
    match (signal_type & 0xE0, t) {
        (0x20, 0..=7) => TEMPERATURE[t],
        (0x20, 0x0E) | (0x40, 0x12) => (0x06F4, 0x2080),
        (0x20, 0x0F) | (0x40, 0x13) => (0x9C40, 0x2BC0),
        (0x20, 0x10) | (0x40, 0x14) => (0xC200, 0x39C0),
        (0x20, 0x15) | (0x40, 0x18) => (0x2F40, 0x1500),
        (0x40, 6..=13) => TEMPERATURE[t - 6],
        _ => DEFAULT,
    }
}

/// One channel record, decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ChannelView {
    pub channel: u8,
    pub kind: IoKind,
    pub signal_type: u8,
    pub channel_module: u8,
}

/// The whole `DesignIO.cfg`, kept byte for byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesignIoImage {
    header: Vec<u8>,
    slots: Vec<[u8; MODULE_LEN]>,
    tail: Vec<u8>,
}

impl DesignIoImage {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == DESIGN_IO_LEN,
            "DesignIO.cfg is {} bytes, expected {DESIGN_IO_LEN}",
            bytes.len()
        );
        let slots = (0..SLOT_COUNT)
            .map(|s| {
                let at = HEADER_LEN + s * MODULE_LEN;
                let mut block = [0u8; MODULE_LEN];
                block.copy_from_slice(&bytes[at..at + MODULE_LEN]);
                block
            })
            .collect();
        Ok(Self {
            header: bytes[..HEADER_LEN].to_vec(),
            slots,
            tail: bytes[MODULES_END..].to_vec(),
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(DESIGN_IO_LEN);
        out.extend_from_slice(&self.header);
        for slot in &self.slots {
            out.extend_from_slice(slot);
        }
        out.extend_from_slice(&self.tail);
        out
    }

    /// Contents of `DesignIO.cfg.hash`: CRC32 of the whole file, little endian.
    pub fn hash_bytes(&self) -> [u8; 4] {
        crc32::ieee(&self.to_bytes()).to_le_bytes()
    }

    /// Station-type word at `+0x70` (5 = the UW500 family of both sample projects).
    pub fn station_type(&self) -> u8 {
        self.header[STATION_TYPE_OFFSET]
    }

    pub fn block(&self, slot: u8) -> &[u8; MODULE_LEN] {
        &self.slots[usize::from(slot)]
    }

    /// Flag bit 0x80 set and not a Modbus module (`0x73` / `0x74`).
    pub fn is_configured(&self, slot: u8) -> bool {
        let b = self.block(slot);
        b[field::FLAGS] & 0x80 == 0x80 && !matches!(b[field::BOARD_TYPE], 0x73 | 0x74)
    }

    /// All redundant groups, by base slot.
    pub fn groups(&self) -> Vec<ModuleGroup> {
        (0..SLOT_COUNT as u8)
            .filter(|&s| self.is_configured(s) && self.block(s)[field::REDUNDANCY] & 3 == 0)
            .map(|s| ModuleGroup {
                base_slot: s,
                redundancy: Redundancy::from_bits(self.block(s)[field::REDUNDANCY])
                    .unwrap_or(Redundancy::Single),
            })
            .collect()
    }

    /// Group that `slot` belongs to (any member slot).
    pub fn group_of(&self, slot: u8) -> Option<ModuleGroup> {
        ensure_slot(slot).ok()?;
        if !self.is_configured(slot) {
            return None;
        }
        let base = slot.checked_sub(self.block(slot)[field::REDUNDANCY] & 3)?;
        let red = Redundancy::from_bits(self.block(base)[field::REDUNDANCY])?;
        Some(ModuleGroup {
            base_slot: base,
            redundancy: red,
        })
    }

    pub fn channel(&self, slot: u8, channel: u8) -> Option<ChannelView> {
        let block = self.slots.get(usize::from(slot))?;
        if usize::from(channel) >= ANALOG_CHANNELS {
            return None;
        }
        let at = CHANNEL_OFFSET + usize::from(channel) * CHANNEL_LEN;
        let r = &block[at..at + CHANNEL_LEN];
        let signal_type = r[rec::SIGNAL];
        Some(ChannelView {
            channel,
            kind: match signal_type & 0xE0 {
                0x20 => IoKind::Ai,
                0x40 => IoKind::Ao,
                _ => IoKind::Unknown,
            },
            signal_type,
            channel_module: r[rec::CHANNEL_MODULE],
        })
    }

    /// Apply one operation; see [`HardwareOp`].
    pub fn apply(&mut self, op: &HardwareOp) -> Result<OpOutcome> {
        match op {
            HardwareOp::AddModule {
                slot,
                board_type,
                terminal,
                redundancy,
                cabinet_position,
                poll_time,
            } => self.add_module(
                *slot,
                *board_type,
                *terminal,
                *redundancy,
                *poll_time,
                *cabinet_position,
            ),
            HardwareOp::DeleteModule { slot } => self.delete_module(*slot),
            HardwareOp::ChangeBoard {
                slot,
                board_type,
                terminal,
            } => self.change_board(*slot, *board_type, *terminal),
            HardwareOp::SetRedundancy {
                slot,
                redundancy,
                terminal,
            } => self.set_redundancy(*slot, *redundancy, *terminal),
            HardwareOp::SetTerminal { slot, terminal } => self.set_terminal(*slot, *terminal),
            HardwareOp::SetPollTime { slot, poll_time } => self.set_poll_time(*slot, *poll_time),
            HardwareOp::SetChannelSignal {
                slot,
                channel,
                signal_type,
            } => self.set_channel_signal(*slot, *channel, *signal_type),
            HardwareOp::SetChannelBlk {
                slot,
                channel,
                signal_type,
                channel_module,
            } => self.set_channel_blk(*slot, *channel, *signal_type, *channel_module),
        }
    }

    /// Add dialog OnOK: build the block in a zeroed buffer
    /// and copy it into the slot(s). Redundant copies are consecutive slots with bus address
    /// `+1`, `+2` and `+0x2E` = `mode | index`.
    fn add_module(
        &mut self,
        slot: u8,
        board_type: u8,
        terminal: u8,
        redundancy: Redundancy,
        poll_time: Option<u8>,
        cabinet_position: Option<u8>,
    ) -> Result<OpOutcome> {
        ensure_slot(slot)?;
        self.ensure_station_type()?;
        ensure!(
            supported_board(board_type),
            "board type {board_type:#04x} is not supported for offline add (supported: UW5211/5212/5221/5231/5213/5214 and UW5311..UW5322)"
        );
        let copies = redundancy.copies();
        ensure!(
            usize::from(slot) + copies <= SLOT_COUNT,
            "{copies} redundant copies from slot {slot} run past slot 63"
        );
        for s in slot..slot + copies as u8 {
            ensure!(
                self.block(s)[field::FLAGS] & 0x80 == 0,
                "slot {s} is already configured"
            );
        }
        let mut warnings = vec![UNVERIFIED.to_owned()];
        match allowed_terminals(board_type, redundancy) {
            Some(list) if !list.contains(&terminal) => warnings.push(format!(
                "terminal base {terminal:#04x} is not in the vendor dialog's list {list:02X?} for this board/redundancy"
            )),
            None => warnings.push(
                "the vendor add dialog has no terminal list for this board/redundancy; terminal not validated"
                    .into(),
            ),
            _ => {}
        }
        if uw500_terminal(terminal).is_none() {
            warnings.push(format!("terminal base {terminal:#04x} has no known name"));
        }
        if board_type == 4 {
            warnings.push(
                "UW5231 starts with blank channel records (mask 0); configure each channel with SetChannelBlk"
                    .into(),
            );
        }
        let poll = poll_time.unwrap_or_else(|| default_poll_time(board_type));
        let series = self.station_type();

        let mut template = [0u8; MODULE_LEN];
        template[field::BOARD_TYPE] = board_type;
        template[field::SERIES] = series;
        template[field::FLAGS] = 0x80;
        template[field::TERMINAL] = terminal;
        template[field::POLL_TIME] = poll;
        match vendor_board_kind(board_type) {
            Some(VendorBoardKind::Analog) => {
                if let Some((signal, link, link_at)) = default_channel(board_type) {
                    template[field::ANALOG_MASK..field::ANALOG_MASK + 2]
                        .copy_from_slice(&0xFFFFu16.to_le_bytes());
                    for c in 0..ANALOG_CHANNELS {
                        let at = CHANNEL_OFFSET + c * CHANNEL_LEN;
                        template[at + rec::SIGNAL] = signal;
                        template[at + link_at] = link;
                    }
                }
            }
            Some(VendorBoardKind::Digital) => {
                template[field::DIGITAL_MASK..field::DIGITAL_MASK + 4]
                    .copy_from_slice(&digital_mask(board_type).to_le_bytes());
            }
            _ => {}
        }
        for j in 0..copies {
            let mut block = template;
            block[field::BUS_ADDRESS] = BUS_ADDRESS_BASE + slot + j as u8;
            block[field::REDUNDANCY] = redundancy.bits() | j as u8;
            self.slots[usize::from(slot) + j] = block;
        }
        Ok(OpOutcome {
            slots_written: (slot..slot + copies as u8).collect(),
            slots_cleared: vec![],
            cabinet: CabinetEffect::Add {
                slot,
                position: cabinet_position,
            },
            warnings,
        })
    }

    /// Clear every block of the group and remove the cabinet entry. The vendor does
    /// not touch the point database.
    fn delete_module(&mut self, slot: u8) -> Result<OpOutcome> {
        ensure_slot(slot)?;
        let group = self
            .group_of(slot)
            .ok_or_else(|| anyhow::anyhow!("slot {slot} is not configured"))?;
        let mut warnings = vec![
            UNVERIFIED.to_owned(),
            "the vendor does not touch the point database on delete: points linked to the removed slot(s) become dangling"
                .into(),
        ];
        if self.block(group.base_slot)[field::BOARD_TYPE] == 0x91 {
            bail!("communication module UW5131 also owns Modbus device records; not supported offline");
        }
        for s in group.slots() {
            self.slots[usize::from(s)] = [0u8; MODULE_LEN];
        }
        if group.base_slot != slot {
            warnings.push(format!(
                "slot {slot} is a redundant member; the whole group from slot {} was removed",
                group.base_slot
            ));
        }
        Ok(OpOutcome {
            slots_written: vec![],
            slots_cleared: group.slots().collect(),
            cabinet: CabinetEffect::Remove {
                slot: group.base_slot,
            },
            warnings,
        })
    }

    /// The vendor has no in-place board change; this is delete + add on the same slot,
    /// redundancy, poll time and cabinet position. Channel records reset to the new board's
    /// defaults.
    fn change_board(
        &mut self,
        slot: u8,
        board_type: u8,
        terminal: Option<u8>,
    ) -> Result<OpOutcome> {
        let group = self
            .group_of(slot)
            .ok_or_else(|| anyhow::anyhow!("slot {slot} is not configured"))?;
        let old = *self.block(group.base_slot);
        ensure!(
            old[field::BOARD_TYPE] != board_type,
            "slot {slot} already holds board type {board_type:#04x}"
        );
        let terminal = terminal.unwrap_or(old[field::TERMINAL]);
        let backup = self.clone();
        let result = self
            .delete_module(group.base_slot)
            .and_then(|_| {
                self.add_module(
                    group.base_slot,
                    board_type,
                    terminal,
                    group.redundancy,
                    None,
                    None,
                )
            })
            .map(|mut out| {
                out.cabinet = CabinetEffect::Keep;
                out.slots_cleared = vec![];
                out.warnings.push(format!(
                    "board changed {} -> {} as delete + add: channel configuration reset to the new board's defaults; vendor has no in-place change",
                    uw500_board(old[field::BOARD_TYPE]).unwrap_or("?"),
                    uw500_board(board_type).unwrap_or("?"),
                ));
                if terminal == old[field::TERMINAL] {
                    out.warnings.push(
                        "terminal base kept from the old board; check it fits the new board".into(),
                    );
                }
                out
            });
        if result.is_err() {
            *self = backup;
        }
        result
    }

    /// Redundancy cannot be edited in place by the vendor (no export for it); this is
    /// delete + add on the same board, resetting channel records to defaults.
    fn set_redundancy(
        &mut self,
        slot: u8,
        redundancy: Redundancy,
        terminal: Option<u8>,
    ) -> Result<OpOutcome> {
        let group = self
            .group_of(slot)
            .ok_or_else(|| anyhow::anyhow!("slot {slot} is not configured"))?;
        ensure!(
            group.redundancy != redundancy,
            "slot {slot} already has this redundancy"
        );
        let old = *self.block(group.base_slot);
        let board = old[field::BOARD_TYPE];
        let terminal = terminal
            .or_else(|| allowed_terminals(board, redundancy).and_then(|l| l.first().copied()))
            .unwrap_or(old[field::TERMINAL]);
        let backup = self.clone();
        let result = self
            .delete_module(group.base_slot)
            .and_then(|_| {
                self.add_module(
                    group.base_slot,
                    board,
                    terminal,
                    redundancy,
                    Some(old[field::POLL_TIME]),
                    None,
                )
            })
            .map(|mut out| {
                out.cabinet = CabinetEffect::Keep;
                out.slots_cleared = group
                    .slots()
                    .filter(|s| !out.slots_written.contains(s))
                    .collect();
                out.warnings.push(
                    "redundancy changed as delete + add: channel configuration reset to board defaults; vendor has no in-place change"
                        .into(),
                );
                out
            });
        if result.is_err() {
            *self = backup;
        }
        result
    }

    /// Digital boards accept only their own
    /// terminal list; written to all group members.
    fn set_terminal(&mut self, slot: u8, terminal: u8) -> Result<OpOutcome> {
        let group = self
            .group_of(slot)
            .ok_or_else(|| anyhow::anyhow!("slot {slot} is not configured"))?;
        let board = self.block(group.base_slot)[field::BOARD_TYPE];
        if vendor_board_kind(board) == Some(VendorBoardKind::Digital) {
            ensure!(
                digital_terminal_ok(board, terminal),
                "the vendor refuses terminal base {terminal:#04x} on board {board:#04x}"
            );
        }
        let mut warnings = vec![UNVERIFIED.to_owned()];
        if let Some(list) = allowed_terminals(board, group.redundancy) {
            if !list.contains(&terminal) {
                warnings.push(format!(
                    "terminal base {terminal:#04x} is not in the vendor dialog's list {list:02X?}"
                ));
            }
        }
        for s in group.slots() {
            self.slots[usize::from(s)][field::TERMINAL] = terminal;
        }
        Ok(OpOutcome {
            slots_written: group.slots().collect(),
            slots_cleared: vec![],
            cabinet: CabinetEffect::Keep,
            warnings,
        })
    }

    /// Plain byte store of the poll time into every member.
    fn set_poll_time(&mut self, slot: u8, poll_time: u8) -> Result<OpOutcome> {
        let group = self
            .group_of(slot)
            .ok_or_else(|| anyhow::anyhow!("slot {slot} is not configured"))?;
        let mut warnings = vec![UNVERIFIED.to_owned()];
        if !matches!(poll_time, 40 | 100) {
            warnings.push(format!(
                "poll time {poll_time} is neither 40 (digital) nor 100 (analog); unit is unconfirmed"
            ));
        }
        for s in group.slots() {
            self.slots[usize::from(s)][field::POLL_TIME] = poll_time;
        }
        Ok(OpOutcome {
            slots_written: group.slots().collect(),
            slots_cleared: vec![],
            cabinet: CabinetEffect::Keep,
            warnings,
        })
    }

    /// Signal-type edit for the standard analog boards (non-`0x36`, non-`0x75` branch). The
    /// record's direction bits are kept; AI also rewrites
    /// the default link and limit words, AO the default link.
    fn set_channel_signal(&mut self, slot: u8, channel: u8, signal_type: u8) -> Result<OpOutcome> {
        let group = self
            .group_of(slot)
            .ok_or_else(|| anyhow::anyhow!("slot {slot} is not configured"))?;
        let board = self.block(group.base_slot)[field::BOARD_TYPE];
        ensure!(
            (1..=6).contains(&board),
            "channel signal edit is implemented for UW5211/5212/5221/5231/5213/5214 only"
        );
        ensure!(
            usize::from(channel) < ANALOG_CHANNELS,
            "channel {channel} out of range 0..15"
        );
        let at = CHANNEL_OFFSET + usize::from(channel) * CHANNEL_LEN;
        let old = self.block(group.base_slot)[at + rec::SIGNAL];
        let direction = old & 0xE0;
        ensure!(
            matches!(direction, 0x20 | 0x40),
            "channel {channel} has no AI/AO record (signal byte {old:#04x}); use SetChannelBlk on UW5231"
        );
        ensure!(
            signal_type & 0xE0 == 0 || signal_type & 0xE0 == direction,
            "signal type {signal_type:#04x} would change the channel direction; use SetChannelBlk (UW5231)"
        );
        let new = direction | (signal_type & 0x1F);
        let mut warnings = vec![UNVERIFIED.to_owned()];
        let kind = if direction == 0x20 {
            IoKind::Ai
        } else {
            IoKind::Ao
        };
        if analog_format(kind, new, 0).is_none() {
            warnings.push(format!(
                "signal type {new:#04x} has no known range name in the I/O decoder"
            ));
        }
        let (high, low) = default_limits(new);
        for s in group.slots() {
            let r = &mut self.slots[usize::from(s)][at..at + CHANNEL_LEN];
            r[rec::SIGNAL] = new;
            if direction == 0x20 {
                r[rec::AI_LINK] = default_link(new);
                r[rec::AI_HIGH_LIMIT..rec::AI_HIGH_LIMIT + 2].copy_from_slice(&high.to_le_bytes());
                r[rec::AI_LOW_LIMIT..rec::AI_LOW_LIMIT + 2].copy_from_slice(&low.to_le_bytes());
            } else {
                r[rec::AO_LINK] = default_link(new);
            }
        }
        Ok(OpOutcome {
            slots_written: group.slots().collect(),
            slots_cleared: vec![],
            cabinet: CabinetEffect::Keep,
            warnings,
        })
    }

    /// Channel-block edit for UW5231: full signal byte (direction
    /// included) plus the plug-in channel-module code; sets the channel's bit in the mask.
    /// `signal_type == 0` clears the channel.
    fn set_channel_blk(
        &mut self,
        slot: u8,
        channel: u8,
        signal_type: u8,
        channel_module: u8,
    ) -> Result<OpOutcome> {
        let group = self
            .group_of(slot)
            .ok_or_else(|| anyhow::anyhow!("slot {slot} is not configured"))?;
        let board = self.block(group.base_slot)[field::BOARD_TYPE];
        ensure!(
            board == 4,
            "channel module configuration applies to UW5231 only"
        );
        ensure!(
            usize::from(channel) < ANALOG_CHANNELS,
            "channel {channel} out of range 0..15"
        );
        let dir = signal_type & 0xE0;
        ensure!(
            signal_type == 0 || matches!(dir, 0x20 | 0x40),
            "only AI (0x2x) and AO (0x4x) channel modules are implemented for UW5231"
        );
        let at = CHANNEL_OFFSET + usize::from(channel) * CHANNEL_LEN;
        let mut warnings = vec![UNVERIFIED.to_owned()];
        if signal_type != 0 {
            warnings.push(
                "channel-module codes are unmapped (the table is built from iominfo at runtime); a code of 6 is what both sample projects carry for AO 4-20 mA"
                    .into(),
            );
        }
        for s in group.slots() {
            let block = &mut self.slots[usize::from(s)];
            let mask_at = field::ANALOG_MASK;
            let mut mask = u16::from_le_bytes([block[mask_at], block[mask_at + 1]]);
            if signal_type == 0 {
                mask &= !(1u16 << channel);
                block[at..at + CHANNEL_LEN].fill(0);
            } else {
                mask |= 1u16 << channel;
                block[at + rec::FLAGS] = 0x20;
                block[at + rec::SIGNAL] = signal_type;
                block[at + rec::CHANNEL_MODULE] = channel_module;
                if dir == 0x20 {
                    block[at + rec::AI_LINK] = default_link(signal_type);
                } else {
                    block[at + rec::AO_LINK] = default_link(signal_type);
                }
                if group.redundancy == Redundancy::Double {
                    block[field::TERMINAL] = if dir == 0x20 { 0x12 } else { 0x17 };
                }
            }
            block[mask_at..mask_at + 2].copy_from_slice(&mask.to_le_bytes());
        }
        if signal_type != 0 && group.redundancy == Redundancy::Double {
            warnings.push(
                "double-redundant UW5231: the vendor also forces the terminal base to 0x12 (AI) / 0x17 (AO) on every call; the last call wins"
                    .into(),
            );
        }
        Ok(OpOutcome {
            slots_written: group.slots().collect(),
            slots_cleared: vec![],
            cabinet: CabinetEffect::Keep,
            warnings,
        })
    }

    fn ensure_station_type(&self) -> Result<()> {
        ensure!(
            self.station_type() == 5,
            "station type {} is not the UW500 family (5); other families have other module layouts",
            self.station_type()
        );
        Ok(())
    }
}

fn ensure_slot(slot: u8) -> Result<()> {
    ensure!(
        usize::from(slot) < SLOT_COUNT,
        "slot {slot} out of range 0..63"
    );
    Ok(())
}

const UNVERIFIED: &str =
    "NOT verified against a vendor save: layout and semantics are from file-format analysis only";

/// What the cabinet-position file (`CfgPos.cfg`) must do for an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CabinetEffect {
    Keep,
    /// `position == None`: the vendor default, the lowest unused position.
    Add {
        slot: u8,
        position: Option<u8>,
    },
    Remove {
        slot: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OpOutcome {
    pub slots_written: Vec<u8>,
    pub slots_cleared: Vec<u8>,
    pub cabinet: CabinetEffect,
    pub warnings: Vec<String>,
}

/// One hardware edit. All operations act on the whole redundancy group of `slot`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HardwareOp {
    AddModule {
        slot: u8,
        board_type: u8,
        terminal: u8,
        redundancy: Redundancy,
        /// Cabinet position (`CfgPos.cfg`); `None` = lowest unused.
        #[serde(default)]
        cabinet_position: Option<u8>,
        #[serde(default)]
        poll_time: Option<u8>,
    },
    DeleteModule {
        slot: u8,
    },
    ChangeBoard {
        slot: u8,
        board_type: u8,
        #[serde(default)]
        terminal: Option<u8>,
    },
    SetRedundancy {
        slot: u8,
        redundancy: Redundancy,
        #[serde(default)]
        terminal: Option<u8>,
    },
    SetTerminal {
        slot: u8,
        terminal: u8,
    },
    SetPollTime {
        slot: u8,
        poll_time: u8,
    },
    /// Range type of one AI/AO channel (low 5 bits of the signal byte).
    SetChannelSignal {
        slot: u8,
        channel: u8,
        signal_type: u8,
    },
    /// UW5231 channel: full signal byte plus channel-module code.
    SetChannelBlk {
        slot: u8,
        channel: u8,
        signal_type: u8,
        channel_module: u8,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank(station_type: u8) -> DesignIoImage {
        let mut bytes = vec![0u8; DESIGN_IO_LEN];
        bytes[0x08..0x0B].copy_from_slice(b"CS1");
        bytes[STATION_TYPE_OFFSET] = station_type;
        bytes[0x8394] = 0x4C;
        bytes[0x839A..0x839C].copy_from_slice(&[0xFF, 0xFF]);
        DesignIoImage::parse(&bytes).unwrap()
    }

    fn add(img: &mut DesignIoImage, slot: u8, board: u8, terminal: u8, r: Redundancy) {
        img.apply(&HardwareOp::AddModule {
            slot,
            board_type: board,
            terminal,
            redundancy: r,
            cabinet_position: None,
            poll_time: None,
        })
        .unwrap();
    }

    #[test]
    fn parse_serialize_is_the_identity() {
        let mut bytes = vec![0u8; DESIGN_IO_LEN];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let img = DesignIoImage::parse(&bytes).unwrap();
        assert_eq!(img.to_bytes(), bytes);
        assert_eq!(img.hash_bytes(), crc32::ieee(&bytes).to_le_bytes());
        assert!(DesignIoImage::parse(&bytes[1..]).is_err());
    }

    #[test]
    fn adds_analog_modules_with_the_vendor_defaults() {
        let mut img = blank(5);
        add(&mut img, 2, 6, 0x11, Redundancy::Single);
        let b = img.block(2);
        assert_eq!(&b[0..2], &[8 + 2, 6]);
        assert_eq!(b[field::SERIES], 5);
        assert_eq!(b[field::FLAGS], 0x80);
        assert_eq!(b[field::TERMINAL], 0x11);
        assert_eq!(b[field::POLL_TIME], 100);
        assert_eq!(
            &b[field::ANALOG_MASK..field::ANALOG_MASK + 2],
            &[0xFF, 0xFF]
        );
        for c in 0..16 {
            let at = CHANNEL_OFFSET + c * CHANNEL_LEN;
            assert_eq!(b[at + rec::SIGNAL], 0x27);
            assert_eq!(b[at + rec::AI_LINK], 4);
        }
        // UW5212: 4-20 mA with link 0
        add(&mut img, 3, 2, 0x14, Redundancy::Single);
        assert_eq!(img.block(3)[CHANNEL_OFFSET + rec::SIGNAL], 0x29);
        assert_eq!(img.block(3)[CHANNEL_OFFSET + rec::AI_LINK], 0);
        // UW5231 starts blank
        add(&mut img, 4, 4, 0x11, Redundancy::Single);
        assert_eq!(
            &img.block(4)[field::ANALOG_MASK..field::ANALOG_MASK + 2],
            &[0, 0]
        );
        assert_eq!(img.block(4)[CHANNEL_OFFSET + rec::SIGNAL], 0);
        // tail and header untouched
        let bytes = img.to_bytes();
        assert_eq!(bytes[0x8394], 0x4C);
        assert_eq!(&bytes[0x839A..0x839C], &[0xFF, 0xFF]);
    }

    #[test]
    fn adds_digital_modules_and_redundant_groups() {
        let mut img = blank(5);
        add(&mut img, 8, 0x46, 0x41, Redundancy::Single);
        let b = img.block(8);
        assert_eq!(b[field::POLL_TIME], 40);
        assert_eq!(
            u32::from_le_bytes(
                b[field::DIGITAL_MASK..field::DIGITAL_MASK + 4]
                    .try_into()
                    .unwrap()
            ),
            0xFFFF
        );
        add(&mut img, 10, 0x41, 0x32, Redundancy::Double);
        assert_eq!(img.block(10)[field::REDUNDANCY], 4);
        assert_eq!(img.block(11)[field::REDUNDANCY], 5);
        assert_eq!(img.block(11)[field::BUS_ADDRESS], 8 + 11);
        add(&mut img, 20, 2, 0x13, Redundancy::Triple);
        assert_eq!(
            [20, 21, 22].map(|s| img.block(s)[field::REDUNDANCY]),
            [8, 9, 10]
        );
        let groups = img.groups();
        assert_eq!(groups.len(), 3);
        assert_eq!(img.group_of(21).unwrap().base_slot, 20);
        // occupied target slot and station type are refused
        assert!(img
            .apply(&HardwareOp::AddModule {
                slot: 11,
                board_type: 2,
                terminal: 0x14,
                redundancy: Redundancy::Single,
                cabinet_position: None,
                poll_time: None,
            })
            .is_err());
        assert!(blank(3)
            .apply(&HardwareOp::AddModule {
                slot: 0,
                board_type: 2,
                terminal: 0x14,
                redundancy: Redundancy::Single,
                cabinet_position: None,
                poll_time: None,
            })
            .is_err());
    }

    #[test]
    fn delete_clears_the_whole_group_and_reports_the_cabinet_effect() {
        let mut img = blank(5);
        let before = img.clone();
        add(&mut img, 6, 5, 0x12, Redundancy::Double);
        let out = img.apply(&HardwareOp::DeleteModule { slot: 7 }).unwrap();
        assert_eq!(out.slots_cleared, vec![6, 7]);
        assert_eq!(out.cabinet, CabinetEffect::Remove { slot: 6 });
        assert_eq!(img, before);
        assert!(img.apply(&HardwareOp::DeleteModule { slot: 6 }).is_err());
    }

    #[test]
    fn channel_signal_edit_matches_the_vendor_record_layout() {
        let mut img = blank(5);
        add(&mut img, 2, 6, 0x11, Redundancy::Single);
        // UW5214 channel 3: Pt100 (0x2E)
        img.apply(&HardwareOp::SetChannelSignal {
            slot: 2,
            channel: 3,
            signal_type: 0x2E,
        })
        .unwrap();
        let at = CHANNEL_OFFSET + 3 * CHANNEL_LEN;
        let r = &img.block(2)[at..at + CHANNEL_LEN];
        assert_eq!(r[rec::SIGNAL], 0x2E);
        assert_eq!(r[rec::AI_LINK], 4);
        assert_eq!(u16::from_le_bytes([r[0x14], r[0x15]]), 0x06F4);
        assert_eq!(u16::from_le_bytes([r[0x16], r[0x17]]), 0x2080);
        // neighbours untouched
        assert_eq!(img.block(2)[CHANNEL_OFFSET + 2 * CHANNEL_LEN + 1], 0x27);
        // direction cannot be changed
        assert!(img
            .apply(&HardwareOp::SetChannelSignal {
                slot: 2,
                channel: 3,
                signal_type: 0x42,
            })
            .is_err());
        assert!(img
            .apply(&HardwareOp::SetChannelSignal {
                slot: 2,
                channel: 16,
                signal_type: 0x2E,
            })
            .is_err());
    }

    #[test]
    fn channel_signal_edit_reaches_every_redundant_member() {
        let mut img = blank(5);
        add(&mut img, 0, 2, 0x15, Redundancy::Double);
        img.apply(&HardwareOp::SetChannelSignal {
            slot: 1,
            channel: 0,
            signal_type: 0x2A,
        })
        .unwrap();
        for s in [0, 1] {
            assert_eq!(img.block(s)[CHANNEL_OFFSET + rec::SIGNAL], 0x2A);
            // group 1 -> link 3, default limits
            assert_eq!(img.block(s)[CHANNEL_OFFSET + rec::AI_LINK], 3);
            assert_eq!(
                u16::from_le_bytes([
                    img.block(s)[CHANNEL_OFFSET + 0x14],
                    img.block(s)[CHANNEL_OFFSET + 0x15]
                ]),
                0xCCCD
            );
        }
    }

    #[test]
    fn uw5231_channel_modules_set_the_mask_and_double_terminal_rule() {
        let mut img = blank(5);
        add(&mut img, 0, 4, 0x12, Redundancy::Double);
        img.apply(&HardwareOp::SetChannelBlk {
            slot: 0,
            channel: 2,
            signal_type: 0x42,
            channel_module: 6,
        })
        .unwrap();
        for s in [0, 1] {
            let b = img.block(s);
            let at = CHANNEL_OFFSET + 2 * CHANNEL_LEN;
            assert_eq!(b[at], 0x20);
            assert_eq!(b[at + 1], 0x42);
            assert_eq!(b[at + 6], 6);
            assert_eq!(b[field::ANALOG_MASK], 0b100);
            assert_eq!(b[field::TERMINAL], 0x17);
        }
        img.apply(&HardwareOp::SetChannelBlk {
            slot: 0,
            channel: 2,
            signal_type: 0,
            channel_module: 0,
        })
        .unwrap();
        assert_eq!(img.block(0)[field::ANALOG_MASK], 0);
        assert_eq!(img.block(0)[CHANNEL_OFFSET + 2 * CHANNEL_LEN + 1], 0);
        // other boards refuse it
        add(&mut img, 4, 2, 0x14, Redundancy::Single);
        assert!(img
            .apply(&HardwareOp::SetChannelBlk {
                slot: 4,
                channel: 0,
                signal_type: 0x22,
                channel_module: 1,
            })
            .is_err());
    }

    #[test]
    fn terminal_and_poll_time_edits_follow_the_vendor_rules() {
        let mut img = blank(5);
        add(&mut img, 8, 0x41, 0x31, Redundancy::Single);
        assert!(img
            .apply(&HardwareOp::SetTerminal {
                slot: 8,
                terminal: 0x41,
            })
            .is_err());
        img.apply(&HardwareOp::SetTerminal {
            slot: 8,
            terminal: 0x34,
        })
        .unwrap();
        assert_eq!(img.block(8)[field::TERMINAL], 0x34);
        add(&mut img, 10, 5, 0x12, Redundancy::Double);
        let out = img
            .apply(&HardwareOp::SetPollTime {
                slot: 11,
                poll_time: 50,
            })
            .unwrap();
        assert_eq!(out.slots_written, vec![10, 11]);
        assert!(out.warnings.iter().any(|w| w.contains("poll time 50")));
        assert_eq!([10, 11].map(|s| img.block(s)[field::POLL_TIME]), [50, 50]);
    }

    #[test]
    fn change_board_and_redundancy_are_delete_plus_add_and_roll_back_on_error() {
        let mut img = blank(5);
        add(&mut img, 2, 6, 0x11, Redundancy::Single);
        let out = img
            .apply(&HardwareOp::ChangeBoard {
                slot: 2,
                board_type: 5,
                terminal: None,
            })
            .unwrap();
        assert_eq!(out.cabinet, CabinetEffect::Keep);
        assert_eq!(img.block(2)[field::BOARD_TYPE], 5);
        assert_eq!(img.block(2)[CHANNEL_OFFSET + rec::SIGNAL], 0x20);
        assert_eq!(img.block(2)[CHANNEL_OFFSET + rec::AI_LINK], 5);

        // single -> double needs slot 3 free
        add(&mut img, 3, 2, 0x14, Redundancy::Single);
        let before = img.clone();
        assert!(img
            .apply(&HardwareOp::SetRedundancy {
                slot: 2,
                redundancy: Redundancy::Double,
                terminal: None,
            })
            .is_err());
        assert_eq!(img, before, "a failed edit must leave the image untouched");
        img.apply(&HardwareOp::DeleteModule { slot: 3 }).unwrap();
        img.apply(&HardwareOp::SetRedundancy {
            slot: 2,
            redundancy: Redundancy::Double,
            terminal: None,
        })
        .unwrap();
        assert_eq!(img.block(3)[field::REDUNDANCY], 5);
        assert_eq!(img.block(2)[field::TERMINAL], 0x12);
    }

    #[test]
    fn default_tables_match_the_vendor_samples() {
        assert_eq!(default_link(0x2E), 4);
        assert_eq!(default_link(0x29), 0);
        assert_eq!(default_link(0x20), 5);
        // AO 4-20 mA (type 2) is signal group 0 -> link 0, as in the sample UW5231 records
        assert_eq!(default_link(0x42), 0);
        assert_eq!(default_link(0x44), 1);
        assert_eq!(default_link(0x46), 3);
        assert_eq!(default_limits(0x2E), (0x06F4, 0x2080));
        assert_eq!(default_limits(0x29), (0xCCCD, 0x3333));
        assert_eq!(default_limits(0x52), (0x06F4, 0x2080));
    }
}
