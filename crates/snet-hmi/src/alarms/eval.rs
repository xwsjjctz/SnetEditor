//! Pure alarm logic: status-word bits, alarm kinds and the operator-station limit evaluation
//! (local notes, §3).
//!
//! Note the two bit maps differ: in the `alarm.db` *mask* bit 1 is L and bit 2 is LL, in the
//! *status word* (AS) bit 1 is LL and bit 2 is L. This module only speaks status-word bits.

use serde::Serialize;
use snet_protocol::alarm_config::{AnalogAlarm, SwitchAlarmType};

pub const BIT_DEVIATION: u16 = 0x01;
pub const BIT_LOW_LOW: u16 = 0x02;
pub const BIT_LOW: u16 = 0x04;
pub const BIT_HIGH: u16 = 0x08;
pub const BIT_HIGH_HIGH: u16 = 0x10;
pub const BIT_SWITCH_ON: u16 = 0x20;
pub const BIT_SWITCH_OFF: u16 = 0x40;
/// Bits that carry alarm state; the high byte is never used by the operator station.
pub const BITS_ALL: u16 = 0x7F;
const BITS_ANALOG: u16 = 0x1F;

/// Alarm type of one active alarm (vendor event kinds 1..=8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmKind {
    Deviation,
    LowLow,
    Low,
    High,
    HighHigh,
    SwitchOn,
    SwitchOff,
    SwitchChange,
}

impl AlarmKind {
    pub const ALL: [AlarmKind; 8] = [
        AlarmKind::Deviation,
        AlarmKind::LowLow,
        AlarmKind::Low,
        AlarmKind::High,
        AlarmKind::HighHigh,
        AlarmKind::SwitchOn,
        AlarmKind::SwitchOff,
        AlarmKind::SwitchChange,
    ];

    /// Vendor event type number.
    pub fn code(self) -> u8 {
        match self {
            Self::Deviation => 1,
            Self::LowLow => 2,
            Self::Low => 3,
            Self::High => 4,
            Self::HighHigh => 5,
            Self::SwitchOn => 6,
            Self::SwitchOff => 7,
            Self::SwitchChange => 8,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Deviation => "deviation",
            Self::LowLow => "low_low",
            Self::Low => "low",
            Self::High => "high",
            Self::HighHigh => "high_high",
            Self::SwitchOn => "switch_on",
            Self::SwitchOff => "switch_off",
            Self::SwitchChange => "switch_change",
        }
    }

    pub fn name_zh(self) -> &'static str {
        match self {
            Self::Deviation => "变差",
            Self::LowLow => "低低",
            Self::Low => "低",
            Self::High => "高",
            Self::HighHigh => "高高",
            Self::SwitchOn => "数开",
            Self::SwitchOff => "数关",
            Self::SwitchChange => "数变",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }
}

/// The alarm kinds a status word stands for. `0x60` (both switch bits) is a change alarm.
pub fn kinds_from_bits(bits: u16) -> Vec<AlarmKind> {
    let bits = bits & BITS_ALL;
    let mut out = Vec::new();
    for (bit, kind) in [
        (BIT_DEVIATION, AlarmKind::Deviation),
        (BIT_LOW_LOW, AlarmKind::LowLow),
        (BIT_LOW, AlarmKind::Low),
        (BIT_HIGH, AlarmKind::High),
        (BIT_HIGH_HIGH, AlarmKind::HighHigh),
    ] {
        if bits & bit != 0 {
            out.push(kind);
        }
    }
    match bits & (BIT_SWITCH_ON | BIT_SWITCH_OFF) {
        0 => {}
        BIT_SWITCH_ON => out.push(AlarmKind::SwitchOn),
        BIT_SWITCH_OFF => out.push(AlarmKind::SwitchOff),
        _ => out.push(AlarmKind::SwitchChange),
    }
    out
}

/// Operator-station evaluation of an analog point (observed in the operator station).
///
/// * high classes set on `value > limit`, clear on `value < limit - deadband`, hold in between;
/// * low classes set on `value < limit`, clear on `value > limit + deadband`;
/// * deviation: `|limit| * 0.5 < |value - previous|`, recomputed every sample;
/// * a class whose limit is not enabled is always clear.
pub fn eval_analog(
    alarm: &AnalogAlarm,
    prev_bits: u16,
    value: f64,
    prev_value: Option<f64>,
) -> u16 {
    if !value.is_finite() {
        return prev_bits & BITS_ANALOG;
    }
    let band = f64::from(alarm.deadband.max(0.0));
    let mut bits = prev_bits & BITS_ANALOG & !BIT_DEVIATION;
    let mut high = |limit: Option<f32>, bit: u16| match limit {
        Some(limit) => {
            let limit = f64::from(limit);
            if value > limit {
                bits |= bit;
            } else if value < limit - band {
                bits &= !bit;
            }
        }
        None => bits &= !bit,
    };
    high(alarm.high_high, BIT_HIGH_HIGH);
    high(alarm.high, BIT_HIGH);
    let mut low = |limit: Option<f32>, bit: u16| match limit {
        Some(limit) => {
            let limit = f64::from(limit);
            if value < limit {
                bits |= bit;
            } else if value > limit + band {
                bits &= !bit;
            }
        }
        None => bits &= !bit,
    };
    low(alarm.low, BIT_LOW);
    low(alarm.low_low, BIT_LOW_LOW);
    if let (Some(limit), Some(prev)) = (alarm.deviation, prev_value) {
        if (f64::from(limit).abs() * 0.5) < (value - prev).abs() {
            bits |= BIT_DEVIATION;
        }
    }
    bits
}

/// Operator-station evaluation of a switch (integer) point (observed in the operator station).
/// Change alarms fire on a 0/1 flip and clear on the next sample without a flip.
pub fn eval_switch(kind: Option<SwitchAlarmType>, value: f64, prev_value: Option<f64>) -> u16 {
    if !value.is_finite() {
        return 0;
    }
    let on = value != 0.0;
    match kind {
        Some(SwitchAlarmType::On) if on => BIT_SWITCH_ON,
        Some(SwitchAlarmType::Off) if !on => BIT_SWITCH_OFF,
        Some(SwitchAlarmType::Change) => match prev_value {
            Some(prev) if (prev != 0.0) != on => BIT_SWITCH_ON | BIT_SWITCH_OFF,
            _ => 0,
        },
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analog() -> AnalogAlarm {
        AnalogAlarm {
            high_high: Some(90.0),
            high: Some(80.0),
            low: Some(20.0),
            low_low: Some(10.0),
            deviation: None,
            deadband: 2.0,
        }
    }

    #[test]
    fn high_sets_above_limit_and_clears_below_deadband() {
        let a = analog();
        let mut bits = eval_analog(&a, 0, 79.0, None);
        assert_eq!(bits, 0);
        bits = eval_analog(&a, bits, 80.5, None);
        assert_eq!(bits, BIT_HIGH);
        // inside the dead band: holds
        bits = eval_analog(&a, bits, 79.0, None);
        assert_eq!(bits, BIT_HIGH);
        bits = eval_analog(&a, bits, 77.9, None);
        assert_eq!(bits, 0);
    }

    #[test]
    fn low_is_symmetric_and_classes_are_independent() {
        let a = analog();
        let mut bits = eval_analog(&a, 0, 19.0, None);
        assert_eq!(bits, BIT_LOW);
        bits = eval_analog(&a, bits, 9.0, None);
        assert_eq!(bits, BIT_LOW | BIT_LOW_LOW);
        bits = eval_analog(&a, bits, 12.5, None); // LL clears (> 10 + 2), L holds (< 22)
        assert_eq!(bits, BIT_LOW);
        bits = eval_analog(&a, bits, 22.5, None);
        assert_eq!(bits, 0);
        let both = eval_analog(&a, 0, 95.0, None);
        assert_eq!(both, BIT_HIGH | BIT_HIGH_HIGH);
    }

    #[test]
    fn deviation_uses_half_the_limit_per_sample() {
        let mut a = analog();
        a.deviation = Some(4.0);
        assert_eq!(eval_analog(&a, 0, 51.9, Some(50.0)), 0);
        assert_eq!(eval_analog(&a, 0, 52.5, Some(50.0)), BIT_DEVIATION);
        // clears on the next calm sample
        assert_eq!(eval_analog(&a, BIT_DEVIATION, 52.6, Some(52.5)), 0);
        // no previous value: no deviation
        assert_eq!(eval_analog(&a, 0, 99.0, None) & BIT_DEVIATION, 0);
    }

    #[test]
    fn switch_kinds() {
        assert_eq!(
            eval_switch(Some(SwitchAlarmType::On), 1.0, None),
            BIT_SWITCH_ON
        );
        assert_eq!(eval_switch(Some(SwitchAlarmType::On), 0.0, None), 0);
        assert_eq!(
            eval_switch(Some(SwitchAlarmType::Off), 0.0, None),
            BIT_SWITCH_OFF
        );
        assert_eq!(eval_switch(Some(SwitchAlarmType::Change), 1.0, None), 0);
        assert_eq!(
            eval_switch(Some(SwitchAlarmType::Change), 1.0, Some(1.0)),
            0
        );
        assert_eq!(
            eval_switch(Some(SwitchAlarmType::Change), 1.0, Some(0.0)),
            0x60
        );
        assert_eq!(eval_switch(None, 1.0, None), 0);
    }

    #[test]
    fn bits_map_to_kinds() {
        assert_eq!(kinds_from_bits(0), vec![]);
        assert_eq!(
            kinds_from_bits(BIT_HIGH | BIT_HIGH_HIGH),
            vec![AlarmKind::High, AlarmKind::HighHigh]
        );
        assert_eq!(kinds_from_bits(0x60), vec![AlarmKind::SwitchChange]);
        assert_eq!(kinds_from_bits(0x20), vec![AlarmKind::SwitchOn]);
        assert_eq!(kinds_from_bits(0x40), vec![AlarmKind::SwitchOff]);
        assert_eq!(kinds_from_bits(0x8000), vec![]);
        assert_eq!(AlarmKind::from_key("low_low"), Some(AlarmKind::LowLow));
    }
}
