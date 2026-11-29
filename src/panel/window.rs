//! Borderless Win32 popup window hosting the quick-settings panel.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Once;

use windows::core::{w, PCWSTR, Result};
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN,
    VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW, PostMessageW,
    RegisterClassW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, SPI_GETWORKAREA,
    SWP_NOACTIVATE, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WA_INACTIVE, WM_ACTIVATE,
    WM_APP, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WNDCLASSW,
    WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::panel::layout::{self, Layout};
use crate::panel::model::{PanelAction, PanelModel};
use crate::panel::render::{InteractionState, PanelRenderer};
use crate::taskbar::geometry::Rect;
use crate::taskbar::theme::Theme;

/// Posted to `owner` when the user activates a tile or media control (`wparam = PanelAction::to_wparam`).
pub const WM_APP_PANEL_ACTION: u32 = WM_APP + 5;

/// Posted to `owner` when the panel loses focus or Esc is pressed; the owner closes the panel.
///
/// `wparam` is [`PANEL_CLOSE_ESC`] for Esc or [`PANEL_CLOSE_DEACTIVATE`] for deactivation.
pub const WM_APP_PANEL_CLOSED: u32 = WM_APP + 6;

/// `WM_APP_PANEL_CLOSED` `wparam` value when the user pressed Esc.
pub const PANEL_CLOSE_ESC: usize = 0;

/// `WM_APP_PANEL_CLOSED` `wparam` value when the panel lost activation (`WA_INACTIVE`).
pub const PANEL_CLOSE_DEACTIVATE: usize = 1;

const CLASS_NAME: PCWSTR = w!("barHubPanel");

static REGISTER_CLASS: Once = Once::new();

struct PanelState {
    hwnd: HWND,
    owner: HWND,
    anchor_right: i32,
    taskbar_top: i32,
    work: Rect,
    theme: Theme,
    dpi: u32,
    model: PanelModel,
    layout: Layout,
    interaction: InteractionState,
    renderer: Option<PanelRenderer>,
    tracking_mouse: bool,
    armed: bool,
    close_posted: bool,
}

impl PanelState {
    fn render(&mut self) {
        if let Some(renderer) = self.renderer.as_ref() {
            match renderer.draw(&self.model, &self.layout, self.interaction) {
                Ok(()) => return,
                Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                    log::warn!("panel render target lost; recreating software target");
                }
                Err(e) => {
                    log::error!("PanelRenderer::draw failed: {e}");
                    return;
                }
            }
        }

        // Recreate render target once after device/target loss.
        self.renderer = None;
        match PanelRenderer::new(self.hwnd, self.layout.size, self.theme, self.dpi) {
            Ok(renderer) => {
                if let Err(e) = renderer.draw(&self.model, &self.layout, self.interaction) {
                    log::error!("PanelRenderer::draw failed after recreate: {e}");
                }
                self.renderer = Some(renderer);
            }
            Err(e) => {
                log::error!("PanelRenderer recreate failed: {e}");
            }
        }
    }

    fn post_action(&self, action: PanelAction) {
        unsafe {
            let _ = PostMessageW(
                Some(self.owner),
                WM_APP_PANEL_ACTION,
                WPARAM(action.to_wparam()),
                LPARAM(0),
            );
        }
    }

    fn post_closed_once(&mut self, reason: usize) {
        if self.close_posted {
            return;
        }
        self.close_posted = true;
        unsafe {
            let _ = PostMessageW(
                Some(self.owner),
                WM_APP_PANEL_CLOSED,
                WPARAM(reason),
                LPARAM(0),
            );
        }
    }
}

/// Live popup window hosting the Windows-11-style quick-settings panel.
///
/// Created on open and dropped on close so Direct2D and DirectWrite resources are released
/// completely when the panel is closed.
pub struct PanelWindow {
    hwnd: HWND,
    state_ptr: *mut RefCell<PanelState>,
}

impl PanelWindow {
    /// Create, render, show, and focus the quick-settings panel above `(anchor_right, taskbar_top)`.
    pub fn open(
        owner: HWND,
        anchor_right: i32,
        taskbar_top: i32,
        model: &PanelModel,
        theme: Theme,
        dpi: u32,
    ) -> Result<Self> {
        let dpi = dpi.max(96);
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let hinstance = HINSTANCE(hinstance.0);
        register_window_class(hinstance);

        let work = work_area_for_point(anchor_right, taskbar_top);
        let panel_layout = layout::layout(model, dpi);
        let rect = layout::panel_rect(anchor_right, taskbar_top, panel_layout.size, work, dpi);

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS_NAME,
                w!("barHub"),
                WS_POPUP | WS_CLIPCHILDREN,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                None,
                None,
                Some(hinstance),
                None,
            )?
        };

        apply_dwm_style(hwnd, theme);

        let renderer = match PanelRenderer::new(hwnd, panel_layout.size, theme, dpi) {
            Ok(r) => r,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };

        let state = PanelState {
            hwnd,
            owner,
            anchor_right,
            taskbar_top,
            work,
            theme,
            dpi,
            model: model.clone(),
            layout: panel_layout,
            interaction: InteractionState::default(),
            renderer: Some(renderer),
            tracking_mouse: false,
            armed: false,
            close_posted: false,
        };

        let state_ptr = Box::into_raw(Box::new(RefCell::new(state)));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        }

        // Paint the first frame before showing to avoid an empty flash, then activate and focus.
        {
            let cell = unsafe { &*state_ptr };
            cell.borrow_mut().render();
        }

        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }

        {
            let cell = unsafe { &*state_ptr };
            let mut st = cell.borrow_mut();
            st.armed = true;
            st.render();
        }

        Ok(Self { hwnd, state_ptr })
    }

    /// Update the panel contents, skipping redraws when `model` is unchanged and resizing if needed.
    pub fn update(&mut self, model: &PanelModel) {
        let cell = unsafe { &*self.state_ptr };

        let resize_rect = {
            let mut st = cell.borrow_mut();
            if st.model == *model {
                return;
            }
            st.model = model.clone();
            let new_layout = layout::layout(model, st.dpi);
            let resized = if new_layout.size != st.layout.size {
                Some(layout::panel_rect(
                    st.anchor_right,
                    st.taskbar_top,
                    new_layout.size,
                    st.work,
                    st.dpi,
                ))
            } else {
                None
            };

            // Clear stale keyboard focus / mouse hover if the target became disabled or vanished.
            let valid_actions = layout::focus_order(&new_layout, &st.model);
            if let Some(focused) = st.interaction.focus {
                if !valid_actions.contains(&focused) {
                    st.interaction.focus = None;
                }
            }
            if let Some(hovered) = st.interaction.hover {
                if !valid_actions.contains(&hovered) {
                    st.interaction.hover = None;
                }
            }

            st.layout = new_layout;
            resized
        };

        // Call SetWindowPos outside the RefCell borrow in case Win32 re-enters panel_wnd_proc.
        if let Some(r) = resize_rect {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    r.left,
                    r.top,
                    r.width(),
                    r.height(),
                    SWP_NOACTIVATE,
                );
            }
        }

        let mut st = cell.borrow_mut();
        if resize_rect.is_some() {
            let new_size = st.layout.size;
            if let Some(renderer) = st.renderer.as_mut() {
                if let Err(e) = renderer.resize(new_size) {
                    log::warn!("PanelRenderer::resize failed: {e}");
                    st.renderer = None;
                }
            }
        }
        st.render();
    }

    /// Destroy the panel window and release all Direct2D/DirectWrite resources.
    pub fn close(self) {
        drop(self);
    }

    /// Return the underlying Win32 window handle.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for PanelWindow {
    fn drop(&mut self) {
        unsafe {
            // Detach state first so teardown messages never re-enter PanelState or post close.
            if !self.hwnd.is_invalid() {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            }

            // Release Direct2D/DirectWrite COM objects before destroying the HWND they target.
            if !self.state_ptr.is_null() {
                {
                    let cell = &*self.state_ptr;
                    if let Ok(mut st) = cell.try_borrow_mut() {
                        st.renderer = None;
                    }
                }
            }

            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }

            if !self.state_ptr.is_null() {
                drop(Box::from_raw(self.state_ptr));
                self.state_ptr = std::ptr::null_mut();
            }
        }
    }
}

fn register_window_class(hinstance: HINSTANCE) {
    REGISTER_CLASS.call_once(|| unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(panel_wnd_proc),
            hInstance: hinstance,
            hCursor: cursor,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

fn apply_dwm_style(hwnd: HWND, theme: Theme) {
    unsafe {
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast::<c_void>(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let dark: i32 = i32::from(theme == Theme::Dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast::<c_void>(),
            size_of::<i32>() as u32,
        );

        // Hide DWM's default accent frame so our exact 1 px border renders cleanly while keeping
        // the rounded clip and native drop shadow.
        let no_border = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&no_border as *const u32).cast::<c_void>(),
            size_of::<u32>() as u32,
        );
    }
}

fn work_area_for_point(x: i32, y: i32) -> Rect {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if !monitor.is_invalid() {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                return Rect {
                    left: info.rcWork.left,
                    top: info.rcWork.top,
                    right: info.rcWork.right,
                    bottom: info.rcWork.bottom,
                };
            }
        }

        let mut work = RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            return Rect {
                left: work.left,
                top: work.top,
                right: work.right,
                bottom: work.bottom,
            };
        }
    }

    Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    }
}

fn advance_focus(
    current: Option<PanelAction>,
    order: &[PanelAction],
    backward: bool,
) -> Option<PanelAction> {
    if order.is_empty() {
        return None;
    }
    match current.and_then(|cur| order.iter().position(|a| *a == cur)) {
        None => {
            if backward {
                order.last().copied()
            } else {
                order.first().copied()
            }
        }
        Some(idx) => {
            let len = order.len();
            let next = if backward {
                (idx + len - 1) % len
            } else {
                (idx + 1) % len
            };
            Some(order[next])
        }
    }
}

fn unpack_client_coords(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PanelState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let cell = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.render();
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = unpack_client_coords(lparam);
            let mut need_track = false;
            let mut need_repaint = false;
            if let Ok(mut st) = cell.try_borrow_mut() {
                if !st.tracking_mouse {
                    st.tracking_mouse = true;
                    need_track = true;
                }
                let hit = layout::hit_test(&st.layout, x, y);
                if st.interaction.hover != hit {
                    st.interaction.hover = hit;
                    need_repaint = true;
                }
            }
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            if need_repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let mut need_repaint = false;
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.tracking_mouse = false;
                if st.interaction.hover.take().is_some() {
                    need_repaint = true;
                }
            }
            if need_repaint {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = unpack_client_coords(lparam);
            if let Ok(st) = cell.try_borrow() {
                if let Some(action) = layout::hit_test(&st.layout, x, y) {
                    st.post_action(action);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            if vk == VK_ESCAPE.0 {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.post_closed_once(PANEL_CLOSE_ESC);
                }
                return LRESULT(0);
            }
            if vk == VK_TAB.0 {
                let shift_down = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                let mut need_repaint = false;
                if let Ok(mut st) = cell.try_borrow_mut() {
                    let order = layout::focus_order(&st.layout, &st.model);
                    let next = advance_focus(st.interaction.focus, &order, shift_down);
                    if st.interaction.focus != next {
                        st.interaction.focus = next;
                        need_repaint = true;
                    }
                }
                if need_repaint {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                if let Ok(st) = cell.try_borrow() {
                    if let Some(action) = st.interaction.focus {
                        st.post_action(action);
                    }
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE => {
            let state_flag = (wparam.0 & 0xFFFF) as u32;
            if state_flag == WA_INACTIVE {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    if st.armed {
                        st.post_closed_once(PANEL_CLOSE_DEACTIVATE);
                    }
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DeviceKind;
    use crate::panel::model::{tiles, BatteryRow, MediaView, SystemView, Thumbnail, TileId};
    use crate::strip_text::Tone;
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsWindow, PeekMessageW, SendMessageW, MSG, PM_REMOVE, WINDOW_EX_STYLE,
        WS_OVERLAPPED,
    };

    fn test_model(battery_count: usize) -> PanelModel {
        let mut batteries = Vec::with_capacity(battery_count);
        for i in 0..battery_count {
            batteries.push(BatteryRow {
                kind: if i % 2 == 0 {
                    DeviceKind::Headset
                } else {
                    DeviceKind::Mouse
                },
                name: format!("Device {i}"),
                model: "Test Model".to_string(),
                percent: Some(if i == 0 { 15 } else { 50 }),
                state_text: "descarregando".to_string(),
                tone: if i == 0 { Tone::Low } else { Tone::Normal },
            });
        }
        PanelModel {
            tiles: tiles(Some(false), Some("Fone"), None, false),
            batteries,
            media: Some(MediaView {
                title: "Lofi beats".to_string(),
                subtitle: "Playlist de foco".to_string(),
                position: Some((Duration::from_secs(80), Duration::from_secs(185))),
                playing: true,
                thumbnail: Some(Thumbnail {
                    width: 4,
                    height: 4,
                    bgra_premul: vec![0x80; 4 * 4 * 4],
                }),
            }),
            system: SystemView {
                cpu: Some(14),
                mem_used_gb: 7.8,
                mem_total_gb: 15.9,
                gpu: Some(3),
                cpu_hist: vec![10, 12, 14],
                gpu_hist: vec![2, 3, 3],
            },
        }
    }

    fn drain_owner_messages(owner: HWND) -> Vec<(u32, usize)> {
        let mut out = Vec::new();
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, Some(owner), 0, 0, PM_REMOVE).as_bool() } {
            out.push((msg.message, msg.wParam.0));
        }
        out
    }

    #[test]
    fn focus_cycling_forward_and_backward() {
        let order = [
            PanelAction::Tile(TileId::Mic),
            PanelAction::Tile(TileId::Output),
            PanelAction::MediaPlayPause,
        ];
        assert_eq!(advance_focus(None, &order, false), Some(order[0]));
        assert_eq!(advance_focus(Some(order[0]), &order, false), Some(order[1]));
        assert_eq!(advance_focus(Some(order[2]), &order, false), Some(order[0]));
        assert_eq!(advance_focus(None, &order, true), Some(order[2]));
        assert_eq!(advance_focus(Some(order[0]), &order, true), Some(order[2]));
        assert_eq!(advance_focus(None, &[], false), None);
    }

    #[test]
    fn open_update_resize_esc_and_close_panel_window() {
        unsafe extern "system" fn dummy_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let hinstance = unsafe { HINSTANCE(GetModuleHandleW(None).unwrap().0) };
        let owner_class = w!("barHubPanelTestOwner");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(dummy_proc),
            hInstance: hinstance,
            lpszClassName: owner_class,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                owner_class,
                w!("owner"),
                WS_OVERLAPPED,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinstance),
                None,
            )
            .unwrap()
        };

        let model1 = test_model(1);
        let mut panel = PanelWindow::open(owner, 1200, 728, &model1, Theme::Dark, 96).unwrap();
        let hwnd = panel.hwnd();
        assert!(unsafe { IsWindow(Some(hwnd)).as_bool() });

        let mut r1 = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r1).unwrap() };

        // Identical model is a no-op.
        panel.update(&model1);

        // Adding a battery row grows the window height.
        let model2 = test_model(2);
        panel.update(&model2);
        let mut r2 = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r2).unwrap() };
        assert!(
            (r2.bottom - r2.top) > (r1.bottom - r1.top),
            "expected window height to grow after adding a battery row"
        );

        // Clicking inside tile 0 (Mic, centered around (71, 52)) posts WM_APP_PANEL_ACTION.
        let lparam_tile0 = LPARAM(((52isize) << 16) | 71);
        unsafe {
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(lparam_tile0));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(lparam_tile0));
        }
        let msgs = drain_owner_messages(owner);
        assert!(
            msgs.contains(&(WM_APP_PANEL_ACTION, PanelAction::Tile(TileId::Mic).to_wparam())),
            "expected Mic action from click, got {msgs:?}"
        );

        // Tab + Enter focuses first enabled tile (Mic) and posts its action.
        unsafe {
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_TAB.0 as usize)), Some(LPARAM(0)));
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_RETURN.0 as usize)), Some(LPARAM(0)));
        }
        let msgs = drain_owner_messages(owner);
        assert!(
            msgs.contains(&(WM_APP_PANEL_ACTION, PanelAction::Tile(TileId::Mic).to_wparam())),
            "expected Mic action from Tab+Enter, got {msgs:?}"
        );

        // Pressing Esc posts WM_APP_PANEL_CLOSED to owner without destroying the window itself.
        unsafe {
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_ESCAPE.0 as usize)), Some(LPARAM(0)));
        }
        assert!(unsafe { IsWindow(Some(hwnd)).as_bool() });
        let msgs = drain_owner_messages(owner);
        assert!(
            msgs.contains(&(WM_APP_PANEL_CLOSED, PANEL_CLOSE_ESC)),
            "expected WM_APP_PANEL_CLOSED(ESC) after Esc, got {msgs:?}"
        );

        panel.close();
        assert!(!unsafe { IsWindow(Some(hwnd)).as_bool() });

        // Also exercise Light theme with empty batteries, disabled Mic tile, no media, and WA_INACTIVE.
        let empty_model = PanelModel {
            tiles: tiles(None, None, None, false),
            batteries: vec![],
            media: None,
            system: SystemView::default(),
        };
        let light_panel =
            PanelWindow::open(owner, 1200, 728, &empty_model, Theme::Light, 144).unwrap();
        let light_hwnd = light_panel.hwnd();
        let _ = drain_owner_messages(owner);
        unsafe {
            SendMessageW(
                light_hwnd,
                WM_ACTIVATE,
                Some(WPARAM(WA_INACTIVE as usize)),
                Some(LPARAM(0)),
            );
        }
        let msgs = drain_owner_messages(owner);
        assert!(
            msgs.contains(&(WM_APP_PANEL_CLOSED, PANEL_CLOSE_DEACTIVATE)),
            "expected WM_APP_PANEL_CLOSED(DEACTIVATE) after WA_INACTIVE, got {msgs:?}"
        );
        light_panel.close();
        assert!(!unsafe { IsWindow(Some(light_hwnd)).as_bool() });

        unsafe {
            let _ = DestroyWindow(owner);
        }
    }
}
