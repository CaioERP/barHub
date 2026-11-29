//! Core battery device model, state merge rules, and emission filtering.

use std::time::SystemTime;

/// Stable identifier for a tracked battery device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceId(pub &'static str);

pub const HEADSET: DeviceId = DeviceId("mchose-v9pro");
pub const MOUSE: DeviceId = DeviceId("rapoo-1413");

/// Category of peripheral, used for icon selection and layout ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Headset,
    Mouse,
}

/// Static metadata describing a tracked peripheral.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub kind: DeviceKind,
    pub name: &'static str,
    pub model: &'static str,
}

pub const HEADSET_INFO: DeviceInfo = DeviceInfo {
    id: HEADSET,
    kind: DeviceKind::Headset,
    name: "Fone",
    model: "MCHOSE V9 PRO",
};

pub const MOUSE_INFO: DeviceInfo = DeviceInfo {
    id: MOUSE,
    kind: DeviceKind::Mouse,
    name: "Mouse",
    model: "Rapoo",
};

/// Reported power state of a wireless device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryState {
    Discharging,
    Charging,
    Full,
    Sleeping,
    Disconnected,
    Unknown,
}

/// A single battery observation emitted by a device reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryReading {
    pub device: DeviceId,
    pub percent: Option<u8>,
    pub state: BatteryState,
    pub at: SystemTime,
}

/// Merge a new reading with the previous reading for the same device.
///
/// Preserves `prev.percent` when `new` is `Sleeping`, or `Disconnected` with no
/// new percentage value.
pub fn merge(prev: Option<&BatteryReading>, mut new: BatteryReading) -> BatteryReading {
    if let Some(prev) = prev {
        let keep_prev_percent = matches!(new.state, BatteryState::Sleeping)
            || (new.state == BatteryState::Disconnected && new.percent.is_none());
        if keep_prev_percent {
            new.percent = prev.percent;
        }
    }
    new
}

/// Return whether `new` represents a meaningful state or percentage change
/// compared to `last_sent`. Timestamps are ignored.
pub fn should_emit(last_sent: Option<&BatteryReading>, new: &BatteryReading) -> bool {
    match last_sent {
        None => true,
        Some(prev) => prev.percent != new.percent || prev.state != new.state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use BatteryState::*;

    fn r(p: Option<u8>, s: BatteryState) -> BatteryReading {
        BatteryReading {
            device: HEADSET,
            percent: p,
            state: s,
            at: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn merge_keeps_percent_when_sleeping() {
        assert_eq!(
            merge(Some(&r(Some(40), Discharging)), r(None, Sleeping)).percent,
            Some(40)
        );
    }

    #[test]
    fn merge_keeps_percent_when_disconnected_without_value() {
        assert_eq!(
            merge(Some(&r(Some(40), Discharging)), r(None, Disconnected)).percent,
            Some(40)
        );
    }

    #[test]
    fn merge_takes_new_percent() {
        assert_eq!(
            merge(Some(&r(Some(40), Discharging)), r(Some(39), Discharging)).percent,
            Some(39)
        );
    }

    #[test]
    fn merge_without_prev_is_identity() {
        assert_eq!(merge(None, r(None, Sleeping)).percent, None);
    }

    #[test]
    fn emit_on_first_and_on_change_only() {
        assert!(should_emit(None, &r(Some(40), Discharging)));
        assert!(!should_emit(
            Some(&r(Some(40), Discharging)),
            &r(Some(40), Discharging)
        ));
        assert!(should_emit(
            Some(&r(Some(40), Discharging)),
            &r(Some(40), Charging)
        ));

        let mut later = r(Some(40), Discharging);
        later.at = SystemTime::UNIX_EPOCH + Duration::from_secs(60);
        assert!(!should_emit(Some(&r(Some(40), Discharging)), &later));
    }
}
