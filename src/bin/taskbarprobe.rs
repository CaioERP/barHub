//! Diagnostic CLI that prints taskbar geometry, UIA free-space measurement, and chevron details.

use std::time::Instant;

use windows::core::w;
use windows::Win32::Foundation::{HWND, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ButtonControlTypeId,
    UIA_ControlTypePropertyId,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetClassNameW, GetWindowRect};

use barhub::taskbar::free_space::last_app_button_right;
use barhub::taskbar::geometry::{choose_mode, fallback_free_left, strip_rect};
use barhub::taskbar::locate::find_taskbar;

fn main() {
    // Ensure physical pixel coordinates match Explorer even on scaled displays.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let Some(info) = find_taskbar() else {
        eprintln!("Could not locate Shell_TrayWnd / TrayNotifyWnd.");
        std::process::exit(1);
    };

    let tray_left_screen = info.tray_left_screen();
    let fallback_left = fallback_free_left(info.taskbar, info.dpi);

    let t0 = Instant::now();
    let uia_right = last_app_button_right(info.taskbar_hwnd, tray_left_screen, HWND::default());
    let uia_elapsed = t0.elapsed();

    println!("TaskbarInfo:");
    println!("  hwnd:               {:?}", info.taskbar_hwnd);
    println!(
        "  taskbar (screen):   left={}, top={}, right={}, bottom={} ({}x{})",
        info.taskbar.left,
        info.taskbar.top,
        info.taskbar.right,
        info.taskbar.bottom,
        info.taskbar.width(),
        info.taskbar.height()
    );
    println!("  tray_left (client): {}", info.tray_left);
    println!("  tray_left (screen): {}", tray_left_screen);
    println!("  dpi:                {}", info.dpi);
    println!();
    println!("Free space:");
    println!("  last_app_button_right (client): {:?}", uia_right);
    println!(
        "  UIA call duration:              {:.2} ms",
        uia_elapsed.as_secs_f64() * 1000.0
    );
    println!("  fallback_free_left:             {}", fallback_left);
    if let Some(free_left) = uia_right {
        let avail_raw = info.tray_left - free_left;
        let sample_mode = choose_mode(free_left, info.tray_left, 150, 100, info.dpi);
        let sample_rect = strip_rect(info.taskbar, info.tray_left, 150, info.dpi);
        println!("  raw gap (tray_left - free_left): {} px", avail_raw);
        println!("  sample mode (full=150, compact=100): {:?}", sample_mode);
        println!("  sample strip_rect (w=150): {:?}", sample_rect);
    }

    println!();
    inspect_children_and_uia(info.taskbar_hwnd);
}

fn looks_like_chevron(auto_id: &str, name: &str) -> bool {
    let id_l = auto_id.to_lowercase();
    let name_l = name.to_lowercase();
    id_l.contains("chevron")
        || id_l.contains("overflow")
        || name_l.contains("hidden")
        || name_l.contains("ocult")
        || name_l.contains("chevron")
        || name_l.contains("divisa")
}

fn inspect_children_and_uia(taskbar_hwnd: HWND) {
    unsafe {
        println!("Direct Win32 children of Shell_TrayWnd:");
        let mut child = HWND::default();
        loop {
            let Ok(next) = FindWindowExW(Some(taskbar_hwnd), Some(child), None, None) else {
                break;
            };
            if next.0.is_null() {
                break;
            }
            child = next;
            let mut buf = [0u16; 128];
            let len = GetClassNameW(child, &mut buf) as usize;
            let cls = String::from_utf16_lossy(&buf[..len]);
            let mut r = RECT::default();
            let _ = GetWindowRect(child, &mut r);
            println!(
                "  {:?} class={:?} rect=({}, {}, {}, {}) ({}x{})",
                child,
                cls,
                r.left,
                r.top,
                r.right,
                r.bottom,
                r.right - r.left,
                r.bottom - r.top
            );
        }

        let mut tray_rect = RECT::default();
        let has_tray = FindWindowExW(Some(taskbar_hwnd), None, w!("TrayNotifyWnd"), None)
            .ok()
            .and_then(|h| GetWindowRect(h, &mut tray_rect).ok().map(|()| tray_rect))
            .is_some();

        if has_tray {
            println!();
            println!(
                "TrayNotifyWnd (screen): left={}, top={}, right={}, bottom={} ({}x{})",
                tray_rect.left,
                tray_rect.top,
                tray_rect.right,
                tray_rect.bottom,
                tray_rect.right - tray_rect.left,
                tray_rect.bottom - tray_rect.top
            );
        }

        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let uninit = hr == S_OK || hr == S_FALSE;
        if !uninit && hr != RPC_E_CHANGED_MODE {
            eprintln!("CoInitializeEx failed: {:?}", hr);
            return;
        }

        let res = (|| -> windows::core::Result<()> {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let root = automation.ElementFromHandle(taskbar_hwnd)?;
            let button_type_id: i32 = UIA_ButtonControlTypeId.0;
            let button_type = VARIANT::from(button_type_id);
            let cond =
                automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &button_type)?;
            let elements = root.FindAll(TreeScope_Descendants, &cond)?;
            let count = elements.Length()?;

            let mut chevron_matches: Vec<(String, String, RECT)> = Vec::new();

            println!();
            println!("UIA Button descendants ({count}):");
            for i in 0..count {
                let Ok(el) = elements.GetElement(i) else {
                    continue;
                };
                let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                let auto_id = el
                    .CurrentAutomationId()
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                let class_name = el
                    .CurrentClassName()
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                let rect = el.CurrentBoundingRectangle().unwrap_or_default();
                let is_chevron = looks_like_chevron(&auto_id, &name);
                if is_chevron {
                    chevron_matches.push((auto_id.clone(), name.clone(), rect));
                }
                let chevron_note = if has_tray
                    && rect.right > rect.left
                    && (rect.left - tray_rect.left).abs() <= 80
                {
                    if rect.left < tray_rect.left {
                        " <-- LEFT OF TrayNotifyWnd"
                    } else if rect.left == tray_rect.left {
                        " <-- MATCHES TrayNotifyWnd.left"
                    } else {
                        " <-- INSIDE TrayNotifyWnd"
                    }
                } else {
                    ""
                };
                println!(
                    "  [{i:02}] rect=({}, {}, {}, {}) w={} | id={:?} | class={:?} | name={:?}{}",
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                    rect.right - rect.left,
                    auto_id,
                    class_name,
                    name,
                    chevron_note
                );
            }

            println!();
            println!("Chevron check:");
            if chevron_matches.is_empty() {
                println!("  No button matched chevron heuristics; inspect the UIA list above.");
            } else {
                for (id, name, r) in &chevron_matches {
                    println!(
                        "  candidate id={:?} name={:?} rect=({}, {}, {}, {}) w={}",
                        id,
                        name,
                        r.left,
                        r.top,
                        r.right,
                        r.bottom,
                        r.right - r.left
                    );
                    if has_tray {
                        let includes = r.left >= tray_rect.left;
                        let delta = tray_rect.left - r.left;
                        println!(
                            "    TrayNotifyWnd.left={} vs chevron.left={} -> TrayNotifyWnd {} chevron (delta={} px)",
                            tray_rect.left,
                            r.left,
                            if includes { "INCLUDES" } else { "EXCLUDES (starts right of)" },
                            delta
                        );
                    }
                }
            }
            Ok(())
        })();

        if let Err(e) = res {
            eprintln!("UIA inspect error: {e}");
        }
        if uninit {
            CoUninitialize();
        }
    }
}
