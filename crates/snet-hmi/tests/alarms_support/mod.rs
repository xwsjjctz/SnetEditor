//! Shared helpers of the alarm tests: synthetic alarm.db, receiver batches, fake audit.
#![allow(dead_code)]

use chrono::{DateTime, Duration, TimeZone, Utc};
use snet_collect::SnetSnapshotBatch;
use snet_hmi::core::{ApiError, AuditEntry, AuditSink, BoxFuture, LiveSource, LiveValue, TagId};
use snet_protocol::alarm_config::{AlarmDb, AlarmDbHeader, AlarmRecord};
use snet_protocol::{
    CurrentBlock, CurrentSample, PointAddress, RdbBlock, SnetDataBlock, StatusBlock, StatusKind,
    StatusSample,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

pub const FV: u16 = 10; // FV1001, float
pub const PUMP: u16 = 11; // P1001_Y, int
pub const TI: u16 = 12; // TI1001, float

pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()
}

pub fn at(seconds: i64) -> DateTime<Utc> {
    t0() + Duration::seconds(seconds)
}

pub fn tag(index: u16) -> TagId {
    TagId { station: 0, index }
}

/// Analog record: HH 90, H 80, L 20, LL 10, deadband 2 (deviation limit 4 set but not enabled).
pub fn analog_record(index: u16, level: u16) -> AlarmRecord {
    AlarmRecord {
        index,
        system: false,
        reserved_02: 0,
        mask: 0x1E,
        level_word: level,
        reserved_08: 0,
        reserved_0a: 0,
        high_high: 90.0,
        high: 80.0,
        low: 20.0,
        low_low: 10.0,
        deviation: 4.0,
        deadband: 2.0,
        reserved_24: 0,
    }
}

/// Switch record: alarm while the value is 1 (数开).
pub fn switch_on_record(index: u16, level: u16) -> AlarmRecord {
    AlarmRecord {
        mask: 0x20,
        ..analog_record(index, level)
    }
}

pub fn alarm_db(records: Vec<AlarmRecord>) -> AlarmDb {
    AlarmDb {
        header: AlarmDbHeader {
            station: 0,
            point_records: records.len() as u32,
            system_records: 0,
            project_id: 1,
            flag_14: 1,
        },
        records,
    }
}

fn batch(block: SnetDataBlock, at: DateTime<Utc>) -> SnetSnapshotBatch {
    SnetSnapshotBatch {
        connector_id: "test".into(),
        sender: "198.51.100.1:46286".into(),
        received_at: at,
        stale_after_seconds: 10,
        history_interval_seconds: 10,
        block,
    }
}

/// Float current values of station 0.
pub fn floats(samples: &[(u16, f32)], at: DateTime<Utc>) -> SnetSnapshotBatch {
    batch(
        SnetDataBlock::Rdb(RdbBlock::Current(CurrentBlock {
            station: 0,
            group: 0,
            chunk: 0,
            samples: samples
                .iter()
                .map(|&(index, value)| CurrentSample {
                    address: PointAddress {
                        station: 0,
                        packed_index: index,
                    },
                    raw: value.to_bits(),
                })
                .collect(),
        })),
        at,
    )
}

/// Integer current values of station 0.
pub fn ints(samples: &[(u16, i32)], at: DateTime<Utc>) -> SnetSnapshotBatch {
    batch(
        SnetDataBlock::Rdb(RdbBlock::Current(CurrentBlock {
            station: 0,
            group: 0,
            chunk: 0,
            samples: samples
                .iter()
                .map(|&(index, value)| CurrentSample {
                    address: PointAddress {
                        station: 0,
                        packed_index: index,
                    },
                    raw: value as u32,
                })
                .collect(),
        })),
        at,
    )
}

/// Alarm status words (AS) of station 0.
pub fn status(words: &[(u16, u16)], at: DateTime<Utc>) -> SnetSnapshotBatch {
    batch(
        SnetDataBlock::Rdb(RdbBlock::Status(StatusBlock {
            station: 0,
            group: 0,
            chunk: 0,
            kind: StatusKind::Alarm,
            samples: words
                .iter()
                .map(|&(index, raw)| StatusSample {
                    address: PointAddress {
                        station: 0,
                        packed_index: index,
                    },
                    raw,
                })
                .collect(),
        })),
        at,
    )
}

/// Audit sink that remembers entries and can be told to fail.
#[derive(Default)]
pub struct FakeAudit {
    pub entries: Mutex<Vec<AuditEntry>>,
    pub fail: AtomicBool,
}

impl FakeAudit {
    pub fn actions(&self) -> Vec<String> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.action.clone())
            .collect()
    }
}

impl AuditSink for FakeAudit {
    fn record(&self, entry: AuditEntry) -> BoxFuture<'_, Result<(), ApiError>> {
        Box::pin(async move {
            if self.fail.load(Ordering::SeqCst) {
                return Err(ApiError::internal("audit unavailable"));
            }
            self.entries.lock().unwrap().push(entry);
            Ok(())
        })
    }
}

/// A live table with nothing in it.
pub struct NoLive;

impl LiveSource for NoLive {
    fn get(&self, _id: TagId) -> Option<LiveValue> {
        None
    }
}

pub fn alarms(value: &serde_json::Value) -> Vec<serde_json::Value> {
    value["alarms"].as_array().cloned().unwrap_or_default()
}
