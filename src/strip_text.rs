//! Rules converting battery readings into taskbar strip labels and visual tones.

use crate::model::{BatteryReading, BatteryState, DeviceKind};

/// Battery percentages strictly below this threshold render with `Tone::Low`.
pub const LOW_THRESHOLD: u8 = 20;

// Segoe Fluent Icons code points for each device kind.
pub const GLYPH_HEADPHONE: &str = "\u{E7F6}";
pub const GLYPH_MOUSE: &str = "\u{E962}";
pub const GLYPH_KEYBOARD: &str = "\u{E765}";
pub const GLYPH_OTHER: &str = "\u{E83F}";

/// Return the Segoe Fluent Icons glyph corresponding to `kind`.
pub fn device_glyph(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Headset => GLYPH_HEADPHONE,
        DeviceKind::Mouse => GLYPH_MOUSE,
        DeviceKind::Keyboard => GLYPH_KEYBOARD,
        DeviceKind::Other => GLYPH_OTHER,
    }
}

/// Return the pt-BR display word for a device's `BatteryState`.
pub fn state_word(state: BatteryState) -> &'static str {
    match state {
        BatteryState::Discharging => "descarregando",
        BatteryState::Charging => "carregando",
        BatteryState::Full => "carregado",
        BatteryState::Sleeping => "dormindo",
        BatteryState::Disconnected => "desconectado",
        BatteryState::Unknown => "desconhecido",
    }
}

/// Visual emphasis for a battery item in the taskbar strip or fallback tray icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Low,
    Dimmed,
}

/// Display-ready representation of one device in the taskbar strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StripItem {
    pub kind: DeviceKind,
    pub text: String,
    pub tone: Tone,
    pub charging: bool,
}

/// Format a device's optional battery reading into a display-ready `StripItem`.
pub fn strip_item(kind: DeviceKind, reading: Option<&BatteryReading>) -> StripItem {
    let Some(reading) = reading else {
        return StripItem {
            kind,
            text: "—".to_string(),
            tone: Tone::Dimmed,
            charging: false,
        };
    };

    let text = match reading.percent {
        Some(p) => format!("{p}%"),
        None => "—".to_string(),
    };

    let charging = reading.state == BatteryState::Charging;

    let tone = match (reading.state, reading.percent) {
        (BatteryState::Sleeping | BatteryState::Disconnected, _) => Tone::Dimmed,
        (BatteryState::Full, _) => Tone::Normal,
        (BatteryState::Unknown, Some(_)) => Tone::Normal,
        (BatteryState::Unknown, None) => Tone::Dimmed,
        (BatteryState::Discharging | BatteryState::Charging, Some(p)) if p < LOW_THRESHOLD => {
            Tone::Low
        }
        (BatteryState::Discharging | BatteryState::Charging, Some(_)) => Tone::Normal,
        (BatteryState::Discharging | BatteryState::Charging, None) => Tone::Dimmed,
    };

    StripItem {
        kind,
        text,
        tone,
        charging,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BatteryState::*, DeviceId, DeviceKind::*};
    use std::time::SystemTime;

    fn r(p: Option<u8>, s: BatteryState) -> BatteryReading {
        BatteryReading {
            device: DeviceId::new("hid:mchose:291D:385D"),
            percent: p,
            state: s,
            at: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn normal() {
        let i = strip_item(Headset, Some(&r(Some(30), Discharging)));
        assert_eq!(
            (i.text.as_str(), i.tone, i.charging),
            ("30%", Tone::Normal, false)
        );
    }

    #[test]
    fn low_below_20() {
        assert_eq!(
            strip_item(Headset, Some(&r(Some(19), Discharging))).tone,
            Tone::Low
        );
        assert_eq!(
            strip_item(Headset, Some(&r(Some(20), Discharging))).tone,
            Tone::Normal
        );
    }

    #[test]
    fn charging_flag() {
        let i = strip_item(Mouse, Some(&r(Some(50), Charging)));
        assert!(i.charging);
        assert_eq!(i.tone, Tone::Normal);
    }

    #[test]
    fn full_is_normal_and_not_charging() {
        let i = strip_item(Headset, Some(&r(Some(100), Full)));
        assert_eq!(
            (i.text.as_str(), i.tone, i.charging),
            ("100%", Tone::Normal, false)
        );
    }

    #[test]
    fn unknown_with_value_is_normal_and_without_value_is_dimmed_dash() {
        let with_val = strip_item(Headset, Some(&r(Some(45), Unknown)));
        assert_eq!(
            (with_val.text.as_str(), with_val.tone, with_val.charging),
            ("45%", Tone::Normal, false)
        );
        let without_val = strip_item(Headset, Some(&r(None, Unknown)));
        assert_eq!(
            (
                without_val.text.as_str(),
                without_val.tone,
                without_val.charging
            ),
            ("—", Tone::Dimmed, false)
        );
    }

    #[test]
    fn sleeping_is_dimmed_with_value() {
        let i = strip_item(Headset, Some(&r(Some(40), Sleeping)));
        assert_eq!((i.text.as_str(), i.tone), ("40%", Tone::Dimmed));
    }

    #[test]
    fn disconnected_or_none_is_dash() {
        assert_eq!(strip_item(Mouse, None).text, "—");
        assert_eq!(strip_item(Mouse, None).tone, Tone::Dimmed);
        assert_eq!(
            strip_item(Mouse, Some(&r(None, Disconnected))).tone,
            Tone::Dimmed
        );
    }

    #[test]
    fn disconnected_with_last_value_is_dimmed_value() {
        let i = strip_item(Mouse, Some(&r(Some(70), Disconnected)));
        assert_eq!((i.text.as_str(), i.tone), ("70%", Tone::Dimmed));
    }

    #[test]
    fn keyboard_and_other_items_and_glyphs() {
        let kb = strip_item(Keyboard, Some(&r(Some(85), Discharging)));
        assert_eq!(kb.kind, Keyboard);
        assert_eq!(kb.text, "85%");
        assert_eq!(device_glyph(Keyboard), "\u{E765}");

        let other = strip_item(Other, Some(&r(Some(60), Discharging)));
        assert_eq!(other.kind, Other);
        assert_eq!(other.text, "60%");
        assert_eq!(device_glyph(Other), "\u{E83F}");

        assert_eq!(device_glyph(Headset), "\u{E7F6}");
        assert_eq!(device_glyph(Mouse), "\u{E962}");
    }

    #[test]
    fn state_word_covers_all_battery_states() {
        assert_eq!(state_word(Discharging), "descarregando");
        assert_eq!(state_word(Charging), "carregando");
        assert_eq!(state_word(Full), "carregado");
        assert_eq!(state_word(Sleeping), "dormindo");
        assert_eq!(state_word(Disconnected), "desconectado");
        assert_eq!(state_word(Unknown), "desconhecido");
    }
}
