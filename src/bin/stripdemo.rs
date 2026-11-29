//! Standalone visual demo for the taskbar strip window (Task 8 / Section C).
//!
//! Usage:
//!   cargo run --bin stripdemo [-- --theme light|dark] [--seconds N] [--set1-only] [--compact]

use std::time::SystemTime;

use barhub::model::{BatteryReading, BatteryState, DeviceId, DeviceKind};
use barhub::strip_text::{strip_item, StripItem};
use barhub::taskbar::geometry::{strip_rect, Rect};
use barhub::taskbar::strip_window::{StripWindow, WM_APP_STRIP_CLICK};
use barhub::taskbar::theme::{current_theme, Theme};

use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowExW, FindWindowW,
    GetMessageW, GetWindowRect, KillTimer, PostQuitMessage, RegisterClassW, SetTimer,
    TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_TIMER, WNDCLASSW,
};

const TIMER_PHASE: usize = 1;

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

struct DemoArgs {
    theme_override: Option<Theme>,
    seconds: u32,
    set1_only: bool,
    compact: bool,
}

fn parse_args() -> DemoArgs {
    let mut args = std::env::args().skip(1);
    let mut out = DemoArgs {
        theme_override: None,
        seconds: 20,
        set1_only: false,
        compact: false,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--theme" => {
                if let Some(val) = args.next() {
                    out.theme_override = match val.to_ascii_lowercase().as_str() {
                        "light" => Some(Theme::Light),
                        "dark" => Some(Theme::Dark),
                        other => panic!("unknown --theme value: {other}"),
                    };
                }
            }
            "--seconds" => {
                if let Some(val) = args.next() {
                    out.seconds = val.parse().expect("--seconds must be a positive integer");
                }
            }
            "--set1-only" => out.set1_only = true,
            "--compact" => out.compact = true,
            other => eprintln!("ignoring unknown argument: {other}"),
        }
    }
    out
}

fn reading(device: barhub::model::DeviceId, percent: Option<u8>, state: BatteryState) -> BatteryReading {
    BatteryReading {
        device,
        percent,
        state,
        at: SystemTime::UNIX_EPOCH,
    }
}

fn first_set() -> (Vec<StripItem>, &'static str) {
    let headset = DeviceId::new("hid:mchose:291D:385D");
    let mouse = DeviceId::new("hid:rapoo:24AE:1413");
    let items = vec![
        strip_item(DeviceKind::Headset, Some(&reading(headset, Some(30), BatteryState::Discharging))),
        strip_item(DeviceKind::Mouse, Some(&reading(mouse, Some(93), BatteryState::Discharging))),
    ];
    let tip = "Fone · MCHOSE V9 PRO · 30% · descarregando\nMouse · Rapoo · 93% · descarregando";
    (items, tip)
}

fn second_set() -> (Vec<StripItem>, &'static str) {
    let headset = DeviceId::new("hid:mchose:291D:385D");
    let mouse = DeviceId::new("hid:rapoo:24AE:1413");
    let items = vec![
        strip_item(DeviceKind::Headset, Some(&reading(headset, Some(12), BatteryState::Discharging))),
        strip_item(DeviceKind::Mouse, Some(&reading(mouse, None, BatteryState::Disconnected))),
    ];
    let tip = "Fone · MCHOSE V9 PRO · 12% · descarregando\nMouse · Rapoo · — · desconectado";
    (items, tip)
}

fn find_taskbar_and_tray() -> std::result::Result<(HWND, Rect, i32, u32), String> {
    unsafe {
        let taskbar_hwnd = FindWindowW(w!("Shell_TrayWnd"), None)
            .map_err(|e| format!("FindWindowW(Shell_TrayWnd) failed: {e}"))?;
        let tray_hwnd = FindWindowExW(Some(taskbar_hwnd), None, w!("TrayNotifyWnd"), None)
            .map_err(|e| format!("FindWindowExW(TrayNotifyWnd) failed: {e}"))?;

        let mut tb_rect = RECT::default();
        GetWindowRect(taskbar_hwnd, &mut tb_rect)
            .map_err(|e| format!("GetWindowRect(Shell_TrayWnd) failed: {e}"))?;

        let mut tray_rect = RECT::default();
        GetWindowRect(tray_hwnd, &mut tray_rect)
            .map_err(|e| format!("GetWindowRect(TrayNotifyWnd) failed: {e}"))?;

        let dpi = match GetDpiForWindow(taskbar_hwnd) {
            0 => 96,
            d => d,
        };

        let taskbar = Rect {
            left: tb_rect.left,
            top: tb_rect.top,
            right: tb_rect.right,
            bottom: tb_rect.bottom,
        };
        let tray_left = tray_rect.left - tb_rect.left;
        Ok((taskbar_hwnd, taskbar, tray_left, dpi))
    }
}

unsafe extern "system" fn notify_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_STRIP_CLICK => {
            let button = if wparam.0 == 0 { "left" } else { "right" };
            let x = (lparam.0 & 0xFFFF) as i16;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16;
            println!("strip click: button={button} screen=({x}, {y})");
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_notify_window() -> Result<OwnedHwnd> {
    unsafe {
        let hinstance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class_name = w!("barHubStripDemoNotify");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(notify_wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!(""),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            None,
        )?;
        Ok(OwnedHwnd(hwnd))
    }
}

fn show_set(
    strip: &mut StripWindow,
    taskbar: Rect,
    tray_left: i32,
    dpi: u32,
    theme: Theme,
    compact: bool,
    items: &[StripItem],
    tooltip: &str,
    label: &str,
) {
    let (full_w, compact_w) = strip.measure(items, dpi);
    let width = if compact { compact_w } else { full_w };
    let rect = strip_rect(taskbar, tray_left, width, dpi);
    println!(
        "{label}: theme={theme:?} compact={compact} full_w={full_w} compact_w={compact_w} strip_rect={rect:?}"
    );
    strip.show(rect, items, compact, theme, dpi);
    strip.set_tooltip(tooltip);
}

fn run() -> std::result::Result<(), String> {
    let args = parse_args();

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let detected_theme = current_theme();
    let theme = args.theme_override.unwrap_or(detected_theme);

    let (taskbar_hwnd, taskbar, tray_left, dpi) = find_taskbar_and_tray()?;
    println!(
        "taskbar={taskbar:?} ({}x{}) tray_left={tray_left} dpi={dpi} detected_theme={detected_theme:?} active_theme={theme:?}",
        taskbar.width(),
        taskbar.height()
    );

    let notify = create_notify_window().map_err(|e| format!("create_notify_window failed: {e}"))?;
    // StripWindow's Drop destroys the child window on exit or panic.
    let mut strip = StripWindow::create(taskbar_hwnd, notify.0)
        .map_err(|e| format!("StripWindow::create failed: {e}"))?;

    let (set1_items, set1_tip) = first_set();
    show_set(
        &mut strip,
        taskbar,
        tray_left,
        dpi,
        theme,
        args.compact,
        &set1_items,
        set1_tip,
        "set1",
    );

    let mut phase: u8 = 1;
    let phase_ms = args.seconds.saturating_mul(1000).max(1000);
    unsafe {
        if SetTimer(Some(notify.0), TIMER_PHASE, phase_ms, None) == 0 {
            return Err(format!("SetTimer failed: {}", Error::from_thread()));
        }
    }

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        if msg.hwnd == notify.0 && msg.message == WM_TIMER && msg.wParam.0 == TIMER_PHASE {
            if phase == 1 && !args.set1_only {
                phase = 2;
                let (set2_items, set2_tip) = second_set();
                show_set(
                    &mut strip,
                    taskbar,
                    tray_left,
                    dpi,
                    theme,
                    args.compact,
                    &set2_items,
                    set2_tip,
                    "set2",
                );
            } else {
                unsafe {
                    let _ = KillTimer(Some(notify.0), TIMER_PHASE);
                    PostQuitMessage(0);
                }
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Explicit drop happens here (and automatically on unwind/panic).
    drop(strip);
    drop(notify);
    println!("stripdemo exited cleanly");
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("stripdemo error: {e}");
        std::process::exit(1);
    }
}
