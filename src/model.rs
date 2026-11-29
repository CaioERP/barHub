//! Core battery device model, state merge rules, and emission filtering.

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::SystemTime;

/// Stable identifier for a tracked battery device.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceId(pub Arc<str>);

impl DeviceId {
    /// Construct a `DeviceId` from a stable string identifier.
    pub fn new(id: &str) -> Self {
        Self(Arc::from(id))
    }
}

/// Category of peripheral, used for icon selection and layout ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Headset,
    Mouse,
    Keyboard,
    Other,
}

/// Metadata describing a tracked peripheral.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub kind: DeviceKind,
    pub name: String,
    pub model: String,
}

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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatteryReading {
    pub device: DeviceId,
    pub percent: Option<u8>,
    pub state: BatteryState,
    pub at: SystemTime,
}

/// Infer a device's category from its HID `(usage_page, usage)` pairs and an optional family hint.
///
/// Precedence: `family_hint` wins; then `0001:0002` (Mouse); any `000B:*` (Headset);
/// `0001:0006` (Keyboard); otherwise `Other`.
pub fn kind_from_usages(usages: &[(u16, u16)], family_hint: Option<DeviceKind>) -> DeviceKind {
    if let Some(kind) = family_hint {
        return kind;
    }
    if usages.iter().any(|&(page, usage)| page == 0x0001 && usage == 0x0002) {
        return DeviceKind::Mouse;
    }
    if usages.iter().any(|&(page, _)| page == 0x000B) {
        return DeviceKind::Headset;
    }
    if usages.iter().any(|&(page, usage)| page == 0x0001 && usage == 0x0006) {
        return DeviceKind::Keyboard;
    }
    DeviceKind::Other
}

fn kind_rank(kind: DeviceKind) -> u8 {
    match kind {
        DeviceKind::Headset => 0,
        DeviceKind::Mouse => 1,
        DeviceKind::Keyboard => 2,
        DeviceKind::Other => 3,
    }
}

/// Display ordering for devices in the strip and menu:
/// `Headset`, `Mouse`, `Keyboard`, `Other`, then name (case-insensitive), then id.
pub fn display_order(a: &DeviceInfo, b: &DeviceInfo) -> Ordering {
    kind_rank(a.kind)
        .cmp(&kind_rank(b.kind))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.id.cmp(&b.id))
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
            device: DeviceId::new("hid:mchose:291D:385D"),
            percent: p,
            state: s,
            at: SystemTime::UNIX_EPOCH,
        }
    }

    fn info(id: &str, kind: DeviceKind, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new(id),
            kind,
            name: name.to_string(),
            model: String::new(),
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

    #[test]
    fn kind_from_usages_covers_rapoo_mchose_akko_and_empty() {
        // Rapoo VT7 collections include mouse + keyboard + consumer + vendor pages -> Mouse.
        let rapoo_usages = [
            (0x0001, 0x0002),
            (0x0001, 0x0006),
            (0x000C, 0x0001),
            (0x0001, 0x0080),
            (0xFF00, 0x0002),
        ];
        assert_eq!(kind_from_usages(&rapoo_usages, None), DeviceKind::Mouse);

        // MCHOSE V9 PRO with family hint -> Headset (hint also wins over mouse usage).
        let mchose_usages = [
            (0xFF21, 0x0001),
            (0x000C, 0x0001),
            (0x000B, 0x0001),
            (0xFF90, 0x0001),
        ];
        assert_eq!(
            kind_from_usages(&mchose_usages, Some(DeviceKind::Headset)),
            DeviceKind::Headset
        );
        assert_eq!(
            kind_from_usages(&[(0x0001, 0x0002)], Some(DeviceKind::Headset)),
            DeviceKind::Headset
        );

        // Akko keyboard exposing both keyboard and mouse collections -> Mouse wins over keyboard.
        let akko_usages = [(0x0001, 0x0006), (0x0001, 0x0002)];
        assert_eq!(kind_from_usages(&akko_usages, None), DeviceKind::Mouse);

        // Telephony without hint -> Headset; keyboard alone -> Keyboard; empty -> Other.
        assert_eq!(
            kind_from_usages(&[(0x000B, 0x0005)], None),
            DeviceKind::Headset
        );
        assert_eq!(
            kind_from_usages(&[(0x0001, 0x0006)], None),
            DeviceKind::Keyboard
        );
        assert_eq!(kind_from_usages(&[], None), DeviceKind::Other);
    }

    #[test]
    fn display_order_sorts_by_kind_name_and_id() {
        let mut items = vec![
            info("id-z", DeviceKind::Other, "z"),
            info("id-b", DeviceKind::Mouse, "b"),
            info("id-a", DeviceKind::Headset, "a"),
            info("id-a2", DeviceKind::Mouse, "A2"),
        ];
        items.sort_by(display_order);

        let names: Vec<_> = items.iter().map(|d| (d.kind, d.name.as_str())).collect();
        assert_eq!(
            names,
            vec![
                (DeviceKind::Headset, "a"),
                (DeviceKind::Mouse, "A2"),
                (DeviceKind::Mouse, "b"),
                (DeviceKind::Other, "z"),
            ]
        );

        // Keyboard sits between Mouse and Other, and ties on kind+name break by id.
        let mut with_ties = vec![
            info("id-2", DeviceKind::Keyboard, "Key"),
            info("id-1", DeviceKind::Keyboard, "key"),
            info("id-o", DeviceKind::Other, "a"),
            info("id-m", DeviceKind::Mouse, "z"),
        ];
        with_ties.sort_by(display_order);
        let ids: Vec<_> = with_ties.iter().map(|d| d.id.0.as_ref()).collect();
        assert_eq!(ids, vec!["id-m", "id-1", "id-2", "id-o"]);
    }
}
