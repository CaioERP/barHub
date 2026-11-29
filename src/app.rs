//! Application state and Win32 UI-thread message loop.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use windows::core::{w, Error, PCWSTR, Result};
use windows::Win32::Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID;
use windows::Win32::Foundation::{
    HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
    WPARAM,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetParent, GetWindowLongPtrW, GetWindowLongW,
    GetWindowRect, IsWindow, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterDeviceNotificationW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, UnregisterClassW,
    UnregisterDeviceNotification, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE,
    DBT_DEVTYP_DEVICEINTERFACE, DEVICE_NOTIFY_WINDOW_HANDLE, DEV_BROADCAST_DEVICEINTERFACE_W,
    EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, GWLP_USERDATA, GWL_STYLE, HDEVNOTIFY, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, OBJID_WINDOW, SW_SHOWNORMAL, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINEVENT_OUTOFCONTEXT, WM_APP, WM_CLOSE,
    WM_CONTEXTMENU, WM_DESTROY, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONUP,
    WM_NULL, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_CHILD, WS_OVERLAPPED,
};

use crate::device_prefs::{self, Prefs};
use crate::fallback_tray::{FallbackTray, WM_APP_TRAY};
use crate::logging;
use crate::model::{self, BatteryReading, BatteryState, DeviceId, DeviceInfo};
use crate::panel::model::{
    self as panel_model, MediaView, PanelAction, PanelModel, SystemView, TileId,
};
use crate::panel::window::{
    PanelWindow, PANEL_CLOSE_DEACTIVATE, WM_APP_PANEL_ACTION, WM_APP_PANEL_CLOSED,
};
use crate::readers::{self, ReaderCtx, ReaderMsg, RescanSignal};
use crate::services::audio::{self, CycleResult, MicWatch};
use crate::services::awake::KeepAwake;
use crate::services::media::{MediaCommand, MediaService};
use crate::services::notify;
use crate::services::pomodoro::Pomodoro;
use crate::services::system::SystemSampler;
use crate::services::{WM_APP_MEDIA, WM_APP_MIC, WM_APP_SYSTEM};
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
const TIMER_POMODORO_TICK: usize = 3;
const TIMER_POMODORO_END: usize = 4;
const RELAYOUT_DEBOUNCE_MS: u32 = 500;
const RELAYOUT_RETRY_BUSY_MS: u32 = 200;
const TASKBAR_RETRY_MS: u32 = 5_000;
const POMODORO_TICK_MS: u32 = 1_000;
const SYSTEM_SAMPLE_PERIOD: Duration = Duration::from_secs(1);
const DEACTIVATE_REOPEN_GUARD: Duration = Duration::from_millis(300);
const USER_TIMER_MAX_MS: u128 = 0x7FFF_FFFF;
const CMD_EXIT: usize = 1001;
const CMD_AUTOSTART: usize = 1002;
const CMD_DEVICE_BASE: usize = 2000;

// Shared window handles accessed by the WinEventHook callback on the UI thread.
static OWNER_HWND: AtomicIsize = AtomicIsize::new(0);
static STRIP_HWND: AtomicIsize = AtomicIsize::new(0);
static PANEL_HWND: AtomicIsize = AtomicIsize::new(0);

/// Pure UI-facing state tracking known devices, hidden flags, and their latest merged battery reading.
pub struct State {
    devices: BTreeMap<DeviceId, (DeviceInfo, Option<BatteryReading>)>,
    hidden: BTreeSet<DeviceId>,
}

impl State {
    /// Create initial state populated with `devices` and no readings yet.
    pub fn new(devices: Vec<DeviceInfo>) -> Self {
        let mut map = BTreeMap::new();
        for info in devices {
            map.insert(info.id.clone(), (info, None));
        }
        Self {
            devices: map,
            hidden: BTreeSet::new(),
        }
    }

    /// Create initial state from persisted preferences, loading all known devices
    /// with no readings yet (rendered as `"—"`) and preserving hidden flags.
    pub fn from_prefs(prefs: &Prefs) -> Self {
        let mut map = BTreeMap::new();
        let mut hidden = BTreeSet::new();
        for dev in &prefs.known {
            map.insert(dev.id.clone(), (dev.to_device_info(), None));
            if dev.hidden {
                hidden.insert(dev.id.clone());
            }
        }
        Self {
            devices: map,
            hidden,
        }
    }

    /// Mark `id` as hidden or visible in the bar.
    ///
    /// Returns `true` if the hidden state changed for a known device.
    pub fn set_hidden(&mut self, id: &DeviceId, hidden: bool) -> bool {
        let changed = if hidden {
            self.hidden.insert(id.clone())
        } else {
            self.hidden.remove(id)
        };
        changed && self.devices.contains_key(id)
    }

    /// Return whether `id` is currently hidden from the bar.
    pub fn is_hidden(&self, id: &DeviceId) -> bool {
        self.hidden.contains(id)
    }

    /// Return whether any device (visible or hidden) is known in this session.
    pub fn has_any_device(&self) -> bool {
        !self.devices.is_empty()
    }

    /// Apply an incoming `ReaderMsg` (`Seen` or `Reading`).
    ///
    /// Returns `true` only when the visible strip items or tooltips changed.
    pub fn apply_msg(&mut self, msg: ReaderMsg) -> bool {
        match msg {
            ReaderMsg::Seen(info) => {
                let is_hidden = self.hidden.contains(&info.id);
                let updated = match self.devices.get_mut(&info.id) {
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
                };
                updated && !is_hidden
            }
            ReaderMsg::Reading(reading) => self.apply(reading),
        }
    }

    /// Merge `reading` into the corresponding device slot.
    ///
    /// Hidden devices still have their readings merged and retained, but return `false`
    /// so the UI skips unnecessary repaints.
    pub fn apply(&mut self, reading: BatteryReading) -> bool {
        let is_hidden = self.hidden.contains(&reading.device);
        let Some((info, slot)) = self.devices.get_mut(&reading.device) else {
            return false;
        };

        let old_item = strip_text::strip_item(info.kind, slot.as_ref());
        let old_tip = format_tooltip(info, slot.as_ref());

        let merged = model::merge(slot.as_ref(), reading);
        *slot = Some(merged);

        if is_hidden {
            return false;
        }

        let new_item = strip_text::strip_item(info.kind, slot.as_ref());
        let new_tip = format_tooltip(info, slot.as_ref());

        old_item != new_item || old_tip != new_tip
    }

    fn visible_ordered_entries(&self) -> Vec<&(DeviceInfo, Option<BatteryReading>)> {
        let mut entries: Vec<_> = self
            .devices
            .values()
            .filter(|(info, _)| !self.hidden.contains(&info.id))
            .collect();
        entries.sort_by(|(a, _), (b, _)| model::display_order(a, b));
        entries
    }

    /// Return display-ready strip items for visible (non-hidden) devices in `model::display_order`.
    pub fn items(&self) -> Vec<StripItem> {
        self.visible_ordered_entries()
            .into_iter()
            .map(|(info, reading)| strip_text::strip_item(info.kind, reading.as_ref()))
            .collect()
    }

    /// Format the Portuguese tooltip string for display-ordered visible device index `i`.
    pub fn tooltip_for(&self, i: usize) -> String {
        let ordered = self.visible_ordered_entries();
        let Some((info, reading)) = ordered.get(i) else {
            return String::new();
        };
        format_tooltip(info, reading.as_ref())
    }

    /// Multi-line tooltip combining all visible devices for the taskbar strip window.
    pub fn combined_tooltip(&self) -> String {
        self.visible_ordered_entries()
            .into_iter()
            .map(|(info, reading)| format_tooltip(info, reading.as_ref()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Build the `(DeviceInfo, StripItem, tooltip)` list for visible devices expected by `FallbackTray::show`.
    pub fn tray_items(&self) -> Vec<(DeviceInfo, StripItem, String)> {
        self.visible_ordered_entries()
            .into_iter()
            .map(|(info, reading)| {
                let item = strip_text::strip_item(info.kind, reading.as_ref());
                let tip = format_tooltip(info, reading.as_ref());
                (info.clone(), item, tip)
            })
            .collect()
    }

    /// Return all known devices (both visible and hidden) with their latest merged readings.
    pub fn all_devices(&self) -> Vec<(DeviceInfo, Option<BatteryReading>)> {
        self.devices.values().cloned().collect()
    }
}

/// Pure click guard: ignore an open request arriving within 300 ms after the panel
/// closed through deactivation (so clicking the bar while open closes instead of reopening).
pub(crate) fn should_open(now: Instant, last_closed_by_deactivate: Option<Instant>) -> bool {
    match last_closed_by_deactivate {
        None => true,
        Some(closed_at) => now.saturating_duration_since(closed_at) >= DEACTIVATE_REOPEN_GUARD,
    }
}

/// Build the pure [`PanelModel`] from app state (including devices hidden from the bar)
/// and the live service snapshots.
pub(crate) fn build_panel_model(
    state: &State,
    mic_muted: Option<bool>,
    output_name: Option<&str>,
    pomodoro_left: Option<Duration>,
    awake: bool,
    media: Option<MediaView>,
    system: SystemView,
) -> PanelModel {
    PanelModel {
        tiles: panel_model::tiles(mic_muted, output_name, pomodoro_left, awake),
        batteries: panel_model::battery_rows(&state.all_devices()),
        media,
        system,
    }
}

/// Pure right-click popup menu model: all known devices in `model::display_order`,
/// returning `(id, display_name, shown)` where `shown` is `true` when checked.
pub fn menu_items(state: &State, prefs: &Prefs) -> Vec<(DeviceId, String, bool)> {
    let mut by_id: BTreeMap<DeviceId, DeviceInfo> = BTreeMap::new();
    for dev in &prefs.known {
        by_id.insert(dev.id.clone(), dev.to_device_info());
    }
    for (info, _) in state.devices.values() {
        by_id.insert(info.id.clone(), info.clone());
    }

    let mut ordered: Vec<DeviceInfo> = by_id.into_values().collect();
    ordered.sort_by(model::display_order);

    ordered
        .into_iter()
        .map(|info| {
            let shown = !prefs.is_hidden(&info.id);
            let label = if info.name.is_empty() {
                info.id.0.to_string()
            } else {
                info.name
            };
            (info.id, label, shown)
        })
        .collect()
}

fn format_tooltip(info: &DeviceInfo, reading: Option<&BatteryReading>) -> String {
    let percent = match reading.and_then(|r| r.percent) {
        Some(p) => format!("{p}%"),
        None => "—".to_string(),
    };
    let state_word = strip_text::state_word(reading.map_or(BatteryState::Unknown, |r| r.state));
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayoutMode {
    Strip(StripMode),
    PlainTray,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RenderedSnapshot {
    mode: LayoutMode,
    rect: Option<Rect>,
    theme: Theme,
    dpi: u32,
    items: Vec<StripItem>,
    tooltip: String,
}

/// Live panel window and panel-scoped background services.
///
/// Created on panel open and dropped on close so D2D/DWrite, WinRT GSMTC,
/// PDH system sampling, and Core Audio callbacks consume zero resources while closed.
struct PanelSession {
    // Keep `window` first so the popup closes visually before service threads join on drop.
    window: PanelWindow,
    media: MediaService,
    system: SystemSampler,
    _mic_watch: Option<MicWatch>,
    mic_muted: Option<bool>,
    output_name: Option<String>,
}

/// Follow-up work executed after releasing the `RefCell<AppRuntime>` borrow.
enum PostPanelAction {
    None,
    LaunchScreenClip,
}

struct AppRuntime {
    owner: HWND,
    prefs: Prefs,
    state: State,
    rx: mpsc::Receiver<ReaderMsg>,
    state_dir: PathBuf,
    strip: Option<StripWindow>,
    tray: FallbackTray,
    uia: UiaTracker,
    last_taskbar_hwnd: Option<HWND>,
    last_mode: Option<LayoutMode>,
    last_rendered: Option<RenderedSnapshot>,
    taskbar_missing: bool,
    panel: Option<PanelSession>,
    last_closed_by_deactivate: Option<Instant>,
    pomodoro: Pomodoro,
    awake: KeepAwake,
}

impl AppRuntime {
    fn new(
        owner: HWND,
        prefs: Prefs,
        rx: mpsc::Receiver<ReaderMsg>,
        state_dir: PathBuf,
    ) -> Self {
        let state = State::from_prefs(&prefs);
        Self {
            owner,
            prefs,
            state,
            rx,
            state_dir,
            strip: None,
            tray: FallbackTray::new(owner),
            uia: UiaTracker::default(),
            last_taskbar_hwnd: None,
            last_mode: None,
            last_rendered: None,
            taskbar_missing: false,
            panel: None,
            last_closed_by_deactivate: None,
            pomodoro: Pomodoro::default(),
            awake: KeepAwake::default(),
        }
    }

    fn drain_readings(&mut self) -> bool {
        let mut changed = false;
        let mut prefs_dirty = false;
        while let Ok(msg) = self.rx.try_recv() {
            if let ReaderMsg::Seen(ref info) = msg {
                if self.prefs.remember(info) {
                    prefs_dirty = true;
                }
            }
            if self.state.apply_msg(msg) {
                changed = true;
            }
        }
        if prefs_dirty {
            if let Err(e) = self.prefs.save(&self.state_dir) {
                log::warn!("Failed to save device prefs: {e}");
            }
        }
        changed
    }

    fn toggle_device_hidden(&mut self, id: &DeviceId) {
        if let Some((info, _)) = self.state.devices.get(id) {
            if self.prefs.known.iter().all(|k| k.id != *id) {
                self.prefs.remember(info);
            }
        }
        let new_hidden = !self.prefs.is_hidden(id);
        self.prefs.set_hidden(id, new_hidden);
        self.state.set_hidden(id, new_hidden);
        if let Err(e) = self.prefs.save(&self.state_dir) {
            log::warn!("Failed to save device prefs after toggle: {e}");
        }
        log::info!("Toggled device {} -> hidden={new_hidden}", id.0);
        self.relayout(true);
    }

    fn on_taskbar_created(&mut self) {
        self.close_panel(false);
        self.drop_strip();
        self.uia.invalidate();
        self.last_taskbar_hwnd = None;
        self.last_mode = None;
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
        self.close_panel(false);
        self.kill_timer(TIMER_POMODORO_END);
        self.awake.set(false);
        notify::clear(self.owner);
        self.tray.hide();
        self.drop_strip();
        self.last_rendered = None;
    }

    fn kill_timer(&self, id: usize) {
        if !self.owner.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.owner), id);
            }
        }
    }

    fn start_pomodoro_tick_timer(&self) {
        if !self.owner.is_invalid() {
            unsafe {
                let _ = SetTimer(Some(self.owner), TIMER_POMODORO_TICK, POMODORO_TICK_MS, None);
            }
        }
    }

    fn schedule_pomodoro_end(&self, remaining: Duration) {
        if self.owner.is_invalid() {
            return;
        }
        // Add a small slack so timer granularity doesn't wake slightly before the deadline.
        let ms = remaining
            .as_millis()
            .saturating_add(50)
            .clamp(50, USER_TIMER_MAX_MS) as u32;
        unsafe {
            let _ = SetTimer(Some(self.owner), TIMER_POMODORO_END, ms, None);
        }
    }

    fn check_pomodoro_finished(&mut self, now: Instant, reschedule_if_running: bool) -> bool {
        if self.pomodoro.take_finished(now) {
            self.kill_timer(TIMER_POMODORO_END);
            self.kill_timer(TIMER_POMODORO_TICK);
            log::info!("Pomodoro finished; showing balloon notification");
            notify::balloon(self.owner, "Pomodoro", "Tempo! Faça uma pausa.");
            return true;
        }
        if let Some(left) = self.pomodoro.remaining(now) {
            if reschedule_if_running {
                self.schedule_pomodoro_end(left);
            }
        } else {
            self.kill_timer(TIMER_POMODORO_END);
            self.kill_timer(TIMER_POMODORO_TICK);
        }
        false
    }

    fn toggle_panel(&mut self) {
        if self.panel.is_some() {
            self.close_panel(false);
            return;
        }
        let now = Instant::now();
        if !should_open(now, self.last_closed_by_deactivate) {
            log::debug!("Ignoring panel open click within deactivate guard window");
            return;
        }
        self.open_panel(now);
    }

    fn open_panel(&mut self, now: Instant) {
        self.last_closed_by_deactivate = None;
        let _ = self.check_pomodoro_finished(now, false);

        let mic_muted = audio::mic_muted();
        let output_name = audio::default_output().map(|(_, name)| name);
        let media = MediaService::start(self.owner, WM_APP_MEDIA);
        let system = SystemSampler::start(self.owner, WM_APP_SYSTEM, SYSTEM_SAMPLE_PERIOD);
        let mic_watch = MicWatch::start(self.owner, WM_APP_MIC);

        let model = build_panel_model(
            &self.state,
            mic_muted,
            output_name.as_deref(),
            self.pomodoro.remaining(now),
            self.awake.is_on(),
            media.snapshot(),
            system.snapshot(),
        );

        let (anchor_right, taskbar_top, dpi) = self.panel_anchor();
        let theme = theme::current_theme();

        match PanelWindow::open(self.owner, anchor_right, taskbar_top, &model, theme, dpi) {
            Ok(window) => {
                PANEL_HWND.store(window.hwnd().0 as isize, Ordering::Relaxed);
                self.panel = Some(PanelSession {
                    window,
                    media,
                    system,
                    _mic_watch: mic_watch,
                    mic_muted,
                    output_name,
                });
                if self.pomodoro.remaining(now).is_some() {
                    self.start_pomodoro_tick_timer();
                }
                log::info!(
                    "Panel opened (anchor_right={anchor_right}, taskbar_top={taskbar_top}, dpi={dpi}, theme={theme:?})"
                );
            }
            Err(e) => {
                log::error!("PanelWindow::open failed: {e}");
                // `media`, `system`, and `mic_watch` drop here and clean up cleanly.
            }
        }
    }

    fn close_panel(&mut self, by_deactivate: bool) {
        let Some(session) = self.panel.take() else {
            return;
        };
        PANEL_HWND.store(0, Ordering::Relaxed);
        self.kill_timer(TIMER_POMODORO_TICK);
        // Drop the window and join panel services BEFORE stamping `last_closed_by_deactivate`,
        // so a click queued while services are joining (e.g. cold PDH init) still falls inside
        // the 300 ms guard window once the UI loop resumes.
        drop(session);
        self.last_closed_by_deactivate = if by_deactivate {
            Some(Instant::now())
        } else {
            None
        };
        log::info!("Panel closed (by_deactivate={by_deactivate})");
    }

    fn refresh_panel(&mut self) {
        let Some(session) = self.panel.as_mut() else {
            return;
        };
        let now = Instant::now();
        let model = build_panel_model(
            &self.state,
            session.mic_muted,
            session.output_name.as_deref(),
            self.pomodoro.remaining(now),
            self.awake.is_on(),
            session.media.snapshot(),
            session.system.snapshot(),
        );
        session.window.update(&model);
    }

    fn on_mic_changed(&mut self) {
        let Some(session) = self.panel.as_mut() else {
            return;
        };
        session.mic_muted = audio::mic_muted();
        self.refresh_panel();
    }

    fn on_pomodoro_tick(&mut self) {
        let now = Instant::now();
        let _ = self.check_pomodoro_finished(now, false);
        self.refresh_panel();
    }

    fn on_pomodoro_end(&mut self) {
        let now = Instant::now();
        let _ = self.check_pomodoro_finished(now, true);
        self.refresh_panel();
    }

    fn handle_panel_action(&mut self, action: PanelAction) -> PostPanelAction {
        match action {
            PanelAction::Tile(TileId::Mic) => {
                let Some(session) = self.panel.as_mut() else {
                    return PostPanelAction::None;
                };
                if let Some(muted) = session.mic_muted {
                    if let Err(e) = audio::set_mic_muted(!muted) {
                        log::warn!("Failed to toggle microphone mute: {e}");
                    }
                    session.mic_muted = audio::mic_muted();
                    self.refresh_panel();
                }
                PostPanelAction::None
            }
            PanelAction::Tile(TileId::Output) => {
                if self.panel.is_none() {
                    return PostPanelAction::None;
                }
                match audio::cycle_output() {
                    CycleResult::Switched(name) => {
                        log::info!("Switched default audio output to {name}");
                        if let Some(session) = self.panel.as_mut() {
                            session.output_name = Some(name);
                        }
                        self.refresh_panel();
                    }
                    CycleResult::Unchanged => {}
                    CycleResult::OpenedSettings => {
                        log::info!("Audio output switch unavailable; opened ms-settings:sound");
                    }
                }
                PostPanelAction::None
            }
            PanelAction::Tile(TileId::Pomodoro) => {
                let now = Instant::now();
                self.pomodoro.toggle(now);
                if let Some(rem) = self.pomodoro.remaining(now) {
                    log::info!("Pomodoro started ({} s)", rem.as_secs());
                    self.schedule_pomodoro_end(rem);
                    if self.panel.is_some() {
                        self.start_pomodoro_tick_timer();
                    }
                } else {
                    log::info!("Pomodoro cancelled");
                    self.kill_timer(TIMER_POMODORO_END);
                    self.kill_timer(TIMER_POMODORO_TICK);
                }
                self.refresh_panel();
                PostPanelAction::None
            }
            PanelAction::Tile(TileId::Awake) => {
                let next = !self.awake.is_on();
                self.awake.set(next);
                log::info!("Keep-awake -> {}", self.awake.is_on());
                self.refresh_panel();
                PostPanelAction::None
            }
            PanelAction::Tile(TileId::Capture) => {
                self.close_panel(false);
                PostPanelAction::LaunchScreenClip
            }
            PanelAction::MediaPrev => {
                if let Some(session) = self.panel.as_ref() {
                    session.media.send(MediaCommand::Prev);
                }
                PostPanelAction::None
            }
            PanelAction::MediaPlayPause => {
                if let Some(session) = self.panel.as_ref() {
                    session.media.send(MediaCommand::PlayPause);
                }
                PostPanelAction::None
            }
            PanelAction::MediaNext => {
                if let Some(session) = self.panel.as_ref() {
                    session.media.send(MediaCommand::Next);
                }
                PostPanelAction::None
            }
            PanelAction::Close => {
                self.close_panel(false);
                PostPanelAction::None
            }
        }
    }

    fn panel_anchor(&self) -> (i32, i32, u32) {
        if let Some(tb) = locate::find_taskbar() {
            let strip_visible = matches!(
                self.last_mode,
                Some(LayoutMode::Strip(StripMode::Full | StripMode::Compact))
            );
            let anchor_right = if strip_visible {
                self.strip
                    .as_ref()
                    .and_then(|s| {
                        let mut rect = RECT::default();
                        unsafe { GetWindowRect(s.hwnd(), &mut rect) }.ok()?;
                        (rect.right > rect.left).then_some(rect.right)
                    })
                    .unwrap_or_else(|| tb.tray_left_screen() - geometry::scale(2, tb.dpi))
            } else {
                // In fallback/plain tray mode, align over the right side of the notification area.
                tb.taskbar.right - geometry::scale(12, tb.dpi)
            };
            return (anchor_right, tb.taskbar.top, tb.dpi);
        }

        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            (pt.x, pt.y, 96)
        } else {
            (1900, 1032, 96)
        }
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
        let items = self.state.items();
        let theme = theme::current_theme();

        if items.is_empty() {
            if taskbar_changed {
                self.drop_strip();
                self.uia.invalidate();
                self.last_taskbar_hwnd = Some(tb.taskbar_hwnd);
                self.last_rendered = None;
            } else if let Some(strip) = self.strip.as_mut() {
                strip.hide();
            }
            self.apply_plain_tray(&tb, theme);
            return;
        }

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
        let tooltip = self.state.combined_tooltip();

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
        let layout_mode = LayoutMode::Strip(mode);

        if self.last_mode != Some(layout_mode) {
            log::info!(
                "Layout mode -> {mode:?} (free_left={free_left}, tray_left={}, full_w={full_w}, compact_w={compact_w}, dpi={}, theme={theme:?})",
                tb.tray_left,
                tb.dpi
            );
            self.last_mode = Some(layout_mode);
        }

        match mode {
            StripMode::Full | StripMode::Compact => {
                let compact = mode == StripMode::Compact;
                let width = if compact { compact_w } else { full_w };
                let rect = geometry::strip_rect(tb.taskbar, tb.tray_left, width, tb.dpi);
                let snapshot = RenderedSnapshot {
                    mode: layout_mode,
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
                    mode: layout_mode,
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
        let layout_mode = LayoutMode::Strip(StripMode::Fallback);
        if self.last_mode != Some(layout_mode) {
            log::info!("Layout mode -> Fallback (strip unavailable, dpi={})", tb.dpi);
            self.last_mode = Some(layout_mode);
        }
        let snapshot = RenderedSnapshot {
            mode: layout_mode,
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

    fn apply_plain_tray(&mut self, tb: &TaskbarInfo, theme: Theme) {
        let layout_mode = LayoutMode::PlainTray;
        if self.last_mode != Some(layout_mode) {
            log::info!(
                "Layout mode -> PlainTray (no visible items, dpi={}, theme={theme:?})",
                tb.dpi
            );
            self.last_mode = Some(layout_mode);
        }
        let tooltip = plain_tray_tooltip(self.state.has_any_device() || !self.prefs.known.is_empty())
            .to_string();
        let snapshot = RenderedSnapshot {
            mode: layout_mode,
            rect: None,
            theme,
            dpi: tb.dpi,
            items: Vec::new(),
            tooltip,
        };
        if self.last_rendered.as_ref() == Some(&snapshot) {
            return;
        }
        self.tray.show_plain(&snapshot.tooltip, tb.dpi);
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

/// RAII guard balancing `CoInitializeEx(COINIT_APARTMENTTHREADED)` with `CoUninitialize`.
struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances a successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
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

    // Initialize STA COM on the UI thread for Core Audio (`services::audio`) and Shell calls.
    // Declared before window/runtime setup so all COM objects drop before `CoUninitialize`.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let _com_guard = if hr == S_OK || hr == S_FALSE {
        ComGuard(true)
    } else if hr == RPC_E_CHANGED_MODE {
        log::warn!("COM already initialized on UI thread with a different apartment model");
        ComGuard(false)
    } else {
        log::warn!("CoInitializeEx(COINIT_APARTMENTTHREADED) failed: {hr:?}");
        ComGuard(false)
    };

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

    let (prefs, prefs_dirty) = device_prefs::load_checked(&state_dir);
    if prefs_dirty {
        if let Err(e) = prefs.save(&state_dir) {
            log::warn!("Failed to rewrite cleaned device prefs: {e}");
        }
    }
    let runtime = AppRuntime::new(owner, prefs, rx, state_dir);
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
        let _ = KillTimer(Some(owner), TIMER_POMODORO_TICK);
        let _ = KillTimer(Some(owner), TIMER_POMODORO_END);
        SetWindowLongPtrW(owner, GWLP_USERDATA, 0);
    }
    OWNER_HWND.store(0, Ordering::Relaxed);
    STRIP_HWND.store(0, Ordering::Relaxed);
    PANEL_HWND.store(0, Ordering::Relaxed);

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
        let panel_raw = PANEL_HWND.load(Ordering::Relaxed);
        let hwnd_raw = hwnd.0 as isize;
        if hwnd_raw == owner_raw
            || (strip_raw != 0 && hwnd_raw == strip_raw)
            || (panel_raw != 0 && hwnd_raw == panel_raw)
        {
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
                rt.refresh_panel();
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
        WM_APP_MIC => {
            if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                rt.on_mic_changed();
            }
            LRESULT(0)
        }
        WM_APP_MEDIA | WM_APP_SYSTEM => {
            if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                rt.refresh_panel();
            }
            LRESULT(0)
        }
        WM_APP_PANEL_ACTION => {
            let post = if let Some(action) = PanelAction::from_wparam(wparam.0) {
                if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                    rt.handle_panel_action(action)
                } else {
                    PostPanelAction::None
                }
            } else {
                PostPanelAction::None
            };
            if matches!(post, PostPanelAction::LaunchScreenClip) {
                launch_screen_clip();
            }
            LRESULT(0)
        }
        WM_APP_PANEL_CLOSED => {
            if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                rt.close_panel(wparam.0 == PANEL_CLOSE_DEACTIVATE);
            } else {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_PANEL_CLOSED, wparam, lparam);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if notify::on_timer(hwnd, wparam.0) {
                return LRESULT(0);
            }
            match wparam.0 {
                TIMER_RELAYOUT => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_RELAYOUT);
                    }
                    if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                        let _ = rt.drain_readings();
                        rt.relayout(true);
                        rt.refresh_panel();
                    } else {
                        schedule_relayout(hwnd, RELAYOUT_RETRY_BUSY_MS);
                    }
                }
                TIMER_TASKBAR_RETRY => {
                    if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                        let _ = rt.drain_readings();
                        rt.relayout(true);
                        rt.refresh_panel();
                    }
                }
                TIMER_POMODORO_TICK => {
                    if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                        rt.on_pomodoro_tick();
                    }
                }
                TIMER_POMODORO_END => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_POMODORO_END);
                    }
                    if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                        rt.on_pomodoro_end();
                    } else {
                        unsafe {
                            let _ = SetTimer(Some(hwnd), TIMER_POMODORO_END, 100, None);
                        }
                    }
                }
                _ => {}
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
                if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                    rt.toggle_panel();
                }
            } else if wparam.0 == 1 {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                handle_context_menu(ctx, hwnd, x, y);
            }
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                WM_LBUTTONUP => {
                    if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                        rt.toggle_panel();
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    let mut pt = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut pt) };
                    handle_context_menu(ctx, hwnd, pt.x, pt.y);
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

fn launch_screen_clip() {
    // SAFETY: Null-terminated static UTF-16 strings passed to `ShellExecuteW`.
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("ms-screenclip:"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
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
        let _ = KillTimer(Some(owner), TIMER_POMODORO_TICK);
        let _ = KillTimer(Some(owner), TIMER_POMODORO_END);
        PostQuitMessage(0);
    }
}

fn plain_tray_tooltip(has_known_devices: bool) -> &'static str {
    if has_known_devices {
        "barHub · todos os aparelhos ocultos"
    } else {
        "barHub · aguardando aparelhos"
    }
}

enum MenuAction {
    None,
    Exit,
    ToggleAutostart,
    ToggleDevice(DeviceId),
}

fn escape_menu_label(label: &str) -> String {
    label.replace('&', "&&")
}

fn handle_context_menu(ctx: &WindowContext, owner: HWND, x: i32, y: i32) {
    let entries = match ctx.runtime.try_borrow_mut() {
        Ok(mut rt) => {
            rt.close_panel(false);
            menu_items(&rt.state, &rt.prefs)
        }
        Err(_) => return,
    };

    match show_context_menu(owner, x, y, &entries) {
        MenuAction::None => {}
        MenuAction::Exit => initiate_exit(ctx, owner),
        MenuAction::ToggleAutostart => {
            let enable = !crate::autostart::is_enabled();
            match crate::autostart::set_enabled(enable) {
                Ok(()) => log::info!("Start with Windows set to {enable}"),
                Err(err) => log::warn!("Could not change start with Windows: {err}"),
            }
        }
        MenuAction::ToggleDevice(id) => {
            if let Ok(mut rt) = ctx.runtime.try_borrow_mut() {
                rt.toggle_device_hidden(&id);
            }
        }
    }
}

/// Show the right-click popup menu listing every known device as a checkable item
/// (checked = shown in bar), followed by a separator and `Sair`.
fn show_context_menu(
    owner: HWND,
    x: i32,
    y: i32,
    entries: &[(DeviceId, String, bool)],
) -> MenuAction {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            log::warn!("CreatePopupMenu failed");
            return MenuAction::None;
        };

        for (idx, (_id, name, shown)) in entries.iter().enumerate() {
            let flags = MF_STRING | if *shown { MF_CHECKED } else { MF_UNCHECKED };
            let escaped = escape_menu_label(name);
            let wide: Vec<u16> = escaped.encode_utf16().chain(std::iter::once(0)).collect();
            if AppendMenuW(menu, flags, CMD_DEVICE_BASE + idx, PCWSTR(wide.as_ptr())).is_err() {
                let _ = DestroyMenu(menu);
                return MenuAction::None;
            }
        }

        if !entries.is_empty() && AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()).is_err() {
            let _ = DestroyMenu(menu);
            return MenuAction::None;
        }

        let autostart_flags =
            MF_STRING | if crate::autostart::is_enabled() { MF_CHECKED } else { MF_UNCHECKED };
        if AppendMenuW(menu, autostart_flags, CMD_AUTOSTART, w!("Iniciar com o Windows")).is_err() {
            let _ = DestroyMenu(menu);
            return MenuAction::None;
        }

        if AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Sair")).is_err() {
            let _ = DestroyMenu(menu);
            return MenuAction::None;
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

        let cmd = chosen.0 as usize;
        if cmd == CMD_EXIT {
            MenuAction::Exit
        } else if cmd == CMD_AUTOSTART {
            MenuAction::ToggleAutostart
        } else if cmd >= CMD_DEVICE_BASE {
            let idx = cmd - CMD_DEVICE_BASE;
            match entries.get(idx) {
                Some((id, _, _)) => MenuAction::ToggleDevice(id.clone()),
                None => MenuAction::None,
            }
        } else {
            MenuAction::None
        }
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
    use crate::device_prefs::Prefs;
    use crate::model::{BatteryReading, BatteryState::*, DeviceId, DeviceKind};
    use crate::readers::ReaderMsg;
    use crate::strip_text::Tone;
    use std::time::SystemTime;

    fn headset_id() -> DeviceId {
        DeviceId::new("hid:mchose:291D:385D")
    }

    fn mouse_id() -> DeviceId {
        DeviceId::new("hid:rapoo:24AE:1413")
    }

    fn sample_devices() -> Vec<DeviceInfo> {
        vec![
            DeviceInfo {
                id: headset_id(),
                kind: DeviceKind::Headset,
                name: "Fone".to_string(),
                model: "MCHOSE V9 PRO".to_string(),
            },
            DeviceInfo {
                id: mouse_id(),
                kind: DeviceKind::Mouse,
                name: "Mouse".to_string(),
                model: "Rapoo".to_string(),
            },
        ]
    }

    fn dev(id: &str, kind: DeviceKind, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new(id),
            kind,
            name: name.to_string(),
            model: String::new(),
        }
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
        let mut s = State::new(sample_devices());
        assert!(s.apply(r(headset_id(), Some(30), Discharging)));
        assert!(!s.apply(r(headset_id(), Some(30), Discharging)));
        assert!(s.apply(r(headset_id(), None, Sleeping))); // dims, keeps 30%
        assert_eq!(s.items()[0].text, "30%");
        assert_eq!(s.items()[0].tone, Tone::Dimmed);
    }

    #[test]
    fn items_follow_display_order() {
        let s = State::new(sample_devices());
        assert_eq!(s.items().len(), 2);
        assert_eq!(s.items()[0].kind, DeviceKind::Headset);
        assert_eq!(s.items()[1].text, "—");

        let mut dyn_state = State::new(Vec::new());
        let other = dev("bt:other", DeviceKind::Other, "z");
        let mouse_b = dev("hid:rapoo:24AE:0002", DeviceKind::Mouse, "b");
        let headset_a = dev("hid:mchose:291D:0001", DeviceKind::Headset, "a");
        let mouse_a2 = dev("hid:rapoo:24AE:0001", DeviceKind::Mouse, "A2");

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
    fn state_items_omits_hidden_devices_and_keeps_order() {
        let headset = dev("hid:mchose:291D:0001", DeviceKind::Headset, "Headset");
        let mouse_a = dev("hid:rapoo:24AE:0001", DeviceKind::Mouse, "Alpha");
        let mouse_b = dev("hid:rapoo:24AE:0002", DeviceKind::Mouse, "Beta");
        let kb = dev("bt:kb", DeviceKind::Keyboard, "Key");

        let mut s = State::new(vec![kb.clone(), mouse_b.clone(), headset.clone(), mouse_a.clone()]);
        s.apply(r(headset.id.clone(), Some(80), Discharging));
        s.apply(r(mouse_a.id.clone(), Some(50), Discharging));
        s.apply(r(mouse_b.id.clone(), Some(60), Discharging));
        s.apply(r(kb.id.clone(), Some(90), Discharging));

        assert!(s.set_hidden(&headset.id, true));
        assert!(s.set_hidden(&mouse_a.id, true));

        let items = s.items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, DeviceKind::Mouse);
        assert_eq!(items[0].text, "60%");
        assert_eq!(items[1].kind, DeviceKind::Keyboard);
        assert_eq!(items[1].text, "90%");
        assert_eq!(s.tray_items().len(), 2);
        assert_eq!(s.tray_items()[0].0.id, mouse_b.id);
        assert_eq!(s.tray_items()[1].0.id, kb.id);

        // Hidden devices still record battery readings silently and display them once shown again.
        assert!(!s.apply(r(headset.id.clone(), Some(42), Charging)));
        assert!(s.set_hidden(&headset.id, false));
        let restored = s.items();
        assert_eq!(restored.len(), 3);
        assert_eq!(restored[0].kind, DeviceKind::Headset);
        assert_eq!(restored[0].text, "42%");
        assert!(restored[0].charging);

        // Hiding every device leaves empty visible items and empty tooltip.
        s.set_hidden(&headset.id, true);
        s.set_hidden(&mouse_b.id, true);
        s.set_hidden(&kb.id, true);
        assert!(s.items().is_empty());
        assert!(s.tray_items().is_empty());
        assert!(s.combined_tooltip().is_empty());
    }

    #[test]
    fn state_from_prefs_loads_known_as_dash_and_respects_hidden() {
        let mut prefs = Prefs::default();
        prefs.remember(&dev("hid:mchose:291D:385D", DeviceKind::Headset, "MCHOSE V9 PRO"));
        prefs.remember(&dev("hid:rapoo:24AE:1413", DeviceKind::Mouse, "Rapoo VT7"));
        prefs.set_hidden(&mouse_id(), true);

        let s = State::from_prefs(&prefs);
        let items = s.items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, DeviceKind::Headset);
        assert_eq!(items[0].text, "—");
        assert_eq!(items[0].tone, Tone::Dimmed);
        assert!(s.is_hidden(&mouse_id()));
    }

    #[test]
    fn menu_items_returns_all_known_in_display_order_with_shown_flag() {
        let mut prefs = Prefs::default();
        let other = dev("bt:other", DeviceKind::Other, "Gamepad");
        let mouse_b = dev("hid:rapoo:24AE:0002", DeviceKind::Mouse, "Beta");
        let headset = dev("hid:mchose:291D:385D", DeviceKind::Headset, "Fone");
        let mouse_a = dev("hid:rapoo:24AE:0001", DeviceKind::Mouse, "alpha");

        prefs.remember(&other);
        prefs.remember(&mouse_b);
        prefs.remember(&headset);
        prefs.remember(&mouse_a);
        prefs.set_hidden(&mouse_a.id, true);
        prefs.set_hidden(&other.id, true);

        let mut state = State::from_prefs(&prefs);
        // Live Seen updates name in state and is reflected in menu_items.
        let mut renamed_headset = headset.clone();
        renamed_headset.name = "MCHOSE V9 PRO".to_string();
        state.apply_msg(ReaderMsg::Seen(renamed_headset));

        let entries = menu_items(&state, &prefs);
        assert_eq!(
            entries,
            vec![
                (headset.id, "MCHOSE V9 PRO".to_string(), true),
                (mouse_a.id, "alpha".to_string(), false),
                (mouse_b.id, "Beta".to_string(), true),
                (other.id, "Gamepad".to_string(), false),
            ]
        );
    }

    #[test]
    fn escape_menu_label_doubles_ampersands() {
        assert_eq!(escape_menu_label("B&O Beoplay"), "B&&O Beoplay");
        assert_eq!(escape_menu_label("Rapoo VT7"), "Rapoo VT7");
    }

    #[test]
    fn six_or_more_devices_fall_back_cleanly_via_choose_mode() {
        let devices = vec![
            dev("hid:mchose:291D:0001", DeviceKind::Headset, "Headset 1"),
            dev("hid:rapoo:24AE:0001", DeviceKind::Mouse, "Mouse 1"),
            dev("hid:rapoo:24AE:0002", DeviceKind::Mouse, "Mouse 2"),
            dev("bt:kb1", DeviceKind::Keyboard, "Keyboard 1"),
            dev("bt:other1", DeviceKind::Other, "Controller 1"),
            dev("bt:other2", DeviceKind::Other, "Controller 2"),
        ];
        let mut s = State::new(devices.clone());
        for (i, d) in devices.iter().enumerate() {
            s.apply(r(d.id.clone(), Some(50 + i as u8 * 5), Discharging));
        }

        assert_eq!(s.items().len(), 6);
        assert_eq!(s.tray_items().len(), 6);

        // Simulate 6-item full and compact widths against a 1920px taskbar with centered icons.
        let full_w = 6 * 65; // 390 px
        let compact_w = 6 * 40; // 240 px
        // Plenty of room -> Full.
        assert_eq!(geometry::choose_mode(1000, 1680, full_w, compact_w, 96), StripMode::Full);
        // Tight room -> Compact.
        assert_eq!(geometry::choose_mode(1350, 1680, full_w, compact_w, 96), StripMode::Compact);
        // Very tight room -> Fallback.
        assert_eq!(geometry::choose_mode(1500, 1680, full_w, compact_w, 96), StripMode::Fallback);
    }

    #[test]
    fn tooltip_text() {
        let mut s = State::new(sample_devices());
        s.apply(r(headset_id(), Some(30), Discharging));
        assert_eq!(
            s.tooltip_for(0),
            "Fone · MCHOSE V9 PRO · 30% · descarregando"
        );
    }

    #[test]
    fn tooltip_covers_all_states_and_missing_percent() {
        let mut s = State::new(sample_devices());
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
        let mut s = State::new(sample_devices());
        assert!(!s.apply(r(DeviceId::new("other"), Some(50), Discharging)));
    }

    #[test]
    fn combined_tooltip_and_tray_items_match_state() {
        let mut s = State::new(sample_devices());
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

    #[test]
    fn runtime_drain_readings_persists_seen_devices_to_devices_txt() {
        let dir = std::env::temp_dir().join(format!(
            "barhub-app-prefs-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let (tx, rx) = mpsc::channel();
        let mut rt = AppRuntime::new(HWND::default(), Prefs::default(), rx, dir.clone());

        let headset = dev("hid:mchose:291D:385D", DeviceKind::Headset, "MCHOSE V9 PRO");
        let mouse = dev("hid:rapoo:24AE:1413", DeviceKind::Mouse, "Rapoo VT7");

        tx.send(ReaderMsg::Seen(headset.clone())).unwrap();
        tx.send(ReaderMsg::Seen(mouse.clone())).unwrap();
        tx.send(ReaderMsg::Reading(r(mouse.id.clone(), Some(93), Discharging)))
            .unwrap();

        assert!(rt.drain_readings());

        let prefs_file = dir.join("devices.txt");
        assert!(prefs_file.exists(), "devices.txt should be created on Seen");

        let reloaded = Prefs::load(&dir);
        assert_eq!(reloaded.known.len(), 2);
        assert_eq!(reloaded.known[0].id, headset.id);
        assert_eq!(reloaded.known[1].id, mouse.id);
        assert!(!reloaded.is_hidden(&mouse.id));

        // Verify startup reload populates State with known devices as "—".
        let next_state = State::from_prefs(&reloaded);
        assert_eq!(next_state.items().len(), 2);
        assert_eq!(next_state.items()[0].text, "—");
        assert_eq!(next_state.items()[1].text, "—");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn click_within_300ms_of_deactivate_close_does_not_reopen() {
        let t0 = Instant::now();
        // No prior deactivate close -> opens.
        assert!(should_open(t0, None));
        // Immediately, 100 ms, and 299 ms after deactivate close -> suppressed.
        assert!(!should_open(t0, Some(t0)));
        assert!(!should_open(t0 + Duration::from_millis(100), Some(t0)));
        assert!(!should_open(t0 + Duration::from_millis(299), Some(t0)));
        // At and after 300 ms -> allowed to open again.
        assert!(should_open(t0 + Duration::from_millis(300), Some(t0)));
        assert!(should_open(t0 + Duration::from_millis(500), Some(t0)));
    }

    #[test]
    fn panel_model_includes_hidden_devices_in_display_order() {
        let headset = DeviceInfo {
            id: headset_id(),
            kind: DeviceKind::Headset,
            name: "Fone".to_string(),
            model: "MCHOSE V9 PRO".to_string(),
        };
        let mouse = DeviceInfo {
            id: mouse_id(),
            kind: DeviceKind::Mouse,
            name: "Mouse".to_string(),
            model: "Rapoo VT7".to_string(),
        };
        let kb = dev("bt:kb", DeviceKind::Keyboard, "Teclado");

        let mut state = State::new(vec![kb.clone(), mouse.clone(), headset.clone()]);
        state.apply(r(headset.id.clone(), Some(15), Discharging));
        state.apply(r(mouse.id.clone(), Some(93), Discharging));
        state.apply(r(kb.id.clone(), Some(80), Charging));

        // Hide the headset and keyboard from the taskbar strip.
        assert!(state.set_hidden(&headset.id, true));
        assert!(state.set_hidden(&kb.id, true));
        assert_eq!(state.items().len(), 1);

        // Even while hidden, a reading update for the headset must still reach the panel model.
        assert!(!state.apply(r(headset.id.clone(), Some(12), Discharging)));

        let model = build_panel_model(
            &state,
            Some(true),
            Some("MCHOSE V9 PRO"),
            Some(Duration::from_secs(1499)),
            true,
            None,
            SystemView::default(),
        );

        assert_eq!(model.tiles.len(), 5);
        assert_eq!(model.tiles[0].sublabel, "Mudo");
        assert_eq!(model.tiles[1].sublabel, "MCHOSE V9 PRO");
        assert_eq!(model.tiles[2].sublabel, "24:59");
        assert_eq!(model.tiles[3].sublabel, "Ligado");

        assert_eq!(model.batteries.len(), 3);
        assert_eq!(model.batteries[0].kind, DeviceKind::Headset);
        assert_eq!(model.batteries[0].name, "Fone");
        assert_eq!(model.batteries[0].percent, Some(12));
        assert_eq!(model.batteries[0].tone, Tone::Low);
        assert_eq!(model.batteries[1].kind, DeviceKind::Mouse);
        assert_eq!(model.batteries[1].percent, Some(93));
        assert_eq!(model.batteries[2].kind, DeviceKind::Keyboard);
        assert_eq!(model.batteries[2].percent, Some(80));
        assert_eq!(model.batteries[2].state_text, "carregando");
    }

    #[test]
    fn runtime_panel_open_actions_deactivate_guard_and_shutdown() {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let _com = ComGuard(hr == S_OK || hr == S_FALSE);

        let hinstance = HINSTANCE(unsafe { GetModuleHandleW(None).unwrap() }.0);
        let test_class = w!("barHubAppPanelTestOwner");
        unsafe extern "system" fn dummy_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        let wc = WNDCLASSW {
            lpfnWndProc: Some(dummy_proc),
            hInstance: hinstance,
            lpszClassName: test_class,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                test_class,
                w!("test"),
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

        let (_tx, rx) = mpsc::channel();
        let dir = std::env::temp_dir().join(format!(
            "barhub-app-panel-test-{}",
            std::process::id()
        ));
        let mut rt = AppRuntime::new(owner, Prefs::default(), rx, dir);

        // Open via toggle.
        rt.toggle_panel();
        assert!(rt.panel.is_some());
        assert_ne!(PANEL_HWND.load(Ordering::Relaxed), 0);

        // Toggle Pomodoro on, then cancel.
        rt.handle_panel_action(PanelAction::Tile(TileId::Pomodoro));
        assert!(rt.pomodoro.remaining(Instant::now()).is_some());
        rt.handle_panel_action(PanelAction::Tile(TileId::Pomodoro));
        assert!(rt.pomodoro.remaining(Instant::now()).is_none());

        // Toggle Awake on, then verify shutdown_ui clears it.
        rt.handle_panel_action(PanelAction::Tile(TileId::Awake));
        assert!(rt.awake.is_on());

        // Closing via deactivation arms the 300 ms guard so an immediate click does not reopen.
        rt.close_panel(true);
        assert!(rt.panel.is_none());
        assert_eq!(PANEL_HWND.load(Ordering::Relaxed), 0);
        rt.toggle_panel();
        assert!(
            rt.panel.is_none(),
            "toggle within 300 ms of deactivate close must not reopen"
        );

        // Shutdown clears keep-awake and cleans up cleanly.
        rt.shutdown_ui();
        assert!(!rt.awake.is_on());

        unsafe {
            let _ = DestroyWindow(owner);
        }
    }
}
