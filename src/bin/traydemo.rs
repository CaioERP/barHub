//! Manual verification demo for `barhub::fallback_tray`.
//!
//! Creates a hidden owner window, adds two fallback tray icons (30 / 93),
//! triggers the one-time pin hint using `%TEMP%\barhub-traydemo`, pumps
//! messages for 20 seconds, then removes the icons and exits.

use std::path::PathBuf;
use std::time::SystemTime;

use barhub::fallback_tray::{FallbackTray, WM_APP_TRAY};
use barhub::model::{BatteryReading, BatteryState, DeviceId, DeviceInfo, DeviceKind};
use barhub::strip_text::strip_item;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer,
    PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage, UnregisterClassW, MSG,
    WINDOW_EX_STYLE, WM_DESTROY, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};

const CLASS_NAME: PCWSTR = w!("barHubTrayDemo");
const TIMER_EXIT_ID: usize = 1;
const DEFAULT_DURATION_SECS: u64 = 20;

struct HiddenWindow {
    hwnd: HWND,
    hinstance: windows::Win32::Foundation::HINSTANCE,
}

impl HiddenWindow {
    fn create() -> windows::core::Result<Self> {
        let hinstance: windows::Win32::Foundation::HINSTANCE =
            unsafe { GetModuleHandleW(None)? }.into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        let atom = unsafe { RegisterClassW(&wc) };
        if atom == 0 {
            return Err(windows::core::Error::from_thread());
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS_NAME,
                w!("barHub traydemo"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )?
        };
        Ok(Self { hwnd, hinstance })
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_EXIT_ID);
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(CLASS_NAME, Some(self.hinstance));
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_TRAY => {
            let uid = wparam.0;
            let event = lparam.0 as u32;
            match event {
                WM_LBUTTONUP => println!("[traydemo] left click on icon uid={uid}"),
                WM_RBUTTONUP => println!("[traydemo] right click on icon uid={uid}"),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_EXIT_ID => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn parse_duration_secs() -> u64 {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--seconds" {
            if let Some(val) = args.next() {
                if let Ok(secs) = val.parse::<u64>() {
                    return secs.max(1);
                }
            }
        }
    }
    DEFAULT_DURATION_SECS
}

fn state_dir() -> PathBuf {
    std::env::temp_dir().join("barhub-traydemo")
}

fn main() -> windows::core::Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let duration_secs = parse_duration_secs();
    let window = HiddenWindow::create()?;
    let dpi = match unsafe { GetDpiForWindow(window.hwnd) } {
        0 => 96,
        d => d,
    };

    let now = SystemTime::now();
    let headset_id = DeviceId::new("hid:mchose:291D:385D");
    let mouse_id = DeviceId::new("hid:rapoo:24AE:1413");
    let headset_info = DeviceInfo {
        id: headset_id.clone(),
        kind: DeviceKind::Headset,
        name: "Fone".to_string(),
        model: "MCHOSE V9 PRO".to_string(),
    };
    let mouse_info = DeviceInfo {
        id: mouse_id.clone(),
        kind: DeviceKind::Mouse,
        name: "Mouse".to_string(),
        model: "Rapoo".to_string(),
    };
    let headset_reading = BatteryReading {
        device: headset_id,
        percent: Some(30),
        state: BatteryState::Discharging,
        at: now,
    };
    let mouse_reading = BatteryReading {
        device: mouse_id,
        percent: Some(93),
        state: BatteryState::Discharging,
        at: now,
    };

    let items = vec![
        (
            headset_info,
            strip_item(DeviceKind::Headset, Some(&headset_reading)),
            "Fone · MCHOSE V9 PRO · 30% · descarregando".to_string(),
        ),
        (
            mouse_info,
            strip_item(DeviceKind::Mouse, Some(&mouse_reading)),
            "Mouse · Rapoo · 93% · descarregando".to_string(),
        ),
    ];

    let dir = state_dir();
    let marker = dir.join("pin_hint_shown");
    let had_marker_before = marker.exists();

    let mut tray = FallbackTray::new(window.hwnd);
    tray.show(&items, dpi);
    tray.show_pin_hint_once(&dir);

    let has_marker_after = marker.exists();
    let hint_sent = !had_marker_before && has_marker_after;

    println!("traydemo started: dpi={dpi}, duration={duration_secs}s");
    println!("  icon[0]: 30 -> {}", items[0].2);
    println!("  icon[1]: 93 -> {}", items[1].2);
    println!(
        "  state_dir={} marker_before={had_marker_before} marker_after={has_marker_after} balloon_sent={hint_sent}",
        dir.display()
    );

    unsafe {
        SetTimer(
            Some(window.hwnd),
            TIMER_EXIT_ID,
            (duration_secs * 1000) as u32,
            None,
        );
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    tray.hide();
    println!("traydemo finished: icons removed.");
    Ok(())
}
