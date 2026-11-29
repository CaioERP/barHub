//! Win32 lookup for the primary taskbar and notification tray.

use windows::core::w;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW, GetWindowRect};

use crate::taskbar::geometry::Rect;

/// Geometry and handle of the primary Windows taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskbarInfo {
    /// Handle to `Shell_TrayWnd`.
    pub taskbar_hwnd: HWND,
    /// Bounding rectangle of `Shell_TrayWnd` in screen coordinates.
    pub taskbar: Rect,
    /// Left edge of the notification area (`TrayNotifyWnd`) in taskbar client X coordinates.
    pub tray_left: i32,
    /// DPI of the taskbar window (96 at 100% scale).
    pub dpi: u32,
}

impl TaskbarInfo {
    /// Left edge of the notification area in screen X coordinates.
    pub fn tray_left_screen(&self) -> i32 {
        self.taskbar.left + self.tray_left
    }
}

/// Locates the primary taskbar (`Shell_TrayWnd`) and its notification tray (`TrayNotifyWnd`).
///
/// Returns `None` if Explorer is restarting or either window cannot be queried.
pub fn find_taskbar() -> Option<TaskbarInfo> {
    // SAFETY: Win32 lookup and read-only window queries on valid static UTF-16 class names.
    unsafe {
        let taskbar_hwnd = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
        if taskbar_hwnd.0.is_null() {
            return None;
        }

        let tray_hwnd =
            FindWindowExW(Some(taskbar_hwnd), None, w!("TrayNotifyWnd"), None).ok()?;
        if tray_hwnd.0.is_null() {
            return None;
        }

        let mut tb_rect = RECT::default();
        GetWindowRect(taskbar_hwnd, &mut tb_rect).ok()?;

        let mut tray_rect = RECT::default();
        GetWindowRect(tray_hwnd, &mut tray_rect).ok()?;

        let mut pt = POINT {
            x: tray_rect.left,
            y: tray_rect.top,
        };
        let tray_left = if ScreenToClient(taskbar_hwnd, &mut pt).as_bool() {
            pt.x
        } else {
            tray_rect.left - tb_rect.left
        };

        let raw_dpi = GetDpiForWindow(taskbar_hwnd);
        let dpi = if raw_dpi == 0 { 96 } else { raw_dpi };

        Some(TaskbarInfo {
            taskbar_hwnd,
            taskbar: Rect {
                left: tb_rect.left,
                top: tb_rect.top,
                right: tb_rect.right,
                bottom: tb_rect.bottom,
            },
            tray_left,
            dpi,
        })
    }
}
