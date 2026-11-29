//! Application state and Win32 UI-thread message loop.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc, Arc};

use windows::core::{w, Error, PCWSTR, Result};
use windows::Win32::Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID;
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetParent, GetWindowLongPtrW, GetWindowLongW,
    IsWindow, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW, RegisterDeviceNotificationW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TrackPopupMenu,
    TranslateMessage, UnregisterClassW, UnregisterDeviceNotification, DBT_DEVICEARRIVAL,
    DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_DEVICEINTERFACE, DEVICE_NOTIFY_WINDOW_HANDLE,
    DEV_BROADCAST_DEVICEINTERFACE_W, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, GWLP_USERDATA,
    GWL_STYLE, HDEVNOTIFY, MF_STRING, MSG, OBJID_WINDOW, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINEVENT_OUTOFCONTEXT, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
    WM_DESTROY, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_CHILD, WS_OVERLAPPED,
};

use crate::fallback_tray::{FallbackTray, WM_APP_TRAY};
use crate::logging;
use crate::model::{self, BatteryReading, BatteryState, DeviceId, DeviceInfo};
use crate::readers::{self, ReaderCtx, ReaderMsg, RescanSignal};
use crate::single_instance;
use crate::strip_text::{self, StripItem};
use crate::taskbar::free_space;
use crate::taskbar::geometry::{self, Rect, StripMode};
use crate::taskbar::locate::{self, TaskbarInfo};
use crate::taskbar::strip_window::{StripWindow, WM_APP_STRIP_CLICK};
use crate::taskbar::theme::{self, Theme};

/// Posted by reader threads to wake the UI thread when new battery readings are queued.
pub const WM_APP_READING: u32 = WM_APP + 1;

/// Posted by a short-lived UIA worker thread with the measured `free_left` client X coordinate.
///
/// `wparam` carries the measurement generation counter; `lparam` carries the `i32` pixel value
/// or `FREE_SPACE_NONE` (`i32::MIN`) when UIA could not measure.
pub const WM_APP_FREE_SPACE: u32 = WM_APP + 4;

const FREE_SPACE_NONE: isize = i32::MIN as isize;

const MAIN_CLASS_NAME: PCWSTR = w!("barHubMain");
const TIMER_RELAYOUT: usize = 1;
const TIMER_TASKBAR_RETRY: usize = 2;
const RELAYOUT_DEBOUNCE_MS: u32 = 500;
const RELAYOUT_RETRY_BUSY_MS: u32 = 200;
const TASKBAR_RETRY_MS: u32 = 5_000;
const CMD_EXIT: usize = 1001;

// Shared window handles accessed by the WinEventHook callback on the UI thread.
static OWNER_HWND: AtomicIsize = AtomicIsize::new(0);
static STRIP_HWND: AtomicIsize = AtomicIsize::new(0);

/// Pure UI-facing state tracking known devices and their latest merged battery reading.
pub struct State {
    devices: BTreeMap<DeviceId, (DeviceInfo, Option<BatteryReading>)>,
}

impl State {
    /// Create initial state populated with `devices` and no readings yet.
    pub fn new(devices: Vec<DeviceInfo>) -> Self {
        let mut map = BTreeMap::new();
        for info in devices {
            map.insert(info.id.clone(), (info, None));
        }
        Self { devices: map }
    }

    /// Apply an incoming `ReaderMsg` (`Seen` or `Reading`).
    ///
    /// Returns `true` only when the visible strip items or tooltips changed.
    pub fn apply_msg(&mut self, msg: ReaderMsg) -> bool {
        match msg {
            ReaderMsg::Seen(info) => match self.devices.get_mut(&info.id) {
                Some(entry) => {
                    if entry.0 != info {
                        entry.0 = info;
                        true
                    } else {
                        false
                    }
                }
                None => {
                    self.devices.insert(info.id.clone(), (info, None));
                    true
                }
            },
            ReaderMsg::Reading(reading) => self.apply(reading),
        }
    }

    /// Merge `reading` into the corresponding device slot.
    ///
    /// Returns `true` only when the rendered `StripItem` or tooltip text changed.
    pub fn apply(&mut self, reading: BatteryReading) -> bool {
        let Some((info, slot)) = self.devices.get_mut(&reading.device) else {
            return false;
        };

        let old_item = strip_text::strip_item(info.kind, slot.as_ref());
        let old_tip = format_tooltip(info, slot.as_ref());

        let merged = model::merge(slot.as_ref(), reading);
        *slot = Some(merged);

        let new_item = strip_text::strip_item(info.kind, slot.as_ref());
        let new_tip = format_tooltip(info, slot.as_ref());

        old_item != new_item || old_tip != new_tip
    }

    fn ordered_entries(&self) -> Vec<&(DeviceInfo, Option<BatteryReading>)> {
        let mut entries: Vec<_> = self.devices.values().collect();
        entries.sort_by(|(a, _), (b, _)| model::display_order(a, b));
        entries
    }

    /// Return display-ready strip items in `model::display_order`.
    pub fn items(&self) -> Vec<StripItem> {
        self.ordered_entries()
            .into_iter()
            .map(|(info, reading)| strip_text::strip_item(info.kind, reading.as_ref()))
            .collect()
    }

    /// Format the Portuguese tooltip string for display-ordered device index `i`.
    pub fn tooltip_for(&self, i: usize) -> String {
        let ordered = self.ordered_entries();
        let Some((info, reading)) = ordered.get(i) else {
            return String::new();
        };
        format_tooltip(info, reading.as_ref())
    }

    /// Multi-line tooltip combining all devices for the taskbar strip window.
    pub fn combined_tooltip(&self) -> String {
        self.ordered_entries()
            .into_iter()
            .map(|(info, reading)| format_tooltip(info, reading.as_ref()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Build the `(DeviceInfo, StripItem, tooltip)` list expected by `FallbackTray::show`.
    pub fn tray_items(&self) -> Vec<(DeviceInfo, StripItem, String)> {
        self.ordered_entries()
            .into_iter()
            .map(|(info, reading)| {
                let item = strip_text::strip_item(info.kind, reading.as_ref());
                let tip = format_tooltip(info, reading.as_ref());
                (info.clone(), item, tip)
            })
            .collect()
    }
}

fn format_tooltip(info: &DeviceInfo, reading: Option<&BatteryReading>) -> String {
    let percent = match reading.and_then(|r| r.percent) {
        Some(p) => format!("{p}%"),
        None => "—".to_string(),
    };
    let state_word = match reading.map(|r| r.state) {
        Some(BatteryState::Discharging) => "descarregando",
        Some(BatteryState::Charging) => "carregando",
        Some(BatteryState::Full) => "carregado",
        Some(BatteryState::Sleeping) => "dormindo",
        Some(BatteryState::Disconnected) => "desconectado",
        Some(BatteryState::Unknown) | None => "desconhecido",
    };
    if info.model.is_empty() {
        format!("{} · {} · {}", info.name, percent, state_word)
    } else {
        format!("{} · {} · {} · {}", info.name, info.model, percent, state_word)
    }
}

fn encode_free_space(val: Option<i32>) -> LPARAM {
    match val {
        Some(x) if x != i32::MIN => LPARAM(x as isize),
        _ => LPARAM(FREE_SPACE_NONE),
    }
}

fn decode_free_space(lparam: LPARAM) -> Option<i32> {
    if lparam.0 == FREE_SPACE_NONE {
        None
    } else {
        Some(lparam.0 as i32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UiaCompletion {
    accepted: bool,
    rerun: bool,
}

/// Pure coordinator for asynchronous UIA free-space measurements.
///
/// Guarantees at most one background UIA measurement is in flight at any time,
/// ignores stale results using a monotonic generation counter, and coalesces any
/// triggers arriving mid-flight into a single follow-up measurement.
#[derive(Default)]
struct UiaTracker {
    generation: usize,
    in_flight: bool,
    pending: bool,
    cached_free_left: Option<i32>,
}

impl UiaTracker {
    /// Drop cached geometry and invalidate any in-flight measurement (e.g. on `TaskbarCreated`).
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.cached_free_left = None;
        self.pending = false;
    }

    /// Request a measurement. Returns `Some(generation)` to launch immediately,
    /// or `None` if a measurement is already running (marking one follow-up rerun).
    fn request(&mut self) -> Option<usize> {
        if self.in_flight {
            self.pending = true;
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.in_flight = true;
        self.pending = false;
        Some(self.generation)
    }

    /// Roll back `in_flight` if spawning the worker thread failed.
    fn cancel_in_flight(&mut self) {
        self.in_flight = false;
    }

    /// Record completion of a worker measurement for `generation`.
    fn complete(&mut self, generation: usize, measured: Option<i32>) -> UiaCompletion {
        self.in_flight = false;
        let accepted = generation == self.generation;
        if accepted {
            self.cached_free_left = measured;
        }
        let rerun = self.pending;
        self.pending = false;
        UiaCompletion { accepted, rerun }
    }

    /// Return cached `free_left`, or the conservative `fallback_free_left` estimate until UIA reports.
    fn effective_free_left(&self, taskbar: Rect, dpi: u32) -> i32 {
        self.cached_free_left.unwrap_or_else(|| {
            let client_tb = Rect {
                left: 0,
                top: 0,
                right: taskbar.width(),
                bottom: taskbar.height(),
            };
            geometry::fallback_free_left(client_tb, dpi)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RenderedSnapshot {
    mode: StripMode,
    rect: Option<Rect>,
    theme: Theme,
    dpi: u32,
    items: Vec<StripItem>,
    tooltip: String,
}

struct AppRuntime {
    owner: HWND,
    state: State,
    rx: mpsc::Receiver<ReaderMsg>,
    state_dir: PathBuf,
    strip: Option<StripWindow>,
    tray: FallbackTray,
    uia: UiaTracker,
    last_taskbar_hwnd: Option<HWND>,
    last_mode: Option<StripMode>,
    last_rendered: Option<RenderedSnapshot>,
    taskbar_missing: bool,
}

impl AppRuntime {
    fn new(
        owner: HWND,
        devices: Vec<DeviceInfo>,
        rx: mpsc::Receiver<ReaderMsg>,
        state_dir: PathBuf,
    ) -> Self {
        Self {
            owner,
            state: State::new(devices),
            rx,
            state_dir,
            strip: None,
            tray: FallbackTray::new(owner),
            uia: UiaTracker::default(),
            last_taskbar_hwnd: None,
            last_mode: None,
            last_rendered: None,
            taskbar_missing: false,
        }
    }

    fn drain_readings(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.rx.try_recv() {
            if self.state.apply_msg(msg) {
                changed = true;
            }
        }
        changed
    }

    fn on_taskbar_created(&mut self) {
        self.drop_strip();
        self.uia.invalidate();
        self.last_taskbar_hwnd = None;
        self.last_rendered = None;
    }

    fn on_free_space_measured(&mut self, generation: usize, measured: Option<i32>) {
        let completion = self.uia.complete(generation, measured);
        if completion.accepted {
            log::debug!("UIA measurement completed: free_left={measured:?} (gen={generation})");
            self.relayout(completion.rerun);
        } else if completion.rerun {
            self.relayout(true);
        }
    }

    fn drop_strip(&mut self) {
        STRIP_HWND.store(0, Ordering::Relaxed);
        self.strip = None;
    }

    fn shutdown_ui(&mut self) {
        self.tray.hide();
        self.drop_strip();
        self.last_rendered = None;
    }

    fn relayout(&mut self, refresh_uia: bool) {
        let Some(tb) = locate::find_taskbar() else {
            self.handle_taskbar_missing();
            return;
        };

        if self.taskbar_missing {
            self.taskbar_missing = false;
            unsafe {
                let _ = KillTimer(Some(self.owner), TIMER_TASKBAR_RETRY);
            }
            log::info!(
                "Taskbar located: rect={:?} tray_left={} dpi={}",
                tb.taskbar,
                tb.tray_left,
                tb.dpi
            );
        }

        let taskbar_changed = self.last_taskbar_hwnd != Some(tb.taskbar_hwnd);
        let strip_dead = match &self.strip {
            Some(s) => !unsafe { IsWindow(Some(s.hwnd())).as_bool() },
            None => true,
        };

        let mut need_uia = refresh_uia || taskbar_changed;
        if taskbar_changed || strip_dead {
            self.drop_strip();
            if taskbar_changed {
                self.uia.invalidate();
            }
            self.last_taskbar_hwnd = Some(tb.taskbar_hwnd);
            self.last_rendered = None;
            need_uia = true;

            match StripWindow::create(tb.taskbar_hwnd, self.owner) {
                Ok(strip) => {
                    STRIP_HWND.store(strip.hwnd().0 as isize, Ordering::Relaxed);
                    log::info!(
                        "StripWindow created on taskbar (dpi={}, tray_left={})",
                        tb.dpi,
                        tb.tray_left
                    );
                    self.strip = Some(strip);
                }
                Err(e) => {
                    log::error!(
                        "StripWindow::create failed; using fallback tray icons: {e}"
                    );
                }
            }
        }

        // Lay out immediately using cached `free_left` (or conservative fallback on first run)
        // so the UI thread never blocks on UI Automation.
        let free_left = self.uia.effective_free_left(tb.taskbar, tb.dpi);
        let items = self.state.items();
        let tooltip = self.state.combined_tooltip();
        let theme = theme::current_theme();

        if self.strip.is_some() {
            self.apply_strip_or_fallback(&tb, free_left, items, tooltip, theme);
        } else {
            self.apply_fallback_only(&tb, items, tooltip, theme);
        }

        if need_uia {
            let exclude_hwnd = self
                .strip
                .as_ref()
                .map(|s| s.hwnd())
                .unwrap_or_default();
            self.spawn_uia_measurement(&tb, exclude_hwnd);
        }
    }

    fn spawn_uia_measurement(&mut self, tb: &TaskbarInfo, exclude_hwnd: HWND) {
        let Some(generation) = self.uia.request() else {
            return;
        };

        let owner = SendHwnd::from_hwnd(self.owner);
        let taskbar_raw = tb.taskbar_hwnd.0 as isize;
        let exclude_raw = exclude_hwnd.0 as isize;
        let tray_left_screen = tb.tray_left_screen();

        let spawned = std::thread::Builder::new()
            .name("uia-measure".into())
            .spawn(move || {
                let measured = catch_unwind(AssertUnwindSafe(|| {
                    let tb_hwnd = HWND(taskbar_raw as *mut c_void);
                    let ex_hwnd = HWND(exclude_raw as *mut c_void);
                    free_space::last_app_button_right(tb_hwnd, tray_left_screen, ex_hwnd)
                }))
                .unwrap_or_else(|_| {
                    log::error!("Panic caught inside UIA measurement worker");
                    None
                });
                owner.post_free_space(generation, measured);
            });

        if let Err(e) = spawned {
            self.uia.cancel_in_flight();
            log::warn!("Failed to spawn UIA measurement thread: {e}");
        }
    }

    fn apply_strip_or_fallback(
        &mut self,
        tb: &TaskbarInfo,
        free_left: i32,
        items: Vec<StripItem>,
        tooltip: String,
        theme: Theme,
    ) {
        let Some(strip) = self.strip.as_mut() else {
            return;
        };

        let (full_w, compact_w) = strip.measure(&items, tb.dpi);
        let mode = geometry::choose_mode(free_left, tb.tray_left, full_w, compact_w, tb.dpi);

        if self.last_mode != Some(mode) {
            log::info!(
                "Layout mode -> {mode:?} (free_left={free_left}, tray_left={}, full_w={full_w}, compact_w={compact_w}, dpi={}, theme={theme:?})",
                tb.tray_left,
                tb.dpi
            );
            self.last_mode = Some(mode);
        }

        match mode {
            StripMode::Full | StripMode::Compact => {
                let compact = mode == StripMode::Compact;
                let width = if compact { compact_w } else { full_w };
                let rect = geometry::strip_rect(tb.taskbar, tb.tray_left, width, tb.dpi);
                let snapshot = RenderedSnapshot {
                    mode,
                    rect: Some(rect),
                    theme,
                    dpi: tb.dpi,
                    items,
                    tooltip,
                };
                if self.last_rendered.as_ref() == Some(&snapshot) {
                    return;
                }
                strip.show(rect, &snapshot.items, compact, theme, tb.dpi);
                strip.set_tooltip(&snapshot.tooltip);
                self.tray.hide();
                self.last_rendered = Some(snapshot);
            }
            StripMode::Fallback => {
                let snapshot = RenderedSnapshot {
                    mode,
                    rect: None,
                    theme,
                    dpi: tb.dpi,
                    items,
                    tooltip,
                };
                if self.last_rendered.as_ref() == Some(&snapshot) {
                    return;
                }
                strip.hide();
                let tray_items = self.state.tray_items();
                self.tray.show(&tray_items, tb.dpi);
                self.tray.show_pin_hint_once(&self.state_dir);
                self.last_rendered = Some(snapshot);
            }
        }
    }

    fn apply_fallback_only(
        &mut self,
        tb: &TaskbarInfo,
        items: Vec<StripItem>,
        tooltip: String,
        theme: Theme,
    ) {
        let mode = StripMode::Fallback;
        if self.last_mode != Some(mode) {
            log::info!("Layout mode -> Fallback (strip unavailable, dpi={})", tb.dpi);
            self.last_mode = Some(mode);
        }
        let snapshot = RenderedSnapshot {
            mode,
            rect: None,
            theme,
            dpi: tb.dpi,
            items,
            tooltip,
        };
        if self.last_rendered.as_ref() == Some(&snapshot) {
            return;
        }
        let tray_items = self.state.tray_items();
        self.tray.show(&tray_items, tb.dpi);
        self.tray.show_pin_hint_once(&self.state_dir);
        self.last_rendered = Some(snapshot);
    }

    fn handle_taskbar_missing(&mut self) {
        self.drop_strip();
        self.tray.hide();
        self.uia.invalidate();
        self.last_taskbar_hwnd = None;
        self.last_mode = None;
        self.last_rendered = None;

        if !self.taskbar_missing {
            self.taskbar_missing = true;
            log::warn!(
                "Taskbar (Shell_TrayWnd) not found; staying alive and retrying on TaskbarCreated or every {} s",
                TASKBAR_RETRY_MS / 1000
            );
            unsafe {
                let _ = SetTimer(
                    Some(self.owner),
                    TIMER_TASKBAR_RETRY,
                    TASKBAR_RETRY_MS,
                    None,
                );
            }
        }
    }
}

struct WindowContext {
    rescan: RescanSignal,
    stop: Arc<AtomicBool>,
    taskbar_created_msg: u32,
    runtime: RefCell<AppRuntime>,
}

/// Small `Send + Sync` wrapper for posting messages to the hidden owner `HWND` from reader threads.
#[derive(Clone, Copy)]
struct SendHwnd(isize);

impl SendHwnd {
    fn from_hwnd(hwnd: HWND) -> Self {
        Self(hwnd.0 as isize)
    }

    fn post_reading(self) {
        let hwnd = HWND(self.0 as *mut c_void);
        if !hwnd.is_invalid() {
            // SAFETY: `PostMessageW` is thread-safe and ignores invalid handles safely.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_READING, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn post_free_space(self, generation: usize, measured: Option<i32>) {
        let hwnd = HWND(self.0 as *mut c_void);
        if !hwnd.is_invalid() {
            // SAFETY: `PostMessageW` is thread-safe and ignores invalid handles safely.
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_APP_FREE_SPACE,
                    WPARAM(generation),
                    encode_free_space(measured),
                );
            }
        }
    }
}

/// Run the barHub application on the current thread until the user chooses `Sair`.
pub fn run() -> Result<()> {
    let Some(_instance_guard) = single_instance::acquire() else {
        return Ok(());
    };

    let state_dir = logging::default_state_dir();
    let _ = std::fs::create_dir_all(&state_dir);
    logging::init(&state_dir);
    log::info!(
        "barHub starting (pid={}, state_dir={})",
        std::process::id(),
        state_dir.display()
    );

    // Fallback DPI awareness call in case the executable is built without an embedded manifest.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let hinstance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    register_main_class(hinstance)?;

    let owner = create_owner_window(hinstance)?;
    OWNER_HWND.store(owner.0 as isize, Ordering::Relaxed);

    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let dev_notify = register_hid_notifications(owner);
    let win_event_hook = install_window_event_hook();

    let (tx, rx) = mpsc::channel();
    let rescan = RescanSignal::new();
    let stop = Arc::new(AtomicBool::new(false));
    let send_hwnd = SendHwnd::from_hwnd(owner);

    let reader_ctx = ReaderCtx {
        tx,
        notify: Arc::new(move || send_hwnd.post_reading()),
        rescan: rescan.clone(),
        stop: Arc::clone(&stop),
    };

    let devices = readers::all_devices();
    let runtime = AppRuntime::new(owner, devices, rx, state_dir);
    let ctx = Box::new(WindowContext {
        rescan: rescan.clone(),
        stop: Arc::clone(&stop),
        taskbar_created_msg,
        runtime: RefCell::new(runtime),
    });
    let ctx_ptr = Box::into_raw(ctx);

    unsafe {
        SetWindowLongPtrW(owner, GWLP_USERDATA, ctx_ptr as isize);
    }

    let reader_handles = readers::spawn_all(reader_ctx);

    // Perform the initial taskbar lookup & layout immediately.
    {
        // SAFETY: `ctx_ptr` is uniquely owned by this function and valid until cleanup below.
        let ctx_ref = unsafe { &*ctx_ptr };
        if let Ok(mut rt) = ctx_ref.runtime.try_borrow_mut() {
            rt.relayout(true);
        }
    }

    // Standard Win32 message loop.
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            if ret.0 == -1 {
                log::error!("GetMessageW failed: {}", Error::from_thread());
            }
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Graceful teardown.
    stop.store(true, Ordering::Relaxed);
    rescan.notify();

    if let Some(hook) = win_event_hook {
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
    if let Some(notify) = dev_notify {
        unsafe {
            let _ = UnregisterDeviceNotification(notify);
        }
    }

    unsafe {
        let _ = KillTimer(Some(owner), TIMER_RELAYOUT);
        let _ = KillTimer(Some(owner), TIMER_TASKBAR_RETRY);
        SetWindowLongPtrW(owner, GWLP_USERDATA, 0);
    }
    OWNER_HWND.store(0, Ordering::Relaxed);
    STRIP_HWND.store(0, Ordering::Relaxed);

    // Drop WindowContext (and its StripWindow / FallbackTray) before destroying the owner window.
    {
        // SAFETY: `GWLP_USERDATA` has been cleared so no callback can access `ctx_ptr` anymore.
        let boxed = unsafe { Box::from_raw(ctx_ptr) };
        if let Ok(mut rt) = boxed.runtime.try_borrow_mut() {
            rt.shutdown_ui();
        }
        drop(boxed);
    }

    unsafe {
        let _ = DestroyWindow(owner);
        let _ = UnregisterClassW(MAIN_CLASS_NAME, Some(hinstance));
    }

    for handle in reader_handles {
        let _ = handle.join();
    }

    log::info!("barHub exited cleanly");
    log::logger().flush();
    Ok(())
}

fn register_main_class(hinstance: HINSTANCE) -> Result<()> {
    let wc = WNDCLASSW {
        lpfnWndProc: Some(main_wnd_proc),
        hInstance: hinstance,
        lpszClassName: MAIN_CLASS_NAME,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        return Err(Error::from_thread());
    }
    Ok(())
}

fn create_owner_window(hinstance: HINSTANCE) -> Result<HWND> {
    // Hidden top-level window (NOT HWND_MESSAGE) so it receives Explorer broadcasts
    // such as TaskbarCreated, WM_SETTINGCHANGE, WM_DISPLAYCHANGE, and WM_DEVICECHANGE.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            MAIN_CLASS_NAME,
            w!("barHub"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
}

fn register_hid_notifications(owner: HWND) -> Option<HDEVNOTIFY> {
    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
        dbcc_reserved: 0,
        dbcc_classguid: GUID_DEVINTERFACE_HID,
        dbcc_name: [0],
    };
    match unsafe {
        RegisterDeviceNotificationW(
            HANDLE(owner.0),
            (&filter as *const DEV_BROADCAST_DEVICEINTERFACE_W).cast::<c_void>(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    } {
        Ok(h) => Some(h),
        Err(e) => {
            log::warn!("RegisterDeviceNotificationW failed: {e}");
            None
        }
    }
}

fn install_window_event_hook() -> Option<HWINEVENTHOOK> {
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_HIDE,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_invalid() {
        log::warn!("SetWinEventHook failed; window show/hide triggers disabled");
        None
    } else {
        Some(hook)
    }
}

fn schedule_relayout(owner: HWND, delay_ms: u32) {
    if !owner.is_invalid() {
        unsafe {
            let _ = SetTimer(Some(owner), TIMER_RELAYOUT, delay_ms, None);
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() {
            return;
        }
        let owner_raw = OWNER_HWND.load(Ordering::Relaxed);
        if owner_raw == 0 {
            return;
        }
        let strip_raw = STRIP_HWND.load(Ordering::Relaxed);
        let hwnd_raw = hwnd.0 as isize;
        if hwnd_raw == owner_raw || (strip_raw != 0 && hwnd_raw == strip_raw) {
            return;
        }

        // Filter to top-level windows only (no parent and not WS_CHILD).
        // SAFETY: Read-only queries on an arbitrary HWND; Win32 handles stale HWNDs safely.
        unsafe {
            if let Ok(parent) = GetParent(hwnd) {
                if !parent.is_invalid() {
                    return;
                }
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_CHILD.0) != 0 {
                return;
            }
        }

        let owner = HWND(owner_raw as *mut c_void);
        schedule_relayout(owner, RELAYOUT_DEBOUNCE_MS);
    }));
    if res.is_err() {
        log::error!("Panic caught inside win_event_proc");
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| {
        handle_main_message(hwnd, msg, wparam, lparam)
    }));
    match res {
        Ok(lresult) => lresult,
        Err(_) => {
            log::error!("Panic caught inside main_wnd_proc (msg=0x{msg:04X})");
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn handle_main_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ctx_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowContext;
    if ctx_ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: `ctx_ptr` points to a live `WindowContext` until `GWLP_USERDATA` is cleared on exit.
    let ctx = unsafe { &*ctx_ptr };

    if ctx.taskbar_created_msg != 0 && msg == ctx.taskbar_created_msg {
        log::info!("Received TaskbarCreated; scheduling strip recreation");
        if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
            rt.on_taskbar_created();
        }
        schedule_relayout(hwnd, RELAYOUT_DEBOUNCE_MS);
        return LRESULT(0);
    }

    match msg {
        WM_APP_READING => {
            if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                if rt.drain_readings() {
                    rt.relayout(false);
                }
            } else {
                // Re-entrant delivery while popup menu is active; retry shortly.
                schedule_relayout(hwnd, RELAYOUT_RETRY_BUSY_MS);
            }
            LRESULT(0)
        }
        WM_APP_FREE_SPACE => {
            if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                rt.on_free_space_measured(wparam.0, decode_free_space(lparam));
            } else {
                // Re-post so `uia_in_flight` is always cleared once the re-entrant call finishes.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_FREE_SPACE, wparam, lparam);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_RELAYOUT {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_RELAYOUT);
                }
                if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                    let _ = rt.drain_readings();
                    rt.relayout(true);
                } else {
                    schedule_relayout(hwnd, RELAYOUT_RETRY_BUSY_MS);
                }
            } else if wparam.0 == TIMER_TASKBAR_RETRY {
                if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                    let _ = rt.drain_readings();
                    rt.relayout(true);
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            schedule_relayout(hwnd, RELAYOUT_DEBOUNCE_MS);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if is_relevant_setting_change(lparam) {
                schedule_relayout(hwnd, RELAYOUT_DEBOUNCE_MS);
            }
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            let event = wparam.0 as u32;
            if event == DBT_DEVICEARRIVAL || event == DBT_DEVICEREMOVECOMPLETE {
                log::info!("HID device change (event=0x{event:04X}); notifying readers to rescan");
                ctx.rescan.notify();
            }
            LRESULT(1)
        }
        WM_APP_STRIP_CLICK => {
            if wparam.0 == 0 {
                log::info!("Left click on strip (panel arrives in M2)");
            } else if wparam.0 == 1 {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if show_exit_menu(hwnd, x, y) {
                    initiate_exit(ctx, hwnd);
                }
            }
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                WM_LBUTTONUP => {
                    log::info!(
                        "Left click on fallback tray icon {} (panel arrives in M2)",
                        wparam.0
                    );
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    let mut pt = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut pt) };
                    if show_exit_menu(hwnd, pt.x, pt.y) {
                        initiate_exit(ctx, hwnd);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            initiate_exit(ctx, hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn initiate_exit(ctx: &WindowContext, owner: HWND) {
    log::info!("Exit requested; shutting down barHub");
    ctx.stop.store(true, Ordering::Relaxed);
    ctx.rescan.notify();
    if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
        rt.shutdown_ui();
    }
    unsafe {
        let _ = KillTimer(Some(owner), TIMER_RELAYOUT);
        let _ = KillTimer(Some(owner), TIMER_TASKBAR_RETRY);
        PostQuitMessage(0);
    }
}

/// Show a minimal right-click popup menu with a single `Sair` item.
/// Returns `true` if the user clicked `Sair`.
fn show_exit_menu(owner: HWND, x: i32, y: i32) -> bool {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            log::warn!("CreatePopupMenu failed");
            return false;
        };

        let append_ok = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Sair")).is_ok();
        if !append_ok {
            let _ = DestroyMenu(menu);
            return false;
        }

        // Standard Win32 pattern so clicking outside the menu dismisses it cleanly.
        let _ = SetForegroundWindow(owner);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            x,
            y,
            Some(0),
            owner,
            None,
        );
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        chosen.0 as usize == CMD_EXIT
    }
}

fn is_relevant_setting_change(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return true;
    }
    // SAFETY: For WM_SETTINGCHANGE, non-null LPARAM is a NUL-terminated UTF-16 setting section name.
    let ptr = lparam.0 as *const u16;
    let mut len = 0usize;
    const MAX_LEN: usize = 128;
    unsafe {
        while len < MAX_LEN && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let name = String::from_utf16_lossy(slice);
        name.eq_ignore_ascii_case("ImmersiveColorSet")
            || name.eq_ignore_ascii_case("TraySettings")
            || name.eq_ignore_ascii_case("UserPreferencesMask")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BatteryReading, BatteryState::*, DeviceId, DeviceKind};
    use crate::readers::{all_devices, ReaderMsg};
    use crate::strip_text::Tone;
    use std::time::SystemTime;

    fn headset_id() -> DeviceId {
        DeviceId::new("hid:mchose:291D:385D")
    }

    fn mouse_id() -> DeviceId {
        DeviceId::new("hid:rapoo:24AE:1413")
    }

    fn r(d: DeviceId, p: Option<u8>, s: BatteryState) -> BatteryReading {
        BatteryReading {
            device: d,
            percent: p,
            state: s,
            at: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn apply_reports_change_only_when_display_changes() {
        let mut s = State::new(all_devices());
        assert!(s.apply(r(headset_id(), Some(30), Discharging)));
        assert!(!s.apply(r(headset_id(), Some(30), Discharging)));
        assert!(s.apply(r(headset_id(), None, Sleeping))); // dims, keeps 30%
        assert_eq!(s.items()[0].text, "30%");
        assert_eq!(s.items()[0].tone, Tone::Dimmed);
    }

    #[test]
    fn items_follow_display_order() {
        let s = State::new(all_devices());
        assert_eq!(s.items().len(), 2);
        assert_eq!(s.items()[0].kind, DeviceKind::Headset);
        assert_eq!(s.items()[1].text, "—");

        let mut dyn_state = State::new(Vec::new());
        let other = DeviceInfo {
            id: DeviceId::new("bt:other"),
            kind: DeviceKind::Other,
            name: "z".to_string(),
            model: String::new(),
        };
        let mouse_b = DeviceInfo {
            id: DeviceId::new("hid:rapoo:24AE:0002"),
            kind: DeviceKind::Mouse,
            name: "b".to_string(),
            model: String::new(),
        };
        let headset_a = DeviceInfo {
            id: DeviceId::new("hid:mchose:291D:0001"),
            kind: DeviceKind::Headset,
            name: "a".to_string(),
            model: String::new(),
        };
        let mouse_a2 = DeviceInfo {
            id: DeviceId::new("hid:rapoo:24AE:0001"),
            kind: DeviceKind::Mouse,
            name: "A2".to_string(),
            model: String::new(),
        };

        assert!(dyn_state.apply_msg(ReaderMsg::Seen(other)));
        assert!(dyn_state.apply_msg(ReaderMsg::Seen(mouse_b)));
        assert!(dyn_state.apply_msg(ReaderMsg::Seen(headset_a.clone())));
        assert!(dyn_state.apply_msg(ReaderMsg::Seen(mouse_a2)));
        // Duplicate Seen does not report change and preserves readings.
        assert!(dyn_state.apply_msg(ReaderMsg::Reading(r(
            headset_a.id.clone(),
            Some(75),
            Discharging
        ))));
        assert!(!dyn_state.apply_msg(ReaderMsg::Seen(headset_a)));

        let items = dyn_state.items();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].kind, DeviceKind::Headset);
        assert_eq!(items[0].text, "75%");
        assert_eq!(items[1].kind, DeviceKind::Mouse);
        assert_eq!(items[2].kind, DeviceKind::Mouse);
        assert_eq!(items[3].kind, DeviceKind::Other);
        assert!(dyn_state.tooltip_for(1).starts_with("A2 "));
        assert!(dyn_state.tooltip_for(2).starts_with("b "));
    }

    #[test]
    fn tooltip_text() {
        let mut s = State::new(all_devices());
        s.apply(r(headset_id(), Some(30), Discharging));
        assert_eq!(
            s.tooltip_for(0),
            "Fone · MCHOSE V9 PRO · 30% · descarregando"
        );
    }

    #[test]
    fn tooltip_covers_all_states_and_missing_percent() {
        let mut s = State::new(all_devices());
        assert_eq!(s.tooltip_for(1), "Mouse · Rapoo · — · desconhecido");

        s.apply(r(headset_id(), Some(50), Charging));
        assert_eq!(s.tooltip_for(0), "Fone · MCHOSE V9 PRO · 50% · carregando");

        s.apply(r(headset_id(), Some(100), Full));
        assert_eq!(s.tooltip_for(0), "Fone · MCHOSE V9 PRO · 100% · carregado");

        s.apply(r(headset_id(), None, Sleeping));
        assert_eq!(s.tooltip_for(0), "Fone · MCHOSE V9 PRO · 100% · dormindo");

        s.apply(r(mouse_id(), None, Disconnected));
        assert_eq!(s.tooltip_for(1), "Mouse · Rapoo · — · desconectado");

        s.apply(r(mouse_id(), Some(42), Unknown));
        assert_eq!(s.tooltip_for(1), "Mouse · Rapoo · 42% · desconhecido");
    }

    #[test]
    fn unknown_device_id_is_ignored() {
        let mut s = State::new(all_devices());
        assert!(!s.apply(r(DeviceId::new("other"), Some(50), Discharging)));
    }

    #[test]
    fn combined_tooltip_and_tray_items_match_state() {
        let mut s = State::new(all_devices());
        s.apply(r(headset_id(), Some(90), Discharging));
        assert_eq!(
            s.combined_tooltip(),
            "Fone · MCHOSE V9 PRO · 90% · descarregando\nMouse · Rapoo · — · desconhecido"
        );
        let tray = s.tray_items();
        assert_eq!(tray.len(), 2);
        assert_eq!(tray[0].0.id, headset_id());
        assert_eq!(tray[0].1.text, "90%");
        assert_eq!(tray[0].2, "Fone · MCHOSE V9 PRO · 90% · descarregando");
        assert_eq!(tray[1].0.id, mouse_id());
        assert_eq!(tray[1].1.text, "—");
    }

    #[test]
    fn free_space_lparam_roundtrips_values_and_none() {
        assert_eq!(decode_free_space(encode_free_space(Some(0))), Some(0));
        assert_eq!(decode_free_space(encode_free_space(Some(1203))), Some(1203));
        assert_eq!(decode_free_space(encode_free_space(Some(-200))), Some(-200));
        assert_eq!(decode_free_space(encode_free_space(None)), None);
        assert_eq!(decode_free_space(encode_free_space(Some(i32::MIN))), None);
    }

    #[test]
    fn uia_tracker_limits_to_one_in_flight_coalesces_and_ignores_stale() {
        let tb = Rect { left: 0, top: 1032, right: 1920, bottom: 1080 };
        let mut t = UiaTracker::default();

        // Uses conservative fallback before any measurement arrives.
        assert_eq!(t.effective_free_left(tb, 96), 1260);

        // First request starts gen 1; concurrent requests coalesce into a single pending rerun.
        let gen1 = t.request().expect("first request starts");
        assert_eq!(t.request(), None);
        assert_eq!(t.request(), None);

        // Completing gen 1 updates cache and asks for one rerun.
        let c1 = t.complete(gen1, Some(1203));
        assert_eq!(c1, UiaCompletion { accepted: true, rerun: true });
        assert_eq!(t.effective_free_left(tb, 96), 1203);

        // Start gen 2, then invalidate (e.g. TaskbarCreated) while gen 2 is in flight.
        let gen2 = t.request().expect("second request starts");
        t.invalidate();
        assert_eq!(t.effective_free_left(tb, 96), 1260);
        // Trigger for new taskbar arrives while gen 2 is still running.
        assert_eq!(t.request(), None);

        // Stale gen 2 completion is ignored, but triggers rerun for the new taskbar.
        let c2 = t.complete(gen2, Some(999));
        assert_eq!(c2, UiaCompletion { accepted: false, rerun: true });
        assert_eq!(t.effective_free_left(tb, 96), 1260);

        // Rerun starts gen 4 and completes cleanly with no further rerun.
        let gen3 = t.request().expect("rerun starts");
        let c3 = t.complete(gen3, Some(1150));
        assert_eq!(c3, UiaCompletion { accepted: true, rerun: false });
        assert_eq!(t.effective_free_left(tb, 96), 1150);
    }
}
