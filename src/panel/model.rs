//! Pure view model, builders, actions, and pt-BR formatters for the quick-settings panel.

use std::time::Duration;

use crate::model::{self, BatteryReading, BatteryState, DeviceInfo, DeviceKind};
use crate::strip_text::{self, Tone};

/// Identifiers for the five quick-settings tiles in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TileId {
    Mic,
    Output,
    Pomodoro,
    Awake,
    Capture,
}

/// Display-ready state for a single quick-settings tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileView {
    pub id: TileId,
    pub label: String,
    pub sublabel: String,
    pub active: bool,
    pub enabled: bool,
}

/// Display-ready battery row in the panel's detailed batteries section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatteryRow {
    pub kind: DeviceKind,
    pub name: String,
    pub model: String,
    pub percent: Option<u8>,
    pub state_text: String,
    pub tone: Tone,
}

/// Premultiplied BGRA thumbnail image ready for Direct2D bitmap upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub bgra_premul: Vec<u8>,
}

/// Display-ready snapshot of the current media playback session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaView {
    pub title: String,
    pub subtitle: String,
    pub position: Option<(Duration, Duration)>,
    pub playing: bool,
    pub thumbnail: Option<Thumbnail>,
}

/// Display-ready CPU, memory, and GPU usage snapshot for the panel footer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemView {
    pub cpu: Option<u8>,
    pub mem_used_gb: f32,
    pub mem_total_gb: f32,
    pub gpu: Option<u8>,
    pub cpu_hist: Vec<u8>,
    pub gpu_hist: Vec<u8>,
}

/// Complete pure view model rendered by the quick-settings panel.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelModel {
    pub tiles: Vec<TileView>,
    pub batteries: Vec<BatteryRow>,
    pub media: Option<MediaView>,
    pub system: SystemView,
}

/// User actions emitted by the panel window to the main UI thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelAction {
    Tile(TileId),
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    Close,
}

impl PanelAction {
    /// Encode this action into a Win32 `WPARAM` value.
    pub fn to_wparam(self) -> usize {
        match self {
            Self::Tile(TileId::Mic) => 1,
            Self::Tile(TileId::Output) => 2,
            Self::Tile(TileId::Pomodoro) => 3,
            Self::Tile(TileId::Awake) => 4,
            Self::Tile(TileId::Capture) => 5,
            Self::MediaPrev => 6,
            Self::MediaPlayPause => 7,
            Self::MediaNext => 8,
            Self::Close => 9,
        }
    }

    /// Decode a Win32 `WPARAM` value back into a `PanelAction`.
    pub fn from_wparam(w: usize) -> Option<Self> {
        match w {
            1 => Some(Self::Tile(TileId::Mic)),
            2 => Some(Self::Tile(TileId::Output)),
            3 => Some(Self::Tile(TileId::Pomodoro)),
            4 => Some(Self::Tile(TileId::Awake)),
            5 => Some(Self::Tile(TileId::Capture)),
            6 => Some(Self::MediaPrev),
            7 => Some(Self::MediaPlayPause),
            8 => Some(Self::MediaNext),
            9 => Some(Self::Close),
            _ => None,
        }
    }
}

/// Build the five quick-settings tiles in fixed order: Mic, Output, Pomodoro, Awake, Capture.
pub fn tiles(
    mic: Option<bool>,
    output_name: Option<&str>,
    pomodoro_left: Option<Duration>,
    awake: bool,
) -> Vec<TileView> {
    let mic_tile = match mic {
        Some(false) => TileView {
            id: TileId::Mic,
            label: "Microfone".to_string(),
            sublabel: "Ligado".to_string(),
            active: true,
            enabled: true,
        },
        Some(true) => TileView {
            id: TileId::Mic,
            label: "Microfone".to_string(),
            sublabel: "Mudo".to_string(),
            active: false,
            enabled: true,
        },
        None => TileView {
            id: TileId::Mic,
            label: "Microfone".to_string(),
            sublabel: "Sem microfone".to_string(),
            active: false,
            enabled: false,
        },
    };

    let output_sublabel = output_name
        .filter(|name| !name.is_empty())
        .unwrap_or("—")
        .to_string();
    let output_tile = TileView {
        id: TileId::Output,
        label: "Saída".to_string(),
        sublabel: output_sublabel,
        active: true,
        enabled: true,
    };

    let pomodoro_tile = match pomodoro_left {
        Some(left) => TileView {
            id: TileId::Pomodoro,
            label: "Pomodoro".to_string(),
            sublabel: fmt_clock(left),
            active: true,
            enabled: true,
        },
        None => TileView {
            id: TileId::Pomodoro,
            label: "Pomodoro".to_string(),
            sublabel: "25 min".to_string(),
            active: false,
            enabled: true,
        },
    };

    let awake_tile = TileView {
        id: TileId::Awake,
        label: "Manter acordado".to_string(),
        sublabel: if awake { "Ligado" } else { "Desligado" }.to_string(),
        active: awake,
        enabled: true,
    };

    let capture_tile = TileView {
        id: TileId::Capture,
        label: "Capturar tela".to_string(),
        sublabel: String::new(),
        active: false,
        enabled: true,
    };

    vec![
        mic_tile,
        output_tile,
        pomodoro_tile,
        awake_tile,
        capture_tile,
    ]
}

/// Build the detailed battery rows for all known devices (including devices hidden from the bar),
/// sorted by `model::display_order` and using the same tone rules as the strip.
pub fn battery_rows(devices: &[(DeviceInfo, Option<BatteryReading>)]) -> Vec<BatteryRow> {
    let mut ordered: Vec<&(DeviceInfo, Option<BatteryReading>)> = devices.iter().collect();
    ordered.sort_by(|(a, _), (b, _)| model::display_order(a, b));

    ordered
        .into_iter()
        .map(|(info, reading)| {
            let state = reading.as_ref().map_or(BatteryState::Unknown, |r| r.state);
            let tone = strip_text::strip_item(info.kind, reading.as_ref()).tone;
            BatteryRow {
                kind: info.kind,
                name: info.name.clone(),
                model: info.model.clone(),
                percent: reading.as_ref().and_then(|r| r.percent),
                state_text: strip_text::state_word(state).to_string(),
                tone,
            }
        })
        .collect()
}

/// Format a duration as `M:SS`, or `H:MM:SS` when at least one hour.
pub fn fmt_clock(d: Duration) -> String {
    let total_secs = d.as_secs();
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// Format memory usage in gigabytes using a pt-BR decimal comma and 1 decimal place.
pub fn fmt_mem(used_gb: f32, total_gb: f32) -> String {
    let used = format!("{used_gb:.1}").replace('.', ",");
    let total = format!("{total_gb:.1}").replace('.', ",");
    format!("{used} / {total} GB")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BatteryState::*, DeviceId, DeviceKind::*};
    use std::collections::HashSet;
    use std::time::SystemTime;

    fn dev(id: &str, kind: DeviceKind, name: &str, model: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new(id),
            kind,
            name: name.to_string(),
            model: model.to_string(),
        }
    }

    fn reading(id: &str, percent: Option<u8>, state: BatteryState) -> BatteryReading {
        BatteryReading {
            device: DeviceId::new(id),
            percent,
            state,
            at: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn tiles_labels_and_states() {
        // Muted mic, named output, running Pomodoro at 24:59, awake on.
        let t = tiles(
            Some(true),
            Some("MCHOSE V9 PRO"),
            Some(Duration::from_secs(1499)),
            true,
        );
        assert_eq!(t.len(), 5);
        assert_eq!(
            t.iter().map(|tile| tile.id).collect::<Vec<_>>(),
            vec![
                TileId::Mic,
                TileId::Output,
                TileId::Pomodoro,
                TileId::Awake,
                TileId::Capture,
            ]
        );

        assert_eq!(t[0].label, "Microfone");
        assert_eq!(t[0].sublabel, "Mudo");
        assert!(!t[0].active);
        assert!(t[0].enabled);

        assert_eq!(t[1].label, "Saída");
        assert_eq!(t[1].sublabel, "MCHOSE V9 PRO");
        assert!(t[1].active);
        assert!(t[1].enabled);

        assert_eq!(t[2].label, "Pomodoro");
        assert_eq!(t[2].sublabel, "24:59");
        assert!(t[2].active);
        assert!(t[2].enabled);

        assert_eq!(t[3].label, "Manter acordado");
        assert_eq!(t[3].sublabel, "Ligado");
        assert!(t[3].active);
        assert!(t[3].enabled);

        assert_eq!(t[4].label, "Capturar tela");
        assert_eq!(t[4].sublabel, "");
        assert!(!t[4].active);
        assert!(t[4].enabled);

        // No mic -> disabled "Sem microfone"; no output -> "—"; Pomodoro idle -> "25 min"; awake off.
        let t_none = tiles(None, None, None, false);
        assert_eq!(t_none[0].sublabel, "Sem microfone");
        assert!(!t_none[0].active);
        assert!(!t_none[0].enabled);

        assert_eq!(t_none[1].sublabel, "—");
        assert!(t_none[1].active);

        assert_eq!(t_none[2].sublabel, "25 min");
        assert!(!t_none[2].active);

        assert_eq!(t_none[3].sublabel, "Desligado");
        assert!(!t_none[3].active);

        // Live (unmuted) mic -> active "Ligado".
        let t_live = tiles(Some(false), Some(""), None, false);
        assert_eq!(t_live[0].sublabel, "Ligado");
        assert!(t_live[0].active);
        assert!(t_live[0].enabled);
        assert_eq!(t_live[1].sublabel, "—");
    }

    #[test]
    fn fmt_clock_cases() {
        assert_eq!(fmt_clock(Duration::from_secs(185)), "3:05");
        assert_eq!(fmt_clock(Duration::from_secs(3723)), "1:02:03");
        assert_eq!(fmt_clock(Duration::from_secs(0)), "0:00");
        assert_eq!(fmt_clock(Duration::from_secs(3600)), "1:00:00");
    }

    #[test]
    fn fmt_mem_comma() {
        assert_eq!(fmt_mem(7.84, 15.9), "7,8 / 15,9 GB");
    }

    #[test]
    fn action_wparam_roundtrip() {
        let all = [
            PanelAction::Tile(TileId::Mic),
            PanelAction::Tile(TileId::Output),
            PanelAction::Tile(TileId::Pomodoro),
            PanelAction::Tile(TileId::Awake),
            PanelAction::Tile(TileId::Capture),
            PanelAction::MediaPrev,
            PanelAction::MediaPlayPause,
            PanelAction::MediaNext,
            PanelAction::Close,
        ];

        let mut seen = HashSet::new();
        for action in all {
            let w = action.to_wparam();
            assert!(seen.insert(w), "duplicate wparam {w} for {action:?}");
            assert_eq!(PanelAction::from_wparam(w), Some(action));
        }

        assert_eq!(PanelAction::from_wparam(0), None);
        assert_eq!(PanelAction::from_wparam(999), None);
    }

    #[test]
    fn battery_rows_keep_hidden_and_order() {
        let other = dev("bt:pad", Other, "Controle", "8BitDo");
        let mouse_b = dev("hid:rapoo:24AE:1413", Mouse, "Mouse B", "Rapoo VT7");
        let headset = dev("hid:mchose:291D:385D", Headset, "Fone", "MCHOSE V9 PRO");
        let mouse_a = dev("hid:rapoo:24AE:0001", Mouse, "alpha", "Rapoo Mini");
        let kb = dev("bt:kb", Keyboard, "Teclado", "Akko");

        // Supply devices in unsorted order (including ones that may be hidden in the bar).
        let input = vec![
            (other.clone(), None),
            (
                mouse_b.clone(),
                Some(reading("hid:rapoo:24AE:1413", Some(93), Discharging)),
            ),
            (
                headset.clone(),
                Some(reading("hid:mchose:291D:385D", Some(15), Discharging)),
            ),
            (
                mouse_a.clone(),
                Some(reading("hid:rapoo:24AE:0001", Some(40), Sleeping)),
            ),
            (kb.clone(), Some(reading("bt:kb", Some(80), Charging))),
        ];

        let rows = battery_rows(&input);
        assert_eq!(rows.len(), 5);
        assert_eq!(
            rows.iter().map(|r| (r.kind, r.name.as_str())).collect::<Vec<_>>(),
            vec![
                (Headset, "Fone"),
                (Mouse, "alpha"),
                (Mouse, "Mouse B"),
                (Keyboard, "Teclado"),
                (Other, "Controle"),
            ]
        );

        // Headset below 20% -> Tone::Low, discharging.
        assert_eq!(rows[0].model, "MCHOSE V9 PRO");
        assert_eq!(rows[0].percent, Some(15));
        assert_eq!(rows[0].state_text, "descarregando");
        assert_eq!(rows[0].tone, Tone::Low);

        // Sleeping mouse -> Tone::Dimmed, preserves percent.
        assert_eq!(rows[1].percent, Some(40));
        assert_eq!(rows[1].state_text, "dormindo");
        assert_eq!(rows[1].tone, Tone::Dimmed);

        // Discharging mouse at 93% -> Tone::Normal.
        assert_eq!(rows[2].percent, Some(93));
        assert_eq!(rows[2].state_text, "descarregando");
        assert_eq!(rows[2].tone, Tone::Normal);

        // Charging keyboard -> Tone::Normal, "carregando".
        assert_eq!(rows[3].percent, Some(80));
        assert_eq!(rows[3].state_text, "carregando");
        assert_eq!(rows[3].tone, Tone::Normal);

        // Device without reading -> None percent, "desconhecido", Tone::Dimmed.
        assert_eq!(rows[4].percent, None);
        assert_eq!(rows[4].state_text, "desconhecido");
        assert_eq!(rows[4].tone, Tone::Dimmed);
    }
}
