//! Cabinet layout of a control station: `DataNN/cfg/CfgPos.cfg` (encrypted container, plain
//! payload below).
//!
//! **Status:** the layout was compared against the sample files and matches them byte for byte
//! on a parse → serialize round trip. The *edits* ([`CfgPos::add_module`],
//! [`CfgPos::remove_slot`]) are not yet verified against a vendor save.
//!
//! ```text
//! +0x00  "CAB4"                 +0x04 u16 station index   +0x07 u64 project ID
//! +0x10  u16 position count     +0x12 u16 cabinet count   (rest of the 0x40 header: zero)
//! +0x40  position entries, 8 bytes each, ascending by position:
//!          u16 position, u16 0, u8 slot (0xFF = none), u8 0, u8 flag, u8 0
//! ...    cabinet records, 0x50 bytes each (first byte = cabinet id), opaque here
//! ```
//!
//! A module placement is one position entry whose slot is the group's base slot; position
//! `0` carries a `(0xFF, 1)` marker. The vendor allows positions `0..0x23` and, when none is
//! given, picks the lowest position without an entry.

use anyhow::{bail, ensure, Result};

pub const HEADER_LEN: usize = 0x40;
pub const ENTRY_LEN: usize = 8;
pub const CABINET_LEN: usize = 0x50;
/// Positions `>= 0x24` are rejected by the vendor tool.
pub const POSITION_LIMIT: u16 = 0x24;
const MAGIC: &[u8; 4] = b"CAB4";
const POSITION_COUNT: usize = 0x10;
const CABINET_COUNT: usize = 0x12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CabinetPosition {
    pub position: u16,
    /// Module slot placed here; `0xFF` on the marker entry.
    pub slot: u8,
    pub flag: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CfgPos {
    header: [u8; HEADER_LEN],
    pub positions: Vec<CabinetPosition>,
    pub cabinets: Vec<[u8; CABINET_LEN]>,
}

impl CfgPos {
    /// Parse the decrypted payload.
    pub fn parse(plain: &[u8]) -> Result<Self> {
        ensure!(
            plain.len() >= HEADER_LEN,
            "CfgPos.cfg payload shorter than its header"
        );
        ensure!(&plain[..4] == MAGIC, "CfgPos.cfg does not start with CAB4");
        let count = |at: usize| usize::from(u16::from_le_bytes([plain[at], plain[at + 1]]));
        let (positions, cabinets) = (count(POSITION_COUNT), count(CABINET_COUNT));
        ensure!(
            plain.len() == HEADER_LEN + positions * ENTRY_LEN + cabinets * CABINET_LEN,
            "CfgPos.cfg length {} does not match {positions} positions and {cabinets} cabinets",
            plain.len()
        );
        let mut header = [0u8; HEADER_LEN];
        header.copy_from_slice(&plain[..HEADER_LEN]);
        let mut at = HEADER_LEN;
        let mut entries = Vec::with_capacity(positions);
        for _ in 0..positions {
            let e = &plain[at..at + ENTRY_LEN];
            if e[2] != 0 || e[3] != 0 || e[5] != 0 || e[7] != 0 {
                bail!("CfgPos.cfg position entry at {at:#x} has non-zero padding; layout not understood");
            }
            entries.push(CabinetPosition {
                position: u16::from_le_bytes([e[0], e[1]]),
                slot: e[4],
                flag: e[6],
            });
            at += ENTRY_LEN;
        }
        let mut cabinet_records = Vec::with_capacity(cabinets);
        for _ in 0..cabinets {
            let mut c = [0u8; CABINET_LEN];
            c.copy_from_slice(&plain[at..at + CABINET_LEN]);
            cabinet_records.push(c);
            at += CABINET_LEN;
        }
        Ok(Self {
            header,
            positions: entries,
            cabinets: cabinet_records,
        })
    }

    /// Serialize; the two counts are recomputed from the vectors.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            HEADER_LEN + self.positions.len() * ENTRY_LEN + self.cabinets.len() * CABINET_LEN,
        );
        let mut header = self.header;
        header[POSITION_COUNT..POSITION_COUNT + 2]
            .copy_from_slice(&(self.positions.len() as u16).to_le_bytes());
        header[CABINET_COUNT..CABINET_COUNT + 2]
            .copy_from_slice(&(self.cabinets.len() as u16).to_le_bytes());
        out.extend_from_slice(&header);
        for p in &self.positions {
            out.extend_from_slice(&p.position.to_le_bytes());
            out.extend_from_slice(&[0, 0, p.slot, 0, p.flag, 0]);
        }
        for c in &self.cabinets {
            out.extend_from_slice(c);
        }
        out
    }

    /// Station index stored at `+0x04` (zero-based, `Data01` = 0).
    pub fn station_index(&self) -> u16 {
        u16::from_le_bytes([self.header[4], self.header[5]])
    }

    /// The wire project ID at `+0x07` (little endian).
    pub fn project_id(&self) -> u64 {
        u64::from_le_bytes(self.header[7..15].try_into().expect("8 bytes"))
    }

    pub fn position_of(&self, slot: u8) -> Option<u16> {
        self.positions
            .iter()
            .find(|p| p.slot == slot && p.slot != 0xFF)
            .map(|p| p.position)
    }

    /// Lowest cabinet position without an entry.
    pub fn first_free_position(&self) -> Option<u16> {
        (0..POSITION_LIMIT).find(|pos| self.positions.iter().all(|p| p.position != *pos))
    }

    /// Add a module: insert `(position, slot)`; `position == None` picks
    /// the lowest free one. Returns the position used.
    pub fn add_module(&mut self, slot: u8, position: Option<u8>) -> Result<u16> {
        ensure!(
            self.position_of(slot).is_none(),
            "slot {slot} already has a cabinet position"
        );
        let position = match position {
            Some(p) => u16::from(p),
            None => self
                .first_free_position()
                .ok_or_else(|| anyhow::anyhow!("no free cabinet position"))?,
        };
        ensure!(
            position < POSITION_LIMIT,
            "cabinet position {position} is not below {POSITION_LIMIT}"
        );
        ensure!(
            self.positions.iter().all(|p| p.position != position),
            "cabinet position {position} is already used"
        );
        let at = self.positions.partition_point(|p| p.position < position);
        self.positions.insert(
            at,
            CabinetPosition {
                position,
                slot,
                flag: 0,
            },
        );
        Ok(position)
    }

    /// Remove a module: drop the entry whose slot is `slot`.
    pub fn remove_slot(&mut self, slot: u8) -> bool {
        let before = self.positions.len();
        self.positions.retain(|p| p.slot != slot || p.slot == 0xFF);
        self.positions.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut b = vec![0u8; HEADER_LEN];
        b[..4].copy_from_slice(b"CAB4");
        b[7..15].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        b[POSITION_COUNT] = 4;
        b[CABINET_COUNT] = 1;
        for (pos, slot, flag) in [(0u16, 0xFFu8, 1u8), (1, 0, 0), (2, 1, 0), (4, 2, 0)] {
            b.extend_from_slice(&pos.to_le_bytes());
            b.extend_from_slice(&[0, 0, slot, 0, flag, 0]);
        }
        let mut cab = [0u8; CABINET_LEN];
        cab[0] = 1;
        cab[1] = 0xFF;
        b.extend_from_slice(&cab);
        b
    }

    #[test]
    fn round_trip_is_the_identity() {
        let bytes = sample();
        let pos = CfgPos::parse(&bytes).unwrap();
        assert_eq!(pos.to_bytes(), bytes);
        assert_eq!(pos.project_id(), 0x1122_3344_5566_7788);
        assert_eq!(pos.position_of(2), Some(4));
        assert_eq!(pos.position_of(0xFF), None);
    }

    #[test]
    fn adds_in_position_order_and_picks_the_lowest_free_position() {
        let mut pos = CfgPos::parse(&sample()).unwrap();
        assert_eq!(pos.first_free_position(), Some(3));
        assert_eq!(pos.add_module(3, None).unwrap(), 3);
        assert_eq!(pos.add_module(4, Some(10)).unwrap(), 10);
        assert_eq!(
            pos.positions.iter().map(|p| p.position).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4, 10]
        );
        let bytes = pos.to_bytes();
        assert_eq!(CfgPos::parse(&bytes).unwrap().to_bytes(), bytes);
        assert_eq!(CfgPos::parse(&bytes).unwrap().positions, pos.positions);
        assert_eq!(bytes[POSITION_COUNT], 6);
        // duplicates and out-of-range positions are refused
        assert!(pos.add_module(5, Some(10)).is_err());
        assert!(pos.add_module(5, Some(40)).is_err());
        assert!(pos.add_module(3, Some(11)).is_err());
    }

    #[test]
    fn remove_drops_only_the_module_entry() {
        let mut pos = CfgPos::parse(&sample()).unwrap();
        assert!(pos.remove_slot(1));
        assert!(!pos.remove_slot(1));
        assert!(
            !pos.remove_slot(0xFF),
            "the position-0 marker is not a module"
        );
        assert_eq!(pos.positions.len(), 3);
    }

    #[test]
    fn rejects_foreign_or_inconsistent_files() {
        let mut bytes = sample();
        bytes[0] = b'X';
        assert!(CfgPos::parse(&bytes).is_err());
        let mut bytes = sample();
        bytes.pop();
        assert!(CfgPos::parse(&bytes).is_err());
        let mut bytes = sample();
        bytes[HEADER_LEN + 2] = 1;
        assert!(CfgPos::parse(&bytes).is_err());
    }
}
