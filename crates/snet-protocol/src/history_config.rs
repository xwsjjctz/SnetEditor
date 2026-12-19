//! Offline editing of the operator-station history configuration: `DataNN/His/hdb.cfg`
//! (record points, groups, record types), `Cfg/dl.db` (trend display limits) and
//! `DataNN/His/Statistics.db` (points allowed to use the average query).
//!
//! The reader side lives in [`crate::history`]; this module keeps a **lossless image** of each
//! file (unused slots, spare bytes and the vendor version counter are preserved) so an
//! unchanged file serialises back byte for byte, and mutates that image the way the vendor's
//! configuration tools do (record types, display limits, statistics points). The writers
//! never touch a file in place: [`edit_hdb_cfg_copy`] and
//! friends write into a new directory only.
//!
//! **Not verified against a vendor save.** Two existing `hdb.cfg` files
//! round-tripped exactly. This checks preservation of unmodified files only.
//! The origin of the edit rules needs review and every operation still needs
//! an independent reference save. Results carry [`NOT_VERIFIED`] in their warnings.
//!
//! `hdb.cfg` plaintext layout (version 2, sparse):
//!
//! ```text
//! 0x000 0x48C header: +0 u32 version counter (module 4 counter, +1 per edit),
//!                     +4 u32 point count, +8 i32 day files to keep (<= 0 unlimited),
//!                     +0x14 char[0x104] save path, +0x118 u8 version (2), +0x11C u64 project ID
//! 0x48C 255 x 12  record types: +0 in use, +1 groups attached, +4 u32 seconds, +8 u32 points
//! 0x1080 255 x 24 groups: +0 in use, +1 record type, +4 u32 points, +8 char[16] name (GBK)
//! 0x2868 N x 12   points: u16 station, u16 packed index, u8 record type, u8 group,
//!                         u8 QS follow, u8 0, f32 precision (dead band)
//! ```

use crate::history::{
    DisplayLimit, HdbCfgLayout, HdbConfig, CFG_DENSE_BLOCK, CFG_DENSE_FULL_LEN,
    CFG_DENSE_LEGACY_LEN, CFG_DENSE_RECORD, CFG_GROUPS, CFG_GROUP_LEN, CFG_HEADER, CFG_PERIODS,
    CFG_PERIOD_LEN, CFG_POINTS_AT, CFG_POINT_LEN,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use encoding_rs::GBK;
use std::path::{Path, PathBuf};

/// Warning attached to every edit outcome.
pub const NOT_VERIFIED: &str = "not yet verified against a file saved by the vendor history tool; \
    compare with a vendor save before using the result in a live project";

/// Station slots the vendor history tool knows (`Data00..Data62`; `Data63` is the operator
/// station that keeps the history).
const STATIONS: u16 = 63;
/// Longest group name in bytes (the vendor name check; the record field is 16 bytes).
const GROUP_NAME_MAX: usize = 15;
/// Largest record-type period in seconds (values above 0x278CFF are rejected).
const PERIOD_MAX_SECONDS: u32 = 0x278CFF;
/// The ten periods the "add record type" dialog offers.
const DIALOG_PERIODS: [u32; 10] = [1, 2, 5, 10, 30, 60, 300, 600, 1800, 3600];
const HEADER_COUNT_AT: usize = 4;
const HEADER_KEEP_AT: usize = 8;
const HEADER_PATH_AT: usize = 0x14;
const HEADER_PATH_LEN: usize = 0x104;
const HEADER_VERSION_AT: usize = 0x118;
const HEADER_PROJECT_AT: usize = 0x11C;

/// Result of one edit: whether anything changed, the slot it allocated (record type / group
/// index) and warnings for the operator.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HdbEditOutcome {
    pub changed: bool,
    pub index: Option<u8>,
    pub warnings: Vec<String>,
}

impl HdbEditOutcome {
    fn new() -> Self {
        Self {
            changed: false,
            index: None,
            warnings: vec![NOT_VERIFIED.to_owned()],
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct PointRec {
    station: u16,
    packed: u16,
    period: u8,
    group: u8,
    qs: u8,
    spare: u8,
    precision: u32,
}

impl PointRec {
    fn key(&self) -> (u16, u16) {
        (self.station, self.packed)
    }
}

/// A recorded point as the editor sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct HdbPointRecord {
    pub station: u16,
    pub packed_index: u16,
    pub period: u8,
    pub group: u8,
    pub qs_follow: bool,
    pub precision: f32,
}

impl From<&PointRec> for HdbPointRecord {
    fn from(p: &PointRec) -> Self {
        Self {
            station: p.station,
            packed_index: p.packed,
            period: p.period,
            group: p.group,
            qs_follow: p.qs != 0,
            precision: f32::from_bits(p.precision),
        }
    }
}

/// Editable lossless image of `hdb.cfg`.
#[derive(Clone, Debug)]
pub struct HdbCfgImage {
    header: Vec<u8>,
    periods: Vec<[u8; CFG_PERIOD_LEN]>,
    groups: Vec<[u8; CFG_GROUP_LEN]>,
    points: Vec<PointRec>,
    /// Raw dense point tables of a version < 2 file, kept until the first edit.
    dense: Option<(HdbCfgLayout, Vec<u8>)>,
}

impl HdbCfgImage {
    /// Parse the decrypted `hdb.cfg` (all layouts [`HdbConfig::parse`] reads).
    pub fn parse(plain: &[u8]) -> Result<Self> {
        let cfg = HdbConfig::parse(plain)?; // validates sizes and version
        let header = plain[..CFG_HEADER].to_vec();
        let mut periods = Vec::with_capacity(CFG_PERIODS);
        for i in 0..CFG_PERIODS {
            periods.push(
                plain[CFG_HEADER + i * CFG_PERIOD_LEN..][..CFG_PERIOD_LEN]
                    .try_into()
                    .expect("slot"),
            );
        }
        let groups_at = CFG_HEADER + CFG_PERIODS * CFG_PERIOD_LEN;
        let mut groups = Vec::with_capacity(CFG_GROUPS);
        for i in 0..CFG_GROUPS {
            groups.push(
                plain[groups_at + i * CFG_GROUP_LEN..][..CFG_GROUP_LEN]
                    .try_into()
                    .expect("slot"),
            );
        }
        let (points, dense) = match cfg.layout {
            HdbCfgLayout::Sparse => {
                let points = plain[CFG_POINTS_AT..]
                    .chunks_exact(CFG_POINT_LEN)
                    .map(|r| PointRec {
                        station: u16::from_le_bytes([r[0], r[1]]),
                        packed: u16::from_le_bytes([r[2], r[3]]),
                        period: r[4],
                        group: r[5],
                        qs: r[6],
                        spare: r[7],
                        precision: u32::from_le_bytes([r[8], r[9], r[10], r[11]]),
                    })
                    .collect();
                (points, None)
            }
            layout => (
                dense_points(layout, &plain[CFG_POINTS_AT..]),
                Some((layout, plain[CFG_POINTS_AT..].to_vec())),
            ),
        };
        Ok(Self {
            header,
            periods,
            groups,
            points,
            dense,
        })
    }

    /// The plaintext file. An untouched version < 2 file comes back as it was read.
    pub fn to_plaintext(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        for p in &self.periods {
            out.extend_from_slice(p);
        }
        for g in &self.groups {
            out.extend_from_slice(g);
        }
        if let Some((_, tables)) = &self.dense {
            out.extend_from_slice(tables);
            return out;
        }
        out[HEADER_COUNT_AT..HEADER_COUNT_AT + 4]
            .copy_from_slice(&(self.points.len() as u32).to_le_bytes());
        out[HEADER_VERSION_AT] = 2;
        for p in &self.points {
            out.extend_from_slice(&p.station.to_le_bytes());
            out.extend_from_slice(&p.packed.to_le_bytes());
            out.extend_from_slice(&[p.period, p.group, p.qs, p.spare]);
            out.extend_from_slice(&p.precision.to_le_bytes());
        }
        out
    }

    /// Read-only view through the reader's types (`HdbConfig::parse` of the current image).
    pub fn config(&self) -> Result<HdbConfig> {
        HdbConfig::parse(&self.to_plaintext())
    }

    pub fn layout(&self) -> HdbCfgLayout {
        self.dense.as_ref().map_or(HdbCfgLayout::Sparse, |d| d.0)
    }

    /// Header word 0: the module-4 version counter the vendor tool increments on every edit.
    pub fn version_counter(&self) -> u32 {
        u32::from_le_bytes(self.header[0..4].try_into().expect("4"))
    }

    pub fn project_id(&self) -> u64 {
        u64::from_le_bytes(
            self.header[HEADER_PROJECT_AT..HEADER_PROJECT_AT + 8]
                .try_into()
                .expect("8"),
        )
    }

    pub fn point_count(&self) -> usize {
        self.points.len()
    }

    pub fn points(&self) -> Vec<HdbPointRecord> {
        self.points.iter().map(HdbPointRecord::from).collect()
    }

    pub fn find_point(&self, station: u16, packed: u16) -> Option<HdbPointRecord> {
        self.points
            .iter()
            .find(|p| p.key() == (station, packed))
            .map(HdbPointRecord::from)
    }

    fn renew(&mut self, times: u32) {
        let next = self.version_counter().wrapping_add(times);
        self.header[0..4].copy_from_slice(&next.to_le_bytes());
    }

    /// First mutation of a version < 2 file: the vendor tool loads the dense tables and
    /// saves them back as version 2, sparse.
    fn ensure_sparse(&mut self, out: &mut HdbEditOutcome) {
        if self.dense.take().is_some() {
            self.header[HEADER_VERSION_AT] = 2;
            out.warnings.push(
                "old dense hdb.cfg (version < 2): saved as version 2, as the vendor tool does"
                    .to_owned(),
            );
        }
    }

    fn period_exists(&self, index: u8) -> bool {
        index != 0xFF && !matches!(self.periods[index as usize][0], 0 | 0xFF)
    }

    fn group_exists(&self, index: u8) -> bool {
        index != 0xFF && self.groups[index as usize][0] != 0
    }

    fn sort_key_insert(&mut self, rec: PointRec) {
        let sorted = self.points.windows(2).all(|w| w[0].key() <= w[1].key());
        if sorted {
            let at = self.points.partition_point(|p| p.key() < rec.key());
            self.points.insert(at, rec);
        } else {
            self.points.push(rec);
        }
    }

    /// Counters never go below zero here, where the vendor
    /// would wrap; a counter that was already inconsistent is reported.
    fn bump_period_points(&mut self, period: u8, delta: i32, out: &mut HdbEditOutcome) {
        if period == 0xFF || self.periods[period as usize][0] == 0 {
            return;
        }
        bump(
            &mut self.periods[period as usize][8..12],
            delta,
            "record type points",
            out,
        );
    }

    fn bump_period_groups(&mut self, period: u8, delta: i32, out: &mut HdbEditOutcome) {
        if period == 0xFF || self.periods[period as usize][0] == 0 {
            return;
        }
        let slot = &mut self.periods[period as usize][1];
        match slot.checked_add_signed(delta as i8) {
            Some(v) => *slot = v,
            None => out
                .warnings
                .push("record type group counter would underflow; left at 0".to_owned()),
        }
    }

    fn bump_group_points(&mut self, group: u8, delta: i32, out: &mut HdbEditOutcome) {
        if group == 0xFF || self.groups[group as usize][0] == 0 {
            return;
        }
        bump(
            &mut self.groups[group as usize][4..8],
            delta,
            "group points",
            out,
        );
    }

    // -------------------------------------------------------------------------------------
    // Record types (periods): add / delete a record type
    // -------------------------------------------------------------------------------------

    /// Add a record type of `seconds`: the first slot not in use gets
    /// `[1, 0, 0, 0, seconds, 0]`. 0 is the "precision" record type that every file starts with.
    pub fn add_period(&mut self, seconds: u32) -> Result<HdbEditOutcome> {
        ensure!(
            seconds <= PERIOD_MAX_SECONDS,
            "record type period {seconds} s is above the vendor limit of {PERIOD_MAX_SECONDS} s (30 days)"
        );
        ensure!(
            !self
                .periods
                .iter()
                .any(|p| p[0] != 0 && u32::from_le_bytes(p[4..8].try_into().expect("4")) == seconds),
            "record type {seconds} s already exists"
        );
        let slot = self
            .periods
            .iter()
            .position(|p| p[0] != 1)
            .context("all 255 record type slots are in use")?;
        let mut out = HdbEditOutcome::new();
        self.ensure_sparse(&mut out);
        let p = &mut self.periods[slot];
        p[8..12].copy_from_slice(&[0; 4]);
        p[4..8].copy_from_slice(&seconds.to_le_bytes());
        p[1] = 0;
        p[0] = 1;
        self.renew(1);
        if !DIALOG_PERIODS.contains(&seconds) {
            out.warnings.push(format!(
                "{seconds} s is not one of the periods the vendor dialog offers ({DIALOG_PERIODS:?}); \
                 the vendor API accepts it, the dialog does not"
            ));
        }
        out.changed = true;
        out.index = Some(slot as u8);
        Ok(out)
    }

    /// Delete a record type: every point recorded under it and every group
    /// attached to it goes first, then the slot is cleared (seconds = 0xFFFFFFFF).
    pub fn delete_period(&mut self, index: u8) -> Result<HdbEditOutcome> {
        ensure!(
            self.period_exists(index),
            "record type {index} is not in use"
        );
        let mut out = HdbEditOutcome::new();
        self.ensure_sparse(&mut out);
        let mut renews = 1u32; // one version-counter bump at the start
        let removed: Vec<PointRec> = {
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.points)
                .into_iter()
                .partition(|p| p.period == index);
            self.points = kept;
            gone
        };
        for p in &removed {
            // per point: group, record type and total counters, one renew each
            self.bump_group_points(p.group, -1, &mut out);
            self.bump_period_points(p.period, -1, &mut out);
            renews += 1;
        }
        for g in 0..CFG_GROUPS {
            if self.groups[g][0] != 0 && self.groups[g][1] == index {
                let s = &mut self.groups[g];
                s[0] = 0; // in use
                s[1] = 0; // record type (this path writes 0, the group-delete path 0xFF)
                s[4..24].fill(0); // points and name
                self.bump_period_groups(index, -1, &mut out);
            }
        }
        let points_left =
            i32::from_le_bytes(self.periods[index as usize][8..12].try_into().expect("4"));
        if points_left < 1 {
            let p = &mut self.periods[index as usize];
            p[0] = 0;
            p[1] = 0;
            p[8..12].copy_from_slice(&[0; 4]);
            p[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        } else {
            out.warnings.push(format!(
                "record type {index} still counts {points_left} points after the cascade \
                 (inconsistent counters); the vendor tool keeps the slot, so does this"
            ));
        }
        self.renew(renews);
        if !removed.is_empty() {
            out.warnings.push(format!(
                "{} recorded point(s) removed with the record type",
                removed.len()
            ));
        }
        out.changed = true;
        Ok(out)
    }

    // -------------------------------------------------------------------------------------
    // Groups: add / edit individual groups or delete one
    // -------------------------------------------------------------------------------------

    fn encode_group_name(name: &str) -> Result<[u8; 16]> {
        ensure!(!name.is_empty(), "group name is empty");
        let (bytes, _, bad) = GBK.encode(name);
        ensure!(!bad, "group name {name:?} has characters outside GBK");
        ensure!(
            bytes.len() <= GROUP_NAME_MAX && !bytes.contains(&0),
            "group name {name:?} is longer than {GROUP_NAME_MAX} bytes in GBK (or has a NUL)"
        );
        let mut out = [0u8; 16];
        out[..bytes.len()].copy_from_slice(&bytes);
        Ok(out)
    }

    fn group_name_taken(&self, name: &[u8; 16], except: Option<usize>) -> bool {
        self.groups
            .iter()
            .enumerate()
            .any(|(i, g)| g[0] != 0 && Some(i) != except && c_prefix(&g[8..24]) == c_prefix(name))
    }

    /// Add a group under a record type (index 0xFF): first free slot,
    /// name unique among groups, at most 15 GBK bytes.
    pub fn add_group(&mut self, name: &str, period: u8) -> Result<HdbEditOutcome> {
        let encoded = Self::encode_group_name(name)?;
        ensure!(
            self.period_exists(period),
            "record type {period} is not in use"
        );
        ensure!(
            !self.group_name_taken(&encoded, None),
            "a group named {name:?} already exists"
        );
        let slot = self
            .groups
            .iter()
            .position(|g| g[0] != 1)
            .context("all 255 group slots are in use")?;
        let mut out = HdbEditOutcome::new();
        self.ensure_sparse(&mut out);
        let g = &mut self.groups[slot];
        g[2..8].fill(0);
        g[8..24].copy_from_slice(&encoded);
        g[1] = period;
        g[0] = 1;
        self.bump_period_groups(period, 1, &mut out);
        self.renew(1);
        out.warnings.push(
            "the vendor name check may refuse more characters than checked here"
                .to_owned(),
        );
        out.changed = true;
        out.index = Some(slot as u8);
        Ok(out)
    }

    /// Rename a group; the record type cannot change.
    pub fn rename_group(&mut self, index: u8, name: &str) -> Result<HdbEditOutcome> {
        ensure!(self.group_exists(index), "group {index} is not in use");
        let encoded = Self::encode_group_name(name)?;
        let mut out = HdbEditOutcome::new();
        if c_prefix(&self.groups[index as usize][8..24]) == c_prefix(&encoded) {
            return Ok(out); // vendor: unchanged name is a no-op
        }
        ensure!(
            !self.group_name_taken(&encoded, Some(index as usize)),
            "a group named {name:?} already exists"
        );
        self.ensure_sparse(&mut out);
        let g = &mut self.groups[index as usize];
        g[8..24].copy_from_slice(&encoded);
        g[0] = 1;
        self.renew(1);
        out.changed = true;
        out.index = Some(index);
        Ok(out)
    }

    /// Delete a group: its points stop being recorded (their records are
    /// cleared), the slot becomes `[0, 0xFF, 0 ..]`.
    pub fn delete_group(&mut self, index: u8) -> Result<HdbEditOutcome> {
        ensure!(self.group_exists(index), "group {index} is not in use");
        let mut out = HdbEditOutcome::new();
        self.ensure_sparse(&mut out);
        let period = self.groups[index as usize][1];
        let removed: Vec<PointRec> = {
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.points)
                .into_iter()
                .partition(|p| p.group == index);
            self.points = kept;
            gone
        };
        for p in &removed {
            self.bump_period_points(p.period, -1, &mut out);
        }
        let g = &mut self.groups[index as usize];
        g[0] = 0;
        g[1] = 0xFF;
        g[2..24].fill(0);
        self.bump_period_groups(period, -1, &mut out);
        self.renew(1);
        if index < 2 {
            out.warnings.push(format!(
                "group {index} is one of the two default groups (保留组); \
                 whether the vendor UI lets you delete it was not checked"
            ));
        }
        if !removed.is_empty() {
            out.warnings.push(format!(
                "{} recorded point(s) removed with the group",
                removed.len()
            ));
        }
        out.changed = true;
        Ok(out)
    }

    // -------------------------------------------------------------------------------------
    // Points: add / delete / edit points, QS follow and precision
    // -------------------------------------------------------------------------------------

    fn check_point_key(station: u16, packed: u16) -> Result<()> {
        ensure!(
            station < STATIONS,
            "station {station} is outside 0..{STATIONS} (hdb.cfg has 63 station tables)"
        );
        let _ = packed;
        Ok(())
    }

    /// Add a point to history recording in `group`: record type = the group's,
    /// defaults of the "add" path are QS follow on and precision 0.
    pub fn add_point(
        &mut self,
        station: u16,
        packed: u16,
        group: u8,
        qs_follow: bool,
        precision: f32,
    ) -> Result<HdbEditOutcome> {
        Self::check_point_key(station, packed)?;
        ensure!(
            precision.is_finite() && precision >= 0.0,
            "precision must be a finite number >= 0 (got {precision})"
        );
        ensure!(self.group_exists(group), "group {group} is not in use");
        let period = self.groups[group as usize][1];
        ensure!(
            self.period_exists(period),
            "group {group} points at record type {period}, which is not in use"
        );
        ensure!(
            self.find_point(station, packed).is_none(),
            "point {station}/{packed:#06x} is already recorded"
        );
        let mut out = HdbEditOutcome::new();
        self.ensure_sparse(&mut out);
        self.sort_key_insert(PointRec {
            station,
            packed,
            period,
            group,
            qs: u8::from(qs_follow),
            spare: 0,
            precision: precision.to_bits(),
        });
        self.bump_group_points(group, 1, &mut out);
        self.bump_period_points(period, 1, &mut out);
        self.renew(1);
        out.warnings.push(
            "the vendor tool also checks the dongle licence for the number of history points \
             and that the point exists in the station's point table; neither is checked here"
                .to_owned(),
        );
        if precision != 0.0 {
            out.warnings.push(
                "a precision (dead band) only applies to analog points; the point type is not \
                 checked here"
                    .to_owned(),
            );
        }
        out.changed = true;
        Ok(out)
    }

    /// Remove a point from history recording; not recorded is a no-op.
    pub fn remove_point(&mut self, station: u16, packed: u16) -> Result<HdbEditOutcome> {
        Self::check_point_key(station, packed)?;
        let mut out = HdbEditOutcome::new();
        let Some(at) = self
            .points
            .iter()
            .position(|p| p.key() == (station, packed))
        else {
            return Ok(out);
        };
        self.ensure_sparse(&mut out);
        let rec = self.points.remove(at);
        self.bump_group_points(rec.group, -1, &mut out);
        self.bump_period_points(rec.period, -1, &mut out);
        self.renew(1);
        out.changed = true;
        Ok(out)
    }

    fn point_at(&self, station: u16, packed: u16) -> Result<usize> {
        Self::check_point_key(station, packed)?;
        self.points
            .iter()
            .position(|p| p.key() == (station, packed))
            .ok_or_else(|| anyhow!("point {station}/{packed:#06x} is not recorded"))
    }

    /// Move a point to another group (and with it, record type).
    pub fn set_point_group(
        &mut self,
        station: u16,
        packed: u16,
        group: u8,
    ) -> Result<HdbEditOutcome> {
        let at = self.point_at(station, packed)?;
        ensure!(self.group_exists(group), "group {group} is not in use");
        let period = self.groups[group as usize][1];
        ensure!(
            self.period_exists(period),
            "group {group} points at record type {period}, which is not in use"
        );
        let mut out = HdbEditOutcome::new();
        let (old_group, old_period) = (self.points[at].group, self.points[at].period);
        if old_group == group {
            return Ok(out);
        }
        ensure!(
            self.group_exists(old_group),
            "the point's current group {old_group} is not in use (the vendor tool refuses too)"
        );
        self.ensure_sparse(&mut out);
        self.bump_group_points(old_group, -1, &mut out);
        self.bump_group_points(group, 1, &mut out);
        if old_period != period {
            self.bump_period_points(old_period, -1, &mut out);
            self.bump_period_points(period, 1, &mut out);
            self.points[at].period = period;
        }
        self.points[at].group = group;
        self.renew(1);
        out.changed = true;
        Ok(out)
    }

    /// Switch "质量戳跟随" (QS follow) of a recorded point.
    pub fn set_point_qs_follow(
        &mut self,
        station: u16,
        packed: u16,
        on: bool,
    ) -> Result<HdbEditOutcome> {
        let at = self.point_at(station, packed)?;
        let mut out = HdbEditOutcome::new();
        if self.points[at].qs == u8::from(on) {
            return Ok(out);
        }
        self.ensure_sparse(&mut out);
        self.points[at].qs = u8::from(on);
        self.renew(1);
        out.changed = true;
        Ok(out)
    }

    /// Set the recording precision / dead band of a recorded point;
    /// 0 = record on change only.
    pub fn set_point_precision(
        &mut self,
        station: u16,
        packed: u16,
        precision: f32,
    ) -> Result<HdbEditOutcome> {
        ensure!(
            precision.is_finite() && precision >= 0.0,
            "precision must be a finite number >= 0 (got {precision})"
        );
        let at = self.point_at(station, packed)?;
        let mut out = HdbEditOutcome::new();
        if self.points[at].precision == precision.to_bits() {
            return Ok(out);
        }
        self.ensure_sparse(&mut out);
        self.points[at].precision = precision.to_bits();
        self.renew(1);
        if precision != 0.0 {
            out.warnings.push(
                "a precision (dead band) only applies to analog points; the point type is not \
                 checked here"
                    .to_owned(),
            );
        }
        out.changed = true;
        Ok(out)
    }

    // -------------------------------------------------------------------------------------
    // Base configuration: save path, day files to keep
    // -------------------------------------------------------------------------------------

    pub fn file_keep(&self) -> Option<u32> {
        let keep = i32::from_le_bytes(
            self.header[HEADER_KEEP_AT..HEADER_KEEP_AT + 4]
                .try_into()
                .expect("4"),
        );
        (keep > 0).then_some(keep as u32)
    }

    /// Day files to keep (the writer deletes older ones when it is > 0);
    /// `None` = unlimited, written as -1 like the base-configuration dialog does.
    pub fn set_file_keep(&mut self, keep: Option<u32>) -> Result<HdbEditOutcome> {
        let raw = match keep {
            None => -1i32,
            Some(0) => bail!("keep 0 files would mean unlimited; pass None for that"),
            Some(n) => i32::try_from(n).context("file keep count is too large")?,
        };
        let mut out = HdbEditOutcome::new();
        let current = i32::from_le_bytes(
            self.header[HEADER_KEEP_AT..HEADER_KEEP_AT + 4]
                .try_into()
                .expect("4"),
        );
        if current == raw || (keep.is_none() && current <= 0) {
            return Ok(out);
        }
        self.ensure_sparse(&mut out);
        self.header[HEADER_KEEP_AT..HEADER_KEEP_AT + 4].copy_from_slice(&raw.to_le_bytes());
        self.renew(1);
        out.warnings.push(
            "the 1.07a base-configuration dialog only edits the save path and writes -1 here; \
             a count > 0 comes from nothing the vendor tools expose, so check \
             that the vendor tool and the history service keep it (the writer reads it)"
                .to_owned(),
        );
        out.changed = true;
        Ok(out)
    }

    pub fn save_path(&self) -> String {
        let field = &self.header[HEADER_PATH_AT..HEADER_PATH_AT + HEADER_PATH_LEN];
        let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
        GBK.decode(&field[..end]).0.into_owned()
    }

    /// Custom directory for the day files (empty = `DataNN/hdata`).
    pub fn set_save_path(&mut self, path: &str) -> Result<HdbEditOutcome> {
        let (bytes, _, bad) = GBK.encode(path);
        ensure!(!bad, "save path has characters outside GBK");
        ensure!(
            bytes.len() < HEADER_PATH_LEN,
            "save path is longer than 259 bytes"
        );
        let mut out = HdbEditOutcome::new();
        let field = &mut self.header[HEADER_PATH_AT..HEADER_PATH_AT + HEADER_PATH_LEN];
        if c_prefix(field) == &bytes[..] {
            return Ok(out);
        }
        field.fill(0);
        field[..bytes.len()].copy_from_slice(&bytes);
        self.ensure_sparse(&mut out);
        self.renew(1);
        out.changed = true;
        Ok(out)
    }

    /// Check counters against the records: group points, record type points and groups.
    pub fn counter_problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let mut per_group = [0u32; CFG_GROUPS];
        let mut per_period = [0u32; CFG_PERIODS];
        for p in &self.points {
            if (p.group as usize) < CFG_GROUPS {
                per_group[p.group as usize] += 1;
            }
            if (p.period as usize) < CFG_PERIODS {
                per_period[p.period as usize] += 1;
            }
            if !self.group_exists(p.group) {
                problems.push(format!(
                    "point {}/{:#06x} uses unused group {}",
                    p.station, p.packed, p.group
                ));
            } else if self.groups[p.group as usize][1] != p.period {
                problems.push(format!(
                    "point {}/{:#06x}: record type {} differs from group {}'s {}",
                    p.station, p.packed, p.period, p.group, self.groups[p.group as usize][1]
                ));
            }
        }
        for (i, g) in self.groups.iter().enumerate() {
            if g[0] != 0 {
                let counted = u32::from_le_bytes(g[4..8].try_into().expect("4"));
                if counted != per_group[i] {
                    problems.push(format!(
                        "group {i}: counter {counted}, {} records",
                        per_group[i]
                    ));
                }
            }
        }
        for (i, p) in self.periods.iter().enumerate() {
            if !matches!(p[0], 0 | 0xFF) {
                let counted = u32::from_le_bytes(p[8..12].try_into().expect("4"));
                if counted != per_period[i] {
                    problems.push(format!(
                        "record type {i}: counter {counted}, {} records",
                        per_period[i]
                    ));
                }
                let groups = self
                    .groups
                    .iter()
                    .filter(|g| g[0] != 0 && g[1] as usize == i)
                    .count();
                if groups != p[1] as usize {
                    problems.push(format!(
                        "record type {i}: group counter {}, {groups} groups",
                        p[1]
                    ));
                }
            }
        }
        problems
    }
}

fn bump(field: &mut [u8], delta: i32, what: &str, out: &mut HdbEditOutcome) {
    let v = i32::from_le_bytes(field.try_into().expect("4"));
    match v.checked_add(delta).filter(|n| *n >= 0) {
        Some(n) => field.copy_from_slice(&n.to_le_bytes()),
        None => out
            .warnings
            .push(format!("{what} counter would go below 0; left unchanged")),
    }
}

fn c_prefix(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len())]
}

/// Points of the dense tables in (station, packed) order (what a version 2 save would write).
fn dense_points(layout: HdbCfgLayout, tables: &[u8]) -> Vec<PointRec> {
    debug_assert!(matches!(
        layout,
        HdbCfgLayout::DenseLegacy | HdbCfgLayout::DenseFull
    ));
    debug_assert_eq!(
        tables.len() + CFG_POINTS_AT,
        if layout == HdbCfgLayout::DenseFull {
            CFG_DENSE_FULL_LEN
        } else {
            CFG_DENSE_LEGACY_LEN
        }
    );
    let mut points = Vec::new();
    for (block, table) in tables.chunks_exact(CFG_DENSE_BLOCK).enumerate() {
        let (station, nibble) = match layout {
            HdbCfgLayout::DenseFull => (block / 16, block % 16),
            _ if block < 62 => (block, 0),
            _ => (62, block - 62),
        };
        for (index, r) in table.chunks_exact(CFG_DENSE_RECORD).enumerate() {
            if r[0] != 0 {
                points.push(PointRec {
                    station: station as u16,
                    packed: ((nibble << 12) | index) as u16,
                    period: r[1],
                    group: r[2],
                    qs: r[3],
                    spare: 0,
                    precision: u32::from_le_bytes([r[4], r[5], r[6], r[7]]),
                });
            }
        }
    }
    points
}

// ---------------------------------------------------------------------------------------
// Operations as data (for batch use) and containers
// ---------------------------------------------------------------------------------------

/// One edit of `hdb.cfg`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum HdbOp {
    AddPeriod {
        seconds: u32,
    },
    DeletePeriod {
        index: u8,
    },
    AddGroup {
        name: String,
        period: u8,
    },
    RenameGroup {
        index: u8,
        name: String,
    },
    DeleteGroup {
        index: u8,
    },
    AddPoint {
        station: u16,
        packed: u16,
        group: u8,
        qs_follow: bool,
        precision: f32,
    },
    RemovePoint {
        station: u16,
        packed: u16,
    },
    SetPointGroup {
        station: u16,
        packed: u16,
        group: u8,
    },
    SetPointQsFollow {
        station: u16,
        packed: u16,
        on: bool,
    },
    SetPointPrecision {
        station: u16,
        packed: u16,
        precision: f32,
    },
    SetFileKeep {
        keep: Option<u32>,
    },
    SetSavePath {
        path: String,
    },
}

impl HdbCfgImage {
    pub fn apply(&mut self, op: &HdbOp) -> Result<HdbEditOutcome> {
        match op {
            HdbOp::AddPeriod { seconds } => self.add_period(*seconds),
            HdbOp::DeletePeriod { index } => self.delete_period(*index),
            HdbOp::AddGroup { name, period } => self.add_group(name, *period),
            HdbOp::RenameGroup { index, name } => self.rename_group(*index, name),
            HdbOp::DeleteGroup { index } => self.delete_group(*index),
            HdbOp::AddPoint {
                station,
                packed,
                group,
                qs_follow,
                precision,
            } => self.add_point(*station, *packed, *group, *qs_follow, *precision),
            HdbOp::RemovePoint { station, packed } => self.remove_point(*station, *packed),
            HdbOp::SetPointGroup {
                station,
                packed,
                group,
            } => self.set_point_group(*station, *packed, *group),
            HdbOp::SetPointQsFollow {
                station,
                packed,
                on,
            } => self.set_point_qs_follow(*station, *packed, *on),
            HdbOp::SetPointPrecision {
                station,
                packed,
                precision,
            } => self.set_point_precision(*station, *packed, *precision),
            HdbOp::SetFileKeep { keep } => self.set_file_keep(*keep),
            HdbOp::SetSavePath { path } => self.set_save_path(path),
        }
    }
}

fn is_container(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x43, 0x02]) || bytes.starts_with(b"CRPTUWN1")
}

/// Plaintext of a vendor file (BlackBox container, or a plain file).
fn plain_of(bytes: &[u8]) -> Result<Vec<u8>> {
    if is_container(bytes) {
        Ok(crate::blackbox::decode_project_file(bytes)?)
    } else {
        Ok(bytes.to_vec())
    }
}

/// Wrap `plain` like `template` (same container, keys and algorithms; plain stays plain).
fn wrap_like(template: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    if is_container(template) {
        Ok(crate::blackbox::reencode_project_file_resized(
            template, plain,
        )?)
    } else {
        Ok(plain.to_vec())
    }
}

impl HdbCfgImage {
    /// Parse a file as stored on disk (encrypted or plain).
    pub fn from_file_bytes(bytes: &[u8]) -> Result<Self> {
        Self::parse(&plain_of(bytes)?)
    }

    /// Serialise as `template` is stored (an unchanged image reproduces `template` exactly).
    pub fn to_file_bytes(&self, template: &[u8]) -> Result<Vec<u8>> {
        wrap_like(template, &self.to_plaintext())
    }
}

/// Check that `raw` (a stored `hdb.cfg`) survives parse -> serialise unchanged, both as
/// plaintext and as container.
pub fn check_hdb_cfg_roundtrip(raw: &[u8]) -> Result<()> {
    let plain = plain_of(raw)?;
    let image = HdbCfgImage::parse(&plain)?;
    ensure!(
        image.to_plaintext() == plain,
        "hdb.cfg plaintext differs after the round trip"
    );
    ensure!(
        image.to_file_bytes(raw)? == raw,
        "hdb.cfg container differs after the round trip"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// dl.db — trend display limits
// ---------------------------------------------------------------------------------------

const DL_HEADER: usize = 0x48;
const DL_RECORD: usize = 0x14;

/// Editable lossless image of `<project>/Cfg/dl.db`: `u32 revision, u32 count, u64 project
/// ID, u8 bound (1), 0x37 zero bytes`, then `count` x (u32 InfoID, f64, f64) in InfoID order
/// (the vendor keeps them in a `std::map`).
#[derive(Clone, Debug)]
pub struct DisplayLimitsFile {
    header: Vec<u8>,
    entries: Vec<DisplayLimit>,
    trailing: Vec<u8>,
    dirty: bool,
}

impl DisplayLimitsFile {
    pub fn parse(plain: &[u8]) -> Result<Self> {
        ensure!(plain.len() >= DL_HEADER, "dl.db header is truncated");
        let count = u32::from_le_bytes(plain[4..8].try_into().expect("4")) as usize;
        let need = DL_HEADER + count * DL_RECORD;
        ensure!(
            plain.len() >= need,
            "dl.db declares {count} records but holds {} bytes",
            plain.len() - DL_HEADER
        );
        let entries = plain[DL_HEADER..need]
            .chunks_exact(DL_RECORD)
            .map(|r| DisplayLimit {
                info_id: u32::from_le_bytes(r[..4].try_into().expect("4")),
                low: f64::from_le_bytes(r[4..12].try_into().expect("8")),
                high: f64::from_le_bytes(r[12..20].try_into().expect("8")),
            })
            .collect();
        Ok(Self {
            header: plain[..DL_HEADER].to_vec(),
            entries,
            trailing: plain[need..].to_vec(),
            dirty: false,
        })
    }

    /// An empty file bound to `project_id` (defaults: revision 0, bound flag 1).
    pub fn new(project_id: u64) -> Self {
        let mut header = vec![0u8; DL_HEADER];
        header[8..16].copy_from_slice(&project_id.to_le_bytes());
        header[0x10] = 1;
        Self {
            header,
            entries: Vec::new(),
            trailing: Vec::new(),
            dirty: false,
        }
    }

    pub fn revision(&self) -> u32 {
        u32::from_le_bytes(self.header[0..4].try_into().expect("4"))
    }

    pub fn entries(&self) -> &[DisplayLimit] {
        &self.entries
    }

    pub fn to_plaintext(&self) -> Vec<u8> {
        let mut entries = self.entries.clone();
        if self.dirty {
            entries.sort_by_key(|e| e.info_id);
        }
        let mut out = self.header.clone();
        out[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        for e in &entries {
            out.extend_from_slice(&e.info_id.to_le_bytes());
            out.extend_from_slice(&e.low.to_le_bytes());
            out.extend_from_slice(&e.high.to_le_bytes());
        }
        out.extend_from_slice(&self.trailing);
        out
    }

    fn bump_revision(&mut self) {
        let next = self.revision().wrapping_add(1);
        self.header[0..4].copy_from_slice(&next.to_le_bytes());
        self.dirty = true;
    }

    /// Add or update the manual display range of a trend
    /// pen; the revision goes up only on a change. The trend pen dialog passes the maximum
    /// first and the minimum second, so the
    /// record is `(max, min)` (the reader's `DisplayLimit::low` is the first double).
    /// The dialog deletes the entry instead ([`Self::remove_limit`]) when both are 0 (auto range).
    pub fn set_limit(&mut self, info_id: u32, max: f64, min: f64) -> Result<HdbEditOutcome> {
        ensure!(
            max.is_finite() && min.is_finite(),
            "display limits must be finite"
        );
        let mut out = HdbEditOutcome::new();
        if max == 0.0 && min == 0.0 {
            out.warnings.push(
                "the vendor pen dialog treats max = min = 0 as auto range and deletes the entry"
                    .to_owned(),
            );
        }
        match self.entries.iter_mut().find(|e| e.info_id == info_id) {
            Some(e) if e.low == max && e.high == min => return Ok(out),
            Some(e) => {
                e.low = max;
                e.high = min;
            }
            None => self.entries.push(DisplayLimit {
                info_id,
                low: max,
                high: min,
            }),
        }
        self.bump_revision();
        out.changed = true;
        Ok(out)
    }

    /// Remove a display limit; a point without an entry is a no-op.
    pub fn remove_limit(&mut self, info_id: u32) -> HdbEditOutcome {
        let mut out = HdbEditOutcome::new();
        if let Some(at) = self.entries.iter().position(|e| e.info_id == info_id) {
            self.entries.remove(at);
            self.bump_revision();
            out.changed = true;
        }
        out
    }

    pub fn from_file_bytes(bytes: &[u8]) -> Result<Self> {
        Self::parse(&plain_of(bytes)?)
    }

    /// Serialise in the container of `template`: the same file, or any other BlackBox file of
    /// the project (e.g. `hdb.cfg`) when `dl.db` does not exist yet.
    pub fn to_file_bytes(&self, template: &[u8]) -> Result<Vec<u8>> {
        wrap_like(template, &self.to_plaintext())
    }
}

pub fn check_dl_db_roundtrip(raw: &[u8]) -> Result<()> {
    let plain = plain_of(raw)?;
    let image = DisplayLimitsFile::parse(&plain)?;
    ensure!(
        image.to_plaintext() == plain,
        "dl.db plaintext differs after the round trip"
    );
    ensure!(
        image.to_file_bytes(raw)? == raw,
        "dl.db container differs after the round trip"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Statistics.db — points allowed to use the average query
// ---------------------------------------------------------------------------------------

const STAT_HEADER: usize = 0x108;
const STAT_RECORD: usize = 0x1BC;
/// Offset of the 256 option bytes inside a record (the only part the tool keeps in memory);
/// the vendor fills them with 0x01 for a new entry.
const STAT_PARAMS_AT: usize = 0x3C;
const STAT_PARAMS_LEN: usize = 0x100;

/// Editable lossless image of `<project>/Data63/His/Statistics.db` (plain file): header
/// `u32 revision, u32 count, 0x100 zero bytes`, then `count` x 0x1BC records `u32 InfoID,
/// 0x38 zero, 0x100 option bytes, 0x80 zero`, in InfoID order.
#[derive(Clone, Debug)]
pub struct StatisticsFile {
    header: Vec<u8>,
    records: Vec<(u32, Vec<u8>)>,
    trailing: Vec<u8>,
    dirty: bool,
}

impl StatisticsFile {
    pub fn parse(plain: &[u8]) -> Result<Self> {
        ensure!(
            plain.len() >= STAT_HEADER,
            "Statistics.db header is truncated"
        );
        let count = u32::from_le_bytes(plain[4..8].try_into().expect("4")) as usize;
        let need = STAT_HEADER + count * STAT_RECORD;
        ensure!(
            plain.len() >= need,
            "Statistics.db declares {count} records but holds {} bytes",
            plain.len() - STAT_HEADER
        );
        let records = plain[STAT_HEADER..need]
            .chunks_exact(STAT_RECORD)
            .map(|r| {
                (
                    u32::from_le_bytes(r[..4].try_into().expect("4")),
                    r[4..].to_vec(),
                )
            })
            .collect();
        Ok(Self {
            header: plain[..STAT_HEADER].to_vec(),
            records,
            trailing: plain[need..].to_vec(),
            dirty: false,
        })
    }

    /// An empty file (revision 0).
    pub fn new() -> Self {
        Self {
            header: vec![0u8; STAT_HEADER],
            records: Vec::new(),
            trailing: Vec::new(),
            dirty: false,
        }
    }

    pub fn revision(&self) -> u32 {
        u32::from_le_bytes(self.header[0..4].try_into().expect("4"))
    }

    pub fn info_ids(&self) -> Vec<u32> {
        self.records.iter().map(|r| r.0).collect()
    }

    pub fn to_plaintext(&self) -> Vec<u8> {
        let mut records = self.records.clone();
        if self.dirty {
            records.sort_by_key(|r| r.0);
        }
        let mut out = self.header.clone();
        out[4..8].copy_from_slice(&(records.len() as u32).to_le_bytes());
        for (id, rest) in &records {
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(rest);
        }
        out.extend_from_slice(&self.trailing);
        out
    }

    fn bump_revision(&mut self) {
        let next = self.revision().wrapping_add(1);
        self.header[0..4].copy_from_slice(&next.to_le_bytes());
        self.dirty = true;
    }

    /// Allow the average query for a point: a new entry has all 256
    /// option bytes 0x01; `options` overrides them. An existing entry keeps its options unless
    /// `options` is given.
    pub fn enable(&mut self, info_id: u32, options: Option<&[u8; 256]>) -> HdbEditOutcome {
        let mut out = HdbEditOutcome::new();
        out.warnings
            .push("the meaning of the 256 option bytes is not known (default all 0x01)".to_owned());
        let wanted = |old: Option<&Vec<u8>>| -> Vec<u8> {
            let mut rest = old.cloned().unwrap_or_else(|| {
                let mut v = vec![0u8; STAT_RECORD - 4];
                v[STAT_PARAMS_AT - 4..STAT_PARAMS_AT - 4 + STAT_PARAMS_LEN].fill(1);
                v
            });
            if let Some(o) = options {
                rest[STAT_PARAMS_AT - 4..STAT_PARAMS_AT - 4 + STAT_PARAMS_LEN].copy_from_slice(o);
            }
            rest
        };
        match self.records.iter_mut().find(|r| r.0 == info_id) {
            Some(rec) => {
                let rest = wanted(Some(&rec.1));
                if rest == rec.1 {
                    return out;
                }
                rec.1 = rest;
            }
            None => self.records.push((info_id, wanted(None))),
        }
        self.bump_revision();
        out.changed = true;
        out
    }

    /// Remove a point from the average-query list.
    pub fn disable(&mut self, info_id: u32) -> HdbEditOutcome {
        let mut out = HdbEditOutcome::new();
        if let Some(at) = self.records.iter().position(|r| r.0 == info_id) {
            self.records.remove(at);
            self.bump_revision();
            out.changed = true;
        }
        out
    }
}

impl Default for StatisticsFile {
    fn default() -> Self {
        Self::new()
    }
}

pub fn check_statistics_roundtrip(raw: &[u8]) -> Result<()> {
    let image = StatisticsFile::parse(raw)?;
    ensure!(
        image.to_plaintext() == raw,
        "Statistics.db differs after the round trip"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Writing into a new directory
// ---------------------------------------------------------------------------------------

/// What an edit run produced.
#[derive(Clone, Debug)]
pub struct HdbEditSummary {
    pub written: PathBuf,
    pub outcomes: Vec<HdbEditOutcome>,
    pub points_before: usize,
    pub points_after: usize,
    pub version_counter_before: u32,
    pub version_counter_after: u32,
    /// Counter inconsistencies of the result (empty when the counters match the records).
    pub counter_problems: Vec<String>,
}

fn dir_of(parent: &Path, name: &str) -> Option<PathBuf> {
    // The vendor tool creates `His`, older projects have `his`; Windows does not care, other
    // file systems do.
    std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name) && e.path().is_dir())
        .map(|e| e.path())
}

/// `<project>/<data>/His/hdb.cfg` with whatever case the folder has on disk.
pub fn locate_hdb_cfg(project: &Path, data: &str) -> Result<PathBuf> {
    let data_dir = dir_of(project, data)
        .with_context(|| format!("no {data} folder in {}", project.display()))?;
    let his = dir_of(&data_dir, "his")
        .with_context(|| format!("no His folder in {}", data_dir.display()))?;
    let cfg = his.join("hdb.cfg");
    ensure!(cfg.is_file(), "{} does not exist", cfg.display());
    Ok(cfg)
}

/// The output directory must be new (absent or empty) and not contain or be contained in the
/// source project.
fn check_out_dir(source: &Path, out: &Path) -> Result<()> {
    if out.exists() {
        ensure!(
            out.is_dir(),
            "{} exists and is not a directory",
            out.display()
        );
        ensure!(
            std::fs::read_dir(out)?.next().is_none(),
            "{} is not empty; write into a new directory",
            out.display()
        );
    }
    let canon = |p: &Path| -> PathBuf {
        let mut probe = p.to_path_buf();
        let mut tail = Vec::new();
        while !probe.exists() {
            match probe.file_name() {
                Some(n) => tail.push(n.to_owned()),
                None => break,
            }
            if !probe.pop() {
                break;
            }
        }
        let mut base = std::fs::canonicalize(&probe).unwrap_or(probe);
        for part in tail.into_iter().rev() {
            base.push(part);
        }
        base
    };
    let (s, o) = (canon(source), canon(out));
    ensure!(
        !o.starts_with(&s) && !s.starts_with(&o),
        "output directory {} overlaps the source project {}",
        out.display(),
        source.display()
    );
    Ok(())
}

/// Apply `ops` to `<source>/<data>/His/hdb.cfg` and write the result to
/// `<out>/<data>/His/hdb.cfg` (`out` must be a new or empty directory; nothing else is copied,
/// the source is never modified). Stops at the first failing operation without writing.
pub fn edit_hdb_cfg_copy(
    source_project: &Path,
    out_project: &Path,
    data: &str,
    ops: &[HdbOp],
) -> Result<HdbEditSummary> {
    check_out_dir(source_project, out_project)?;
    let src = locate_hdb_cfg(source_project, data)?;
    let raw = std::fs::read(&src).with_context(|| src.display().to_string())?;
    let mut image =
        HdbCfgImage::from_file_bytes(&raw).with_context(|| src.display().to_string())?;
    let (points_before, counter_before) = (image.point_count(), image.version_counter());
    let mut outcomes = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        outcomes.push(
            image
                .apply(op)
                .with_context(|| format!("operation {} ({op:?})", i + 1))?,
        );
    }
    let bytes = image.to_file_bytes(&raw)?;
    let relative = src
        .strip_prefix(source_project)
        .context("hdb.cfg is outside the project")?;
    let dest = out_project.join(relative);
    std::fs::create_dir_all(dest.parent().expect("file has a parent"))?;
    std::fs::write(&dest, bytes).with_context(|| dest.display().to_string())?;
    Ok(HdbEditSummary {
        written: dest,
        outcomes,
        points_before,
        points_after: image.point_count(),
        version_counter_before: counter_before,
        version_counter_after: image.version_counter(),
        counter_problems: image.counter_problems(),
    })
}

/// Which file of the display-limit / statistics pair an edit is about.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum DlOp {
    Set { info_id: u32, max: f64, min: f64 },
    Remove { info_id: u32 },
}

/// Apply display-limit edits to `<source>/Cfg/dl.db` (created from scratch, wrapped like
/// `hdb.cfg`, when it does not exist) and write `<out>/Cfg/dl.db`.
pub fn edit_dl_db_copy(
    source_project: &Path,
    out_project: &Path,
    data: &str,
    ops: &[DlOp],
) -> Result<HdbEditSummary> {
    check_out_dir(source_project, out_project)?;
    let cfg_path = locate_hdb_cfg(source_project, data)?;
    let cfg_raw = std::fs::read(&cfg_path)?;
    let dl_dir = dir_of(source_project, "Cfg").unwrap_or_else(|| source_project.join("Cfg"));
    let dl_path = dl_dir.join("dl.db");
    let (mut image, template, before) = if dl_path.is_file() {
        let raw = std::fs::read(&dl_path)?;
        let image = DisplayLimitsFile::from_file_bytes(&raw)?;
        let n = image.entries().len();
        (image, raw, n)
    } else {
        let id = HdbCfgImage::from_file_bytes(&cfg_raw)?.project_id();
        (DisplayLimitsFile::new(id), cfg_raw.clone(), 0)
    };
    let revision_before = image.revision();
    let mut outcomes = Vec::new();
    for op in ops {
        outcomes.push(match op {
            DlOp::Set { info_id, max, min } => image.set_limit(*info_id, *max, *min)?,
            DlOp::Remove { info_id } => image.remove_limit(*info_id),
        });
    }
    let dest = out_project.join("Cfg").join("dl.db");
    std::fs::create_dir_all(dest.parent().expect("parent"))?;
    std::fs::write(&dest, image.to_file_bytes(&template)?)?;
    Ok(HdbEditSummary {
        written: dest,
        outcomes,
        points_before: before,
        points_after: image.entries().len(),
        version_counter_before: revision_before,
        version_counter_after: image.revision(),
        counter_problems: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blackbox::WireAlgorithm;

    /// A synthetic version-2 hdb.cfg: record types 0 s and 1 s, groups 0 (type 0), 1 and 2
    /// (type 1), points spread over the groups.
    fn sample_plain() -> Vec<u8> {
        let mut plain = vec![0u8; CFG_POINTS_AT];
        plain[0..4].copy_from_slice(&856u32.to_le_bytes());
        plain[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        plain[HEADER_VERSION_AT] = 2;
        plain[HEADER_PROJECT_AT..HEADER_PROJECT_AT + 8]
            .copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        let p = |i: usize| CFG_HEADER + i * CFG_PERIOD_LEN;
        plain[p(0)..p(0) + 2].copy_from_slice(&[1, 1]);
        plain[p(1)..p(1) + 2].copy_from_slice(&[1, 2]);
        plain[p(1) + 4..p(1) + 8].copy_from_slice(&1u32.to_le_bytes());
        plain[p(1) + 8..p(1) + 12].copy_from_slice(&3u32.to_le_bytes());
        let g = |i: usize| CFG_HEADER + CFG_PERIODS * CFG_PERIOD_LEN + i * CFG_GROUP_LEN;
        for (i, period, points, name) in
            [(0usize, 0u8, 0u32, "A0"), (1, 1, 2, "A1"), (2, 1, 1, "A2")]
        {
            plain[g(i)] = 1;
            plain[g(i) + 1] = period;
            plain[g(i) + 4..g(i) + 8].copy_from_slice(&points.to_le_bytes());
            plain[g(i) + 8..g(i) + 8 + name.len()].copy_from_slice(name.as_bytes());
        }
        // an unused slot with leftovers, to prove they survive
        plain[g(7)..g(7) + 2].copy_from_slice(&[0, 0xFF]);
        let mut count = 0u32;
        for (station, packed, group, qs, precision) in [
            (0u16, 1u16, 1u8, 1u8, 0.0f32),
            (0, 2, 1, 1, 0.5),
            (0, 0x1003, 2, 0, 0.0),
        ] {
            plain.extend_from_slice(&station.to_le_bytes());
            plain.extend_from_slice(&packed.to_le_bytes());
            plain.extend_from_slice(&[1, group, qs, 0]);
            plain.extend_from_slice(&precision.to_le_bytes());
            count += 1;
        }
        plain[4..8].copy_from_slice(&count.to_le_bytes());
        plain
    }

    fn image() -> HdbCfgImage {
        HdbCfgImage::parse(&sample_plain()).unwrap()
    }

    fn template_for(plain: &[u8]) -> Vec<u8> {
        let mut meta = [7u8; 20];
        meta[..16].copy_from_slice(b"history-test-key");
        let mut file = vec![0u8; 26];
        file[0] = 0x43;
        file[1] = 0x02;
        file[2..6].copy_from_slice(&((plain.len() / 4096) as u32).to_le_bytes());
        let tail = plain.len() % 4096;
        file[6..10].copy_from_slice(&(if tail == 0 { 0 } else { tail as u32 + 20 }).to_le_bytes());
        for chunk in plain.chunks(4096) {
            file.extend(
                crate::blackbox::encode_large_with_metadata(
                    chunk,
                    WireAlgorithm::Camellia128,
                    meta,
                )
                .unwrap(),
            );
        }
        file
    }

    #[test]
    fn untouched_images_serialise_byte_for_byte() {
        let plain = sample_plain();
        assert_eq!(image().to_plaintext(), plain);
        let stored = template_for(&plain);
        check_hdb_cfg_roundtrip(&stored).unwrap();
        check_hdb_cfg_roundtrip(&plain).unwrap();
        assert!(image().counter_problems().is_empty());
        assert_eq!(image().version_counter(), 856);
        assert_eq!(image().project_id(), 0x1122_3344_5566_7788);
    }

    #[test]
    fn dense_files_round_trip_and_become_sparse_on_the_first_edit() {
        let mut plain = vec![0u8; CFG_DENSE_LEGACY_LEN];
        plain[HEADER_VERSION_AT] = 1;
        plain[CFG_HEADER..CFG_HEADER + 2].copy_from_slice(&[1, 1]);
        let g = CFG_HEADER + CFG_PERIODS * CFG_PERIOD_LEN;
        plain[g..g + 2].copy_from_slice(&[1, 0]);
        plain[g + 8..g + 10].copy_from_slice(b"G0");
        for (block, index) in [(3usize, 5usize), (64, 9)] {
            let at = CFG_POINTS_AT + block * CFG_DENSE_BLOCK + index * CFG_DENSE_RECORD;
            plain[at..at + 4].copy_from_slice(&[1, 0, 0, 1]);
        }
        let mut image = HdbCfgImage::parse(&plain).unwrap();
        assert_eq!(image.layout(), HdbCfgLayout::DenseLegacy);
        assert_eq!(image.to_plaintext(), plain);
        assert_eq!(image.point_count(), 2);
        let out = image.set_point_qs_follow(3, 5, false).unwrap();
        assert!(out.changed && out.warnings.iter().any(|w| w.contains("dense")));
        assert_eq!(image.layout(), HdbCfgLayout::Sparse);
        let cfg = HdbConfig::parse(&image.to_plaintext()).unwrap();
        assert_eq!(cfg.layout, HdbCfgLayout::Sparse);
        let got: Vec<_> = cfg
            .points
            .iter()
            .map(|p| (p.station, p.packed_index, p.mode))
            .collect();
        assert_eq!(got, vec![(3, 5, 0), (62, 0x2009, 1)]);
    }

    #[test]
    fn add_and_remove_points_keep_the_counters() {
        let mut im = image();
        let out = im.add_point(0, 0x0007, 2, true, 0.0).unwrap();
        assert!(out.changed && out.warnings[0] == NOT_VERIFIED);
        assert_eq!(im.version_counter(), 857);
        assert!(
            im.counter_problems().is_empty(),
            "{:?}",
            im.counter_problems()
        );
        let cfg = im.config().unwrap();
        assert_eq!(cfg.points.len(), 4);
        // inserted in (station, packed) order
        let keys: Vec<_> = cfg.points.iter().map(|p| p.packed_index).collect();
        assert_eq!(keys, vec![1, 2, 7, 0x1003]);
        assert_eq!(cfg.points[2].period, 1);
        assert_eq!(cfg.groups.iter().find(|g| g.index == 2).unwrap().points, 2);
        assert_eq!(cfg.periods.iter().find(|p| p.index == 1).unwrap().points, 4);
        assert!(
            im.add_point(0, 7, 2, true, 0.0).is_err(),
            "already recorded"
        );
        assert!(
            im.add_point(63, 7, 2, true, 0.0).is_err(),
            "station out of range"
        );
        assert!(im.add_point(0, 8, 9, true, 0.0).is_err(), "unused group");
        assert!(im.add_point(0, 8, 2, true, f32::NAN).is_err());
        im.remove_point(0, 7).unwrap();
        assert_eq!(im.to_plaintext()[CFG_POINTS_AT..].len(), 3 * CFG_POINT_LEN);
        assert!(im.counter_problems().is_empty());
        assert!(
            !im.remove_point(0, 7).unwrap().changed,
            "not recorded is a no-op"
        );
    }

    #[test]
    fn point_attributes_and_group_moves() {
        let mut im = image();
        assert!(im.set_point_qs_follow(0, 1, false).unwrap().changed);
        assert!(!im.set_point_qs_follow(0, 1, false).unwrap().changed);
        assert!(im.set_point_precision(0, 2, 0.25).unwrap().changed);
        assert!(im.set_point_precision(0, 99, 0.25).is_err());
        let r = im.find_point(0, 2).unwrap();
        assert_eq!(r.precision, 0.25);
        assert!(!im.find_point(0, 1).unwrap().qs_follow);
        // group 0 belongs to record type 0: the move changes the record type too
        let before = im.version_counter();
        im.set_point_group(0, 1, 0).unwrap();
        assert_eq!(im.version_counter(), before + 1);
        let r = im.find_point(0, 1).unwrap();
        assert_eq!((r.group, r.period), (0, 0));
        assert!(
            im.counter_problems().is_empty(),
            "{:?}",
            im.counter_problems()
        );
    }

    #[test]
    fn group_and_period_lifecycle_matches_the_vendor_slot_images() {
        let mut im = image();
        // new record type takes the first free slot (2), with the vendor's field values
        let out = im.add_period(10).unwrap();
        assert_eq!(out.index, Some(2));
        assert!(im.add_period(10).is_err());
        assert!(im.add_period(0x27_8D00).is_err());
        assert!(im
            .add_period(7)
            .unwrap()
            .warnings
            .iter()
            .any(|w| w.contains("dialog")));
        let g = im.add_group("Slow", 2).unwrap();
        assert_eq!(g.index, Some(3));
        assert!(im.add_group("Slow", 2).is_err(), "names are unique");
        assert!(im.add_group("", 2).is_err());
        assert!(
            im.add_group("0123456789abcdef", 2).is_err(),
            "16 bytes is too long"
        );
        assert!(im.add_group("X", 200).is_err());
        im.add_point(0, 0x50, 3, true, 0.0).unwrap();
        im.rename_group(3, "Slow2").unwrap();
        assert!(!im.rename_group(3, "Slow2").unwrap().changed);
        assert!(im.rename_group(3, "A1").is_err());
        assert_eq!(
            im.config()
                .unwrap()
                .groups
                .iter()
                .find(|g| g.index == 3)
                .unwrap()
                .name,
            "Slow2"
        );
        assert!(
            im.counter_problems().is_empty(),
            "{:?}",
            im.counter_problems()
        );

        // deleting the group clears its points and leaves [0, 0xFF, 0 ...]
        let del = im.delete_group(3).unwrap();
        assert!(del.warnings.iter().any(|w| w.contains("removed")));
        let plain = im.to_plaintext();
        let slot = CFG_HEADER + CFG_PERIODS * CFG_PERIOD_LEN + 3 * CFG_GROUP_LEN;
        assert_eq!(&plain[slot..slot + 2], &[0, 0xFF]);
        assert!(plain[slot + 2..slot + CFG_GROUP_LEN]
            .iter()
            .all(|b| *b == 0));
        assert!(im.find_point(0, 0x50).is_none());
        assert!(
            im.counter_problems().is_empty(),
            "{:?}",
            im.counter_problems()
        );

        // deleting a record type removes its groups and points, slot gets seconds = FFFFFFFF
        let cfg_before = im.config().unwrap();
        assert!(cfg_before.periods.iter().any(|p| p.index == 1));
        im.delete_period(1).unwrap();
        let cfg = im.config().unwrap();
        assert!(cfg.points.is_empty());
        assert!(cfg.periods.iter().all(|p| p.index != 1));
        let plain = im.to_plaintext();
        let p1 = CFG_HEADER + CFG_PERIOD_LEN;
        assert_eq!(
            &plain[p1..p1 + CFG_PERIOD_LEN],
            &[0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]
        );
        // groups 1 and 2 were attached to it: cleared with record type 0
        let g1 = CFG_HEADER + CFG_PERIODS * CFG_PERIOD_LEN + CFG_GROUP_LEN;
        assert_eq!(&plain[g1..g1 + 2], &[0, 0]);
        assert!(
            im.counter_problems().is_empty(),
            "{:?}",
            im.counter_problems()
        );
        assert!(im.delete_period(1).is_err(), "already gone");
    }

    #[test]
    fn base_configuration_and_container() {
        let mut im = image();
        assert_eq!(im.file_keep(), None);
        assert!(im.set_file_keep(Some(30)).unwrap().changed);
        assert_eq!(im.file_keep(), Some(30));
        assert!(im.set_file_keep(Some(0)).is_err());
        im.set_file_keep(None).unwrap();
        assert_eq!(im.file_keep(), None);
        im.set_save_path("D:\\历史").unwrap();
        assert_eq!(im.save_path(), "D:\\历史");
        assert_eq!(im.config().unwrap().save_path, "D:\\历史");
        assert!(!im.set_save_path("D:\\历史").unwrap().changed);

        // edits survive the encrypted container, including a size change across blocks
        let stored = template_for(&sample_plain());
        let mut im = HdbCfgImage::from_file_bytes(&stored).unwrap();
        for i in 0..400u16 {
            im.add_point(0, 0x100 + i, 1, true, 0.0).unwrap();
        }
        let bytes = im.to_file_bytes(&stored).unwrap();
        assert!(bytes.len() > stored.len());
        let again = HdbCfgImage::from_file_bytes(&bytes).unwrap();
        assert_eq!(again.point_count(), 403);
        assert_eq!(again.to_plaintext(), im.to_plaintext());
        assert!(again.counter_problems().is_empty());
    }

    #[test]
    fn display_limits_round_trip_and_edit() {
        let mut dl = vec![0u8; DL_HEADER];
        dl[0..4].copy_from_slice(&3u32.to_le_bytes());
        dl[4..8].copy_from_slice(&2u32.to_le_bytes());
        dl[8..16].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        dl[0x10] = 1;
        for (id, a, b) in [(0x0140_0071u32, 0.0f64, 100.0f64), (0x0140_0072, -5.5, 5.5)] {
            dl.extend_from_slice(&id.to_le_bytes());
            dl.extend_from_slice(&a.to_le_bytes());
            dl.extend_from_slice(&b.to_le_bytes());
        }
        check_dl_db_roundtrip(&dl).unwrap();
        check_dl_db_roundtrip(&template_for(&dl)).unwrap();
        let mut file = DisplayLimitsFile::parse(&dl).unwrap();
        assert!(!file.set_limit(0x0140_0071, 0.0, 100.0).unwrap().changed);
        assert_eq!(file.revision(), 3);
        file.set_limit(0x0140_0070, 1.0, 2.0).unwrap();
        file.set_limit(0x0140_0072, -1.0, 1.0).unwrap();
        assert!(file.remove_limit(0x0140_0071).changed);
        assert!(!file.remove_limit(0x0140_0071).changed);
        assert_eq!(file.revision(), 6);
        let back = crate::history::DisplayLimits::parse(&file.to_plaintext()).unwrap();
        let got: Vec<_> = back
            .entries
            .iter()
            .map(|e| (e.info_id, e.low, e.high))
            .collect();
        assert_eq!(got, vec![(0x0140_0070, 1.0, 2.0), (0x0140_0072, -1.0, 1.0)]);
        assert_eq!(back.project_id, Some(0x1122_3344_5566_7788));
        let fresh = DisplayLimitsFile::new(9);
        assert_eq!(
            crate::history::DisplayLimits::parse(&fresh.to_plaintext())
                .unwrap()
                .project_id,
            Some(9)
        );
    }

    #[test]
    fn statistics_round_trip_and_edit() {
        let mut stat = vec![0u8; STAT_HEADER];
        stat[0..4].copy_from_slice(&5u32.to_le_bytes());
        stat[4..8].copy_from_slice(&1u32.to_le_bytes());
        let mut rec = vec![0u8; STAT_RECORD];
        rec[..4].copy_from_slice(&0x0140_0071u32.to_le_bytes());
        rec[STAT_PARAMS_AT..STAT_PARAMS_AT + STAT_PARAMS_LEN].fill(1);
        stat.extend(rec);
        check_statistics_roundtrip(&stat).unwrap();
        let mut file = StatisticsFile::parse(&stat).unwrap();
        assert!(!file.enable(0x0140_0071, None).changed);
        assert!(file.enable(0x0140_0010, None).changed);
        assert_eq!(file.revision(), 6);
        let ids = crate::history::parse_statistics_ids(&file.to_plaintext()).unwrap();
        assert_eq!(ids, vec![0x0140_0010, 0x0140_0071]);
        let new = &file.to_plaintext()[STAT_HEADER..STAT_HEADER + STAT_RECORD];
        assert!(new[4..STAT_PARAMS_AT].iter().all(|b| *b == 0));
        assert!(new[STAT_PARAMS_AT..STAT_PARAMS_AT + STAT_PARAMS_LEN]
            .iter()
            .all(|b| *b == 1));
        assert!(new[STAT_PARAMS_AT + STAT_PARAMS_LEN..]
            .iter()
            .all(|b| *b == 0));
        assert!(file.disable(0x0140_0071).changed);
        assert!(!file.disable(0x0140_0071).changed);
        assert_eq!(file.info_ids(), vec![0x0140_0010]);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("snet-hcfg-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn edits_go_to_a_new_directory_only() {
        let src = scratch("src");
        let his = src.join("Data63").join("His");
        std::fs::create_dir_all(&his).unwrap();
        let stored = template_for(&sample_plain());
        std::fs::write(his.join("hdb.cfg"), &stored).unwrap();
        let out = scratch("out").join("copy");
        let ops = [
            HdbOp::AddPeriod { seconds: 5 },
            HdbOp::AddGroup {
                name: "Five".into(),
                period: 2,
            },
            HdbOp::AddPoint {
                station: 0,
                packed: 0x20,
                group: 3,
                qs_follow: true,
                precision: 0.0,
            },
        ];
        let summary = edit_hdb_cfg_copy(&src, &out, "Data63", &ops).unwrap();
        assert_eq!((summary.points_before, summary.points_after), (3, 4));
        assert_eq!(
            summary.version_counter_after,
            summary.version_counter_before + 3
        );
        assert!(summary.counter_problems.is_empty());
        assert_eq!(
            std::fs::read(his.join("hdb.cfg")).unwrap(),
            stored,
            "source untouched"
        );
        let written =
            HdbCfgImage::from_file_bytes(&std::fs::read(&summary.written).unwrap()).unwrap();
        assert_eq!(written.point_count(), 4);
        // the destination must be new; the source itself and its children are refused
        assert!(
            edit_hdb_cfg_copy(&src, &out, "Data63", &ops).is_err(),
            "out is not empty now"
        );
        assert!(edit_hdb_cfg_copy(&src, &src, "Data63", &ops).is_err());
        assert!(edit_hdb_cfg_copy(&src, &src.join("sub"), "Data63", &ops).is_err());
        // a failing operation writes nothing
        let out2 = scratch("out2").join("copy");
        let bad = [HdbOp::AddGroup {
            name: "x".into(),
            period: 200,
        }];
        assert!(edit_hdb_cfg_copy(&src, &out2, "Data63", &bad).is_err());
        assert!(!out2.exists());
        // dl.db is created from scratch next to it, wrapped like hdb.cfg
        let out3 = scratch("out3").join("copy");
        let dl = edit_dl_db_copy(
            &src,
            &out3,
            "Data63",
            &[DlOp::Set {
                info_id: 0x0140_0001,
                max: 10.0,
                min: 0.0,
            }],
        )
        .unwrap();
        let file =
            DisplayLimitsFile::from_file_bytes(&std::fs::read(&dl.written).unwrap()).unwrap();
        assert_eq!(file.entries().len(), 1);
        assert_eq!(file.revision(), 1);
    }

    /// Round trip and in-memory edits over real projects: set `SNET_HIST_CFG_PROJECTS` to a
    /// `;`-separated list of project folders (read only).
    #[test]
    #[ignore = "needs SNET_HIST_CFG_PROJECTS"]
    fn field_projects_round_trip() {
        let Ok(list) = std::env::var("SNET_HIST_CFG_PROJECTS") else {
            panic!("set SNET_HIST_CFG_PROJECTS=C:\\path\\A;C:\\path\\B");
        };
        for project in list.split(';').filter(|s| !s.is_empty()) {
            let project = Path::new(project);
            let cfg = locate_hdb_cfg(project, "Data63").unwrap();
            let raw = std::fs::read(&cfg).unwrap();
            check_hdb_cfg_roundtrip(&raw).unwrap();
            let mut im = HdbCfgImage::from_file_bytes(&raw).unwrap();
            let parsed = HdbConfig::parse(&plain_of(&raw).unwrap()).unwrap();
            assert_eq!(im.point_count(), parsed.points.len());
            println!(
                "{}: {} points, version counter {}, counter problems {:?}",
                project.display(),
                im.point_count(),
                im.version_counter(),
                im.counter_problems()
            );
            let dl = project.join("Cfg").join("dl.db");
            if dl.is_file() {
                check_dl_db_roundtrip(&std::fs::read(dl).unwrap()).unwrap();
            }
            let stat = cfg.with_file_name("Statistics.db");
            if stat.is_file() {
                check_statistics_roundtrip(&std::fs::read(stat).unwrap()).unwrap();
            }
            // in-memory edits, then the container must decode and re-parse
            let group = parsed.groups.last().expect("a group").index;
            let free_packed = (0u16..u16::MAX)
                .find(|p| im.find_point(0, *p).is_none())
                .expect("a free slot");
            let period = im.add_period(7).unwrap().index.unwrap();
            let g = im.add_group("ZZ_new", period).unwrap().index.unwrap();
            im.add_point(0, free_packed, g, true, 0.0).unwrap();
            im.set_point_qs_follow(0, free_packed, false).unwrap();
            im.set_point_group(0, free_packed, group).unwrap();
            im.remove_point(0, free_packed).unwrap();
            im.delete_group(g).unwrap();
            im.delete_period(period).unwrap();
            let bytes = im.to_file_bytes(&raw).unwrap();
            let back = HdbCfgImage::from_file_bytes(&bytes).unwrap();
            assert_eq!(back.point_count(), parsed.points.len());
            assert_eq!(back.counter_problems(), im.counter_problems());
        }
    }
}
