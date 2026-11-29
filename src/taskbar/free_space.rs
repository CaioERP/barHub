//! Free-space measurement between taskbar app buttons and the tray via UI Automation.

use windows::Win32::Foundation::{HWND, POINT, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ButtonControlTypeId,
    UIA_ControlTypePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::taskbar::geometry::Rect;

/// RAII guard that balances `CoInitializeEx` with `CoUninitialize` on drop.
struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    /// Initialize COM as MTA (recommended for UI Automation client worker threads).
    fn init_mta() -> Option<Self> {
        // SAFETY: Standard per-thread COM initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Some(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // COM is already initialized on this thread in another apartment; usable, do not uninit.
            Some(Self {
                should_uninit: false,
            })
        } else {
            None
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches a successful `CoInitializeEx` (S_OK or S_FALSE) on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn is_valid_rect(r: Rect) -> bool {
    r.right > r.left && r.bottom > r.top
}

fn is_inside(inner: Rect, outer: Rect) -> bool {
    inner.left >= outer.left
        && inner.right <= outer.right
        && inner.top >= outer.top
        && inner.bottom <= outer.bottom
}

/// Pure filter over button bounding rectangles (in screen coordinates).
///
/// Keeps non-empty rects whose `right <= tray_left_screen` and that are not inside `exclude_rect`,
/// returning the maximum `right` edge.
fn max_button_right_screen(
    rects: &[Rect],
    tray_left_screen: i32,
    exclude_rect: Option<Rect>,
) -> Option<i32> {
    rects
        .iter()
        .copied()
        .filter(|r| is_valid_rect(*r))
        .filter(|r| r.right <= tray_left_screen)
        .filter(|r| match exclude_rect {
            Some(ex) => !is_inside(*r, ex),
            None => true,
        })
        .map(|r| r.right)
        .max()
}

/// Measures the right edge (in taskbar client X coordinates) of the rightmost taskbar button
/// located to the left of `tray_left_screen`, excluding any element inside `exclude`'s window rect.
///
/// Initializes and releases COM inside the call and caches no UIA objects between calls.
pub fn last_app_button_right(
    taskbar_hwnd: HWND,
    tray_left_screen: i32,
    exclude: HWND,
) -> Option<i32> {
    if taskbar_hwnd.0.is_null() {
        return None;
    }

    // Declare guard first so every COM interface created below is dropped before CoUninitialize.
    let _com = ComGuard::init_mta()?;

    let exclude_rect = if exclude.0.is_null() {
        None
    } else {
        let mut r = RECT::default();
        // SAFETY: `exclude` is non-null; `GetWindowRect` fails safely if the handle is invalid.
        if unsafe { GetWindowRect(exclude, &mut r) }.is_ok() {
            Some(Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            })
        } else {
            None
        }
    };

    let rects = collect_button_rects(taskbar_hwnd)?;
    let max_right_screen = max_button_right_screen(&rects, tray_left_screen, exclude_rect)?;

    // Convert screen X to taskbar client X.
    // SAFETY: Read-only coordinate conversion against `taskbar_hwnd`.
    unsafe {
        let mut pt = POINT {
            x: max_right_screen,
            y: 0,
        };
        if ScreenToClient(taskbar_hwnd, &mut pt).as_bool() {
            Some(pt.x)
        } else {
            let mut tb_rect = RECT::default();
            GetWindowRect(taskbar_hwnd, &mut tb_rect).ok()?;
            Some(max_right_screen - tb_rect.left)
        }
    }
}

fn collect_button_rects(taskbar_hwnd: HWND) -> Option<Vec<Rect>> {
    // SAFETY: COM is initialized by the caller (`ComGuard`); all returned interfaces are RAII-managed.
    unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = automation.ElementFromHandle(taskbar_hwnd).ok()?;

        let button_type_id: i32 = UIA_ButtonControlTypeId.0;
        let button_type = VARIANT::from(button_type_id);
        let condition = automation
            .CreatePropertyCondition(UIA_ControlTypePropertyId, &button_type)
            .ok()?;

        let elements = root.FindAll(TreeScope_Descendants, &condition).ok()?;
        let count = elements.Length().ok()?;

        let mut rects = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
            let Ok(elem) = elements.GetElement(i) else {
                continue;
            };
            let Ok(r) = elem.CurrentBoundingRectangle() else {
                continue;
            };
            rects.push(Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            });
        }
        Some(rects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn picks_rightmost_button_left_of_tray() {
        let buttons = [
            rect(12, 1032, 160, 1080),
            rect(700, 1036, 744, 1076),
            rect(1120, 1036, 1164, 1076),
            rect(1680, 1032, 1712, 1080), // chevron at tray_left
            rect(1750, 1032, 1900, 1080), // clock inside tray
        ];
        assert_eq!(max_button_right_screen(&buttons, 1680, None), Some(1164));
    }

    #[test]
    fn excludes_buttons_inside_exclude_rect() {
        let buttons = [
            rect(700, 1036, 744, 1076),
            rect(1558, 1032, 1678, 1080), // our own strip
        ];
        let exclude = Some(rect(1558, 1032, 1678, 1080));
        assert_eq!(max_button_right_screen(&buttons, 1680, exclude), Some(744));
    }

    #[test]
    fn ignores_empty_rects_and_returns_none_when_empty() {
        let buttons = [
            rect(100, 1032, 100, 1080), // zero width
            rect(1700, 1032, 1750, 1080),
        ];
        assert_eq!(max_button_right_screen(&buttons, 1680, None), None);
    }

    #[test]
    fn includes_button_touching_tray_left_edge() {
        let buttons = [rect(1636, 1036, 1680, 1076)];
        assert_eq!(max_button_right_screen(&buttons, 1680, None), Some(1680));
    }
}
