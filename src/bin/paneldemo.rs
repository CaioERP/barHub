//! Standalone visual demo for the quick-settings panel window (M2 Task 2).
//!
//! Usage:
//!   cargo run --bin paneldemo [-- --theme light|dark]

use std::time::Duration;

use barhub::model::DeviceKind;
use barhub::panel::model::{
    tiles, BatteryRow, MediaView, PanelAction, PanelModel, SystemView, TileId,
};
use barhub::panel::window::{PanelWindow, WM_APP_PANEL_ACTION, WM_APP_PANEL_CLOSED};
use barhub::strip_text::Tone;
use barhub::taskbar::geometry;
use barhub::taskbar::locate;
use barhub::taskbar::theme::{current_theme, Theme};

use windows::core::{w, Result};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, RegisterClassW,
    TranslateMessage, MSG, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
};

struct OwnedHwnd(HWND);

impl Drop for OwnedHwnd {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
            self.0 = HWND::default();
        }
    }
}

struct DemoState {
    mic_muted: bool,
    output_idx: usize,
    pomodoro_running: bool,
    awake: bool,
    playing: bool,
}

impl DemoState {
    fn new() -> Self {
        Self {
            mic_muted: false,
            output_idx: 0,
            pomodoro_running: false,
            awake: false,
            playing: true,
        }
    }

    fn build_model(&self) -> PanelModel {
        const OUTPUTS: [&str; 2] = ["MCHOSE V9 PRO", "Alto-falantes (Realtek)"];
        let output_name = OUTPUTS[self.output_idx % OUTPUTS.len()];
        let pomodoro_left = if self.pomodoro_running {
            Some(Duration::from_secs(24 * 60 + 59))
        } else {
            None
        };

        PanelModel {
            tiles: tiles(
                Some(self.mic_muted),
                Some(output_name),
                pomodoro_left,
                self.awake,
            ),
            batteries: vec![
                BatteryRow {
                    kind: DeviceKind::Headset,
                    name: "Fone".to_string(),
                    model: "MCHOSE V9 PRO".to_string(),
                    percent: Some(30),
                    state_text: "descarregando".to_string(),
                    tone: Tone::Normal,
                },
                BatteryRow {
                    kind: DeviceKind::Mouse,
                    name: "Mouse".to_string(),
                    model: "Rapoo VT7".to_string(),
                    percent: Some(93),
                    state_text: "descarregando".to_string(),
                    tone: Tone::Normal,
                },
            ],
            media: Some(MediaView {
                title: "Lofi beats".to_string(),
                subtitle: "Playlist de foco".to_string(),
                position: Some((Duration::from_secs(80), Duration::from_secs(185))),
                playing: self.playing,
                thumbnail: None,
            }),
            system: SystemView {
                cpu: Some(14),
                mem_used_gb: 7.8,
                mem_total_gb: 15.9,
                gpu: Some(3),
                cpu_hist: vec![8, 12, 18, 15, 22, 19, 14, 11, 16, 13, 15, 14],
                gpu_hist: vec![2, 3, 4, 3, 5, 4, 3, 2, 3, 4, 3, 3],
            },
        }
    }

    fn apply_action(&mut self, action: PanelAction) {
        match action {
            PanelAction::Tile(TileId::Mic) => self.mic_muted = !self.mic_muted,
            PanelAction::Tile(TileId::Output) => self.output_idx = self.output_idx.wrapping_add(1),
            PanelAction::Tile(TileId::Pomodoro) => self.pomodoro_running = !self.pomodoro_running,
            PanelAction::Tile(TileId::Awake) => self.awake = !self.awake,
            PanelAction::Tile(TileId::Capture) => {}
            PanelAction::MediaPlayPause => self.playing = !self.playing,
            PanelAction::MediaPrev | PanelAction::MediaNext | PanelAction::Close => {}
        }
    }
}

fn parse_theme_arg() -> Option<Theme> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--theme" {
            if let Some(val) = args.next() {
                return match val.to_ascii_lowercase().as_str() {
                    "light" => Some(Theme::Light),
                    "dark" => Some(Theme::Dark),
                    other => panic!("unknown --theme value: {other}"),
                };
            }
        } else {
            eprintln!("ignoring unknown argument: {arg}");
        }
    }
    None
}

unsafe extern "system" fn owner_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_owner_window() -> Result<OwnedHwnd> {
    let hinstance = unsafe { HINSTANCE(GetModuleHandleW(None)?.0) };
    let class_name = w!("barHubPanelDemoOwner");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(owner_wnd_proc),
        hInstance: hinstance,
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("barHub paneldemo"),
            WS_OVERLAPPED,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinstance),
            None,
        )?;
        Ok(OwnedHwnd(hwnd))
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let theme = parse_theme_arg().unwrap_or_else(current_theme);
    let owner = create_owner_window().expect("failed to create owner window");

    let (anchor_right, taskbar_top, dpi) = match locate::find_taskbar() {
        Some(tb) => {
            let anchor_right = tb.tray_left_screen() - geometry::scale(2, tb.dpi);
            let taskbar_top = tb.taskbar.top;
            println!(
                "taskbar found: anchor_right={anchor_right}, taskbar_top={taskbar_top}, dpi={}, theme={theme:?}",
                tb.dpi
            );
            (anchor_right, taskbar_top, tb.dpi)
        }
        None => {
            eprintln!("taskbar not found; falling back to (1900, 1032) @ 96 DPI");
            (1900, 1032, 96)
        }
    };

    let mut demo = DemoState::new();
    let model = demo.build_model();
    let mut panel = Some(
        PanelWindow::open(owner.0, anchor_right, taskbar_top, &model, theme, dpi)
            .expect("failed to open PanelWindow"),
    );

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
        if msg.hwnd == owner.0 {
            match msg.message {
                WM_APP_PANEL_ACTION => {
                    if let Some(action) = PanelAction::from_wparam(msg.wParam.0) {
                        println!("PanelAction: {action:?}");
                        demo.apply_action(action);
                        if let Some(p) = panel.as_mut() {
                            p.update(&demo.build_model());
                        }
                    }
                    continue;
                }
                WM_APP_PANEL_CLOSED => {
                    println!("Panel closed");
                    if let Some(p) = panel.take() {
                        p.close();
                    }
                    break;
                }
                _ => {}
            }
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
