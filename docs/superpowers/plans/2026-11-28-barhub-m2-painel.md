# barHub M2 — Painel: plano de implementação

> **For agentic workers:** executed via Orca (Antigravity workers), coordinated by the main agent. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** clicking the battery numbers opens a Windows-11-style quick-settings panel with 5 tiles, detailed batteries, the current media and system usage. Clicking again, clicking outside, or pressing Esc closes it.

**Architecture:**
- A borderless popup window is created on open and destroyed on close. It is drawn with Direct2D (software render target, like the strip) from a pure `PanelModel` through a pure `layout()`, so geometry and hit testing are unit-tested.
- Services live behind small interfaces and only run while the panel is open: media is WinRT GSMTC on its own thread, system sampling is a thread, audio is Core Audio COM.
- Pomodoro and keep-awake are tiny state holders owned by the app and run even with the panel closed.

**Tech Stack:** Rust; windows 0.62 (Win32 + WinRT `Media_Control`); hidapi. No new crates.

**Spec:**
- docs/superpowers/specs/2026-11-28-barhub-design.md §2.2–2.3, §3 (memory anti-goal), §6.5 (panel), §9 (hidden devices still appear in the panel).
- Visual reference: board "Final-D-baterias" of the design canvas. Its values are copied into Task 2 below.

## Global Constraints

- Memory target: ≤ 15 MB private bytes with the panel **closed**. Panel D2D resources are created on open and released on close. Media/WinRT and system sampling start on open and stop on close.
- CPU ≈ 0% with the panel closed: no timers run while closed, except the one-shot Pomodoro end timer.
- The UI thread never blocks. WinRT async calls and PDH collection run off the UI thread.
- pt-BR user-visible strings; English code and comments. No new crates.
- The panel has keyboard support: Tab/Shift+Tab move the focus between tiles and media buttons, Enter/Space activate, Esc closes. Full UI Automation for the panel is out of scope.
- Battery time estimate ("~5 h") is **not** in M2 (it is M3, §6.4). The right column shows the percent and the state word.
- Temperature is out of scope. GPU shows the usage %.
- Do not regress: off-thread UIA, D2D `SOFTWARE` targets, the manifest, the right-click hide menu, single instance.

## Review Focus

1. Clicking the numbers while the panel is open must close it, not close and immediately reopen (deactivation fires before the click) → Task 6 test `click_within_300ms_of_deactivate_close_does_not_reopen`.
2. No media session, or the media app quits while the panel is open → "Nada tocando", no crash, and the panel updates when a session appears → Task 4 test `no_session_maps_to_none` and the live check in Task 7.
3. No capture device → the Mic tile shows "Sem microfone" and does nothing. Only one output device → the Output tile keeps its name, and a click does nothing. `IPolicyConfig` failure → open `ms-settings:sound` → Task 3 tests on `cycle_target`.
4. Panel on the 1366×768 monitor or at 125–150% DPI → fully inside the work area of the strip's monitor → Task 2 test `panel_rect_clamped_to_work_area`.
5. Closing the panel releases its resources: private bytes return to within 2 MB of the pre-open value, and the service threads are joined → Task 7 measurement.

---

### Task 1: Panel model, formatting, features (one worker, first)

**Files:**
- Create:
  - src/panel/mod.rs (declares submodules),
  - src/panel/model.rs,
  - stubs with a doc comment only: src/panel/layout.rs, src/panel/render.rs, src/panel/window.rs, src/services/mod.rs, src/services/audio.rs, src/services/media.rs, src/services/system.rs, src/services/pomodoro.rs, src/services/awake.rs, src/services/notify.rs.
- Modify:
  - src/lib.rs (declare `panel`, `services`),
  - src/strip_text.rs (make the pt-BR state words public: `pub fn state_word(BatteryState) -> &'static str`, reusing the words already used by the tooltip),
  - src/app.rs (use `state_word` instead of its private copy),
  - Cargo.toml.

**Cargo.toml** — add the windows features:
- `Foundation`, `Foundation_Collections`, `Media_Control`, `Storage_Streams`,
- `Win32_Media_Audio`, `Win32_Media_Audio_Endpoints`, `Win32_Devices_FunctionDiscovery`, `Win32_UI_Shell_PropertiesSystem`, `Win32_System_Com_StructuredStorage`,
- `Win32_System_Performance`, `Win32_System_SystemInformation`, `Win32_System_Power`,
- `Win32_Graphics_Dwm`, `Win32_Graphics_Imaging`, `Win32_System_WinRT`.

**Interfaces (produces), all in `panel::model`:**
- `enum TileId { Mic, Output, Pomodoro, Awake, Capture }`.
- `struct TileView { id: TileId, label: String, sublabel: String, active: bool, enabled: bool }`.
- `struct BatteryRow { kind: DeviceKind, name: String, model: String, percent: Option<u8>, state_text: String, tone: Tone }`.
- `struct Thumbnail { width: u32, height: u32, bgra_premul: Vec<u8> }`.
- `struct MediaView { title: String, subtitle: String, position: Option<(Duration, Duration)>, playing: bool, thumbnail: Option<Thumbnail> }`.
- `struct SystemView { cpu: Option<u8>, mem_used_gb: f32, mem_total_gb: f32, gpu: Option<u8>, cpu_hist: Vec<u8>, gpu_hist: Vec<u8> }`.
- `struct PanelModel { tiles: Vec<TileView>, batteries: Vec<BatteryRow>, media: Option<MediaView>, system: SystemView }`.
- `enum PanelAction { Tile(TileId), MediaPrev, MediaPlayPause, MediaNext, Close }`, with `to_wparam(self) -> usize` and `from_wparam(usize) -> Option<Self>`.
- Every type derives Clone, Debug and PartialEq. `PanelModel` equality is what the window uses to skip redraws.
- Builders:
  - `tiles(mic: Option<bool>, output_name: Option<&str>, pomodoro_left: Option<Duration>, awake: bool) -> Vec<TileView>`. The order is Mic, Output, Pomodoro, Awake, Capture. Labels:

    | Tile | label | sublabel | active |
    |---|---|---|---|
    | Mic | "Microfone" | "Ligado" (`Some(false)`), "Mudo" (`Some(true)`), or "Sem microfone" with `enabled=false` (`None`) | when **not** muted |
    | Output | "Saída" | the device name, or "—" | always |
    | Pomodoro | "Pomodoro" | "25 min", or `fmt_clock(left)` while running | while running |
    | Awake | "Manter acordado" | "Ligado"/"Desligado" | when on |
    | Capture | "Capturar tela" | "" | never |

  - `battery_rows(devices: &[(DeviceInfo, Option<BatteryReading>)]) -> Vec<BatteryRow>`. Includes hidden devices, in `display_order`. The tone is the same rule as the strip.
- Formatters:
  - `fmt_clock(d: Duration) -> String`: "3:05", or "1:02:03" at an hour or more.
  - `fmt_mem(used_gb: f32, total_gb: f32) -> String`: "7,8 / 15,9 GB", pt-BR decimal comma, 1 decimal.

**Steps:**
- [ ] **Tests:**
  - `tiles_labels_and_states`: Mic `Some(true)` → sublabel "Mudo", active false. `None` → "Sem microfone", enabled false. Pomodoro `Some(1499 s)` → "24:59", active.
  - `fmt_clock_cases`: 185 s → "3:05", 3723 s → "1:02:03", 0 → "0:00".
  - `fmt_mem_comma`: (7.84, 15.9) → "7,8 / 15,9 GB".
  - `action_wparam_roundtrip`: every variant.
  - `battery_rows_keep_hidden_and_order`.
- [ ] **Implement.** Run `cargo test`; everything is green, with no warnings.
- [ ] **Commit:** `feat: panel model, formatting and M2 scaffolding`.

### Task 2: Panel window, layout, rendering (parallel after 1)

**Files:**
- src/panel/layout.rs
- src/panel/render.rs
- src/panel/window.rs
- new src/bin/paneldemo.rs

**Visual values** (px at 96 DPI; scale with `geometry::scale`), from the chosen board:
- **Panel:**
  - width 380, corner radius 10 (DWM `DWMWA_WINDOW_CORNER_PREFERENCE=DWMWCP_ROUND`, plus the DWM shadow),
  - background `#2C2C2E` dark / `#F3F3F3` light, 1 px border `rgba(255,255,255,0.10)` dark / `rgba(0,0,0,0.08)` light.
- **Tiles:**
  - padding 16, a 3-column grid with gap 8; tile height 72, radius 8, inner padding 10,
  - Segoe Fluent icon 18 px at the top-left, label 12 px at the bottom-left, sublabel 11.5 px muted under it,
  - colors: active background `#60CDFF` with foreground `#0B1A22`; inactive background `rgba(255,255,255,0.08)` dark / `rgba(0,0,0,0.05)` light; disabled at 40% opacity.
  - glyphs: Mic E720 (muted: F781), Output E7F5, Pomodoro E916, Awake E708, Capture E924.
- **Batteries section:**
  - padding 16, gap 10, title "Baterias" 12 px semibold muted,
  - row: kind icon 16 · a 118 px column with name 13 px over model 11.5 px muted · a flex bar 6 px high, radius 3, track `rgba(…,0.12)`, accent fill (low tone uses the strip's low color) · a 64 px right column with "93%" over the state word.
  - no devices → the single line "Nenhum aparelho".
- **Media card:**
  - margin 0 16, padding 10, radius 8, background `rgba(…,0.06)`,
  - a 40×40 thumbnail with radius 6, or a placeholder (background `#4A3470`, music glyph EC4F `#D3B8FF`),
  - title 13 px, subtitle 12 px muted, both ellipsized,
  - prev/next round buttons 32, play/pause 36 with background white and dark glyph (E768 play, E769 pause, E892 prev, E893 next),
  - when `position` is set, a 3 px progress line under the text.
  - `media=None` → the same card with the placeholder and "Nada tocando", buttons disabled.
- **System footer:**
  - margin-top 16, padding 12/16, background `rgba(0,0,0,0.18)` (light: `rgba(0,0,0,0.04)`), top border,
  - 3 columns CPU / Memória / GPU: label 12 px muted, value 14 px semibold ("14%", `fmt_mem`, "—" when `None`),
  - CPU and GPU get a 44×16 sparkline from the history.

**Interfaces:**
- `layout::Layout { size: (i32, i32), tiles: Vec<(TileId, Rect)>, battery_rows: Vec<Rect>, media_card: Rect, media_buttons: [(PanelAction, Rect); 3], system: Rect }`.
- `layout::layout(model: &PanelModel, dpi: u32) -> Layout`. The height grows with the battery rows.
- `layout::hit_test(l: &Layout, x: i32, y: i32) -> Option<PanelAction>`. Disabled tiles and buttons do not hit.
- `layout::panel_rect(anchor_right: i32, taskbar_top: i32, size: (i32, i32), work: Rect, dpi: u32) -> Rect`. Right edge = `anchor_right`; bottom = `taskbar_top - scale(10)`; then clamped inside `work`.
- `layout::focus_order(l: &Layout, model: &PanelModel) -> Vec<PanelAction>`: the enabled tiles in order, then prev, play, next.
- `window::WM_APP_PANEL_ACTION = WM_APP + 5` (wparam = `PanelAction::to_wparam`) and `window::WM_APP_PANEL_CLOSED = WM_APP + 6`.
- `window::PanelWindow`:
  - `open(owner: HWND, anchor_right: i32, taskbar_top: i32, model: &PanelModel, theme: Theme, dpi: u32) -> Result<PanelWindow>`. It is a popup with `WS_EX_TOOLWINDOW | WS_EX_TOPMOST`, is activated and gets the keyboard focus.
  - `update(&mut self, model: &PanelModel)` redraws only when the model differs, resizing if the height changed.
  - `close(self)` (and `Drop`) destroys the window and releases all D2D/DWrite objects.
  - On `WM_ACTIVATE` inactive or Esc it posts `WM_APP_PANEL_CLOSED`. It does not destroy itself: the app does.
  - The mouse uses `hit_test` with a hover highlight. The keyboard uses `focus_order`, with a 2 px focus ring.

**Steps:**
- [ ] **Tests (layout is pure):**
  - `layout_width_380_at_96_and_570_at_144`.
  - `tiles_grid_3_columns`: inner width 380 − 32 = 348; minus 2 gaps of 8 = 332, split into the columns 111, 111, 110. So tile 0 = Rect{16, 16, 127, 88}, tile 1 starts at 135, tile 2 = {254, 16, 364, 88}, and tile 3 starts a new row at y = 96.
  - `hit_test_tile_and_media_buttons`, `disabled_tile_does_not_hit`.
  - `panel_rect_clamped_to_work_area`: anchor_right 1400 on a work area 0,0,1366,728 → right ≤ 1366; bottom = 728 − 10 when `taskbar_top` = 728.
  - `height_grows_with_battery_rows`.
- [ ] **Implement** window and render: D2D `SOFTWARE` HWND render target, DirectWrite "Segoe UI Variable Text" plus "Segoe Fluent Icons".
- [ ] **paneldemo:**
  - opens the panel with a fake model: 2 batteries, media "Lofi beats / Playlist de foco" playing at 1:20/3:05, CPU 14% with a history, memory 7.8/15.9, GPU 3%,
  - anchored above the strip's usual position: anchor_right = tray_left − 2, from `locate::find_taskbar`,
  - prints every `PanelAction`, closes on deactivate or Esc and exits.
  - Your shell cannot see the desktop: build it and run the unit tests only. The coordinator runs the demo.
- [ ] **Commit:** `feat: quick-settings panel window with layout and Direct2D rendering`.

### Task 3: Audio service (parallel after 1)

**Files:** src/services/audio.rs.

**Interfaces:**
- `mic_muted() -> Option<bool>`: the default capture endpoint (`eCapture`, `eConsole`) through `IAudioEndpointVolume::GetMute`. `None` when there is no device.
- `set_mic_muted(muted: bool) -> windows::core::Result<()>`.
- `output_devices() -> Vec<(String /*id*/, String /*friendly name*/)>`: the active render endpoints.
- `default_output() -> Option<(String, String)>`.
- `cycle_target(devices: &[(String, String)], current_id: Option<&str>) -> Option<usize>`. Pure: the next index, wrapping; `None` when there are fewer than 2 devices.
- `cycle_output() -> CycleResult { Switched(String), Unchanged, OpenedSettings }`. It sets the default for eConsole, eMultimedia and eCommunications through the undocumented `IPolicyConfig`. Clean-room: declare the interface from its public description (IID `F8679F50-850A-41CF-9C72-430F290290C8`, CLSID `870AF99C-171D-4F9E-AF0D-E63DF40C2BC9`, `SetDefaultEndpoint(id, role)` at vtable slot 13). Any failure → `ShellExecuteW("ms-settings:sound")` → `OpenedSettings`.
- `MicWatch::start(notify: HWND, msg: u32) -> Option<MicWatch>`. It registers an `IAudioEndpointVolumeCallback` that posts `msg` on a mute change; `Drop` unregisters.
- `services::WM_APP_MIC = WM_APP + 7`, defined in services/mod.rs.
- Every function expects COM already initialized on the calling thread (the UI thread is STA; the app does it in Task 6). Document this.

**Steps:**
- [ ] **Tests:** `cycle_target` covers 0, 1, 2 and 3 devices, and a current id absent from the list (→ 0).
- [ ] **Implement.** Then run an `#[ignore]` smoke test that prints `mic_muted`, `output_devices` and `default_output` (it does not switch). Report its output.
- [ ] **Commit:** `feat: microphone mute and output device cycling`.

### Task 4: Media service (parallel after 1)

**Files:** src/services/media.rs.

**Interfaces:**
- `services::WM_APP_MEDIA = WM_APP + 8`.
- `enum MediaCommand { Prev, PlayPause, Next }`.
- `MediaService::start(notify: HWND, msg: u32) -> MediaService`.
  - It spawns a thread (MTA) that requests `GlobalSystemMediaTransportControlsSessionManager`, subscribes to `CurrentSessionChanged` and, for the current session, to `MediaPropertiesChanged`, `PlaybackInfoChanged` and `TimelinePropertiesChanged`.
  - On every event it rebuilds the snapshot and posts `msg`. It does not poll.
- `snapshot(&self) -> Option<MediaView>`, through an `Arc<Mutex<..>>`.
- `send(&self, cmd: MediaCommand)`. The command goes over a channel to the thread, which calls `TrySkipPrevious/TryTogglePlayPause/TrySkipNext`.
- `Drop` unsubscribes, stops and joins within about 1 s.
- Thumbnail: if the session has one, read the stream, decode it with WIC, scale it to 80×80 and convert it to premultiplied BGRA (`Thumbnail`). On any failure → `None`.
- Pure helper: `media_view(title, artist, album, playing, position, duration) -> Option<MediaView>`.
  - empty title and no session → `None`,
  - subtitle = artist, else album,
  - position = `Some` only when duration > 0.

**Steps:**
- [ ] **Tests:** `media_view` covers the subtitle fallback, a zero duration → no position, and `no_session_maps_to_none`.
- [ ] **Implement.** Then run an `#[ignore]` smoke test that starts the service for 5 s and prints the snapshots. Report the output; the owner may have nothing playing.
- [ ] **Commit:** `feat: media session service (GSMTC)`.

### Task 5: System sampler, Pomodoro, keep-awake, notify (parallel after 1)

**Files:**
- src/services/system.rs
- src/services/pomodoro.rs
- src/services/awake.rs
- src/services/notify.rs

**Interfaces:**
- **system:**
  - `services::WM_APP_SYSTEM = WM_APP + 9`.
  - `CpuTimes { idle: u64, kernel: u64, user: u64 }`.
  - `cpu_percent(prev: CpuTimes, cur: CpuTimes) -> u8`, where busy = (kernel + user − idle) deltas.
  - `gpu_percent(engine_3d: &[f64]) -> u8`: the sum of the "engtype_3D" instance values, clamped to 100.
  - `SystemSampler::start(notify: HWND, msg: u32, period: Duration) -> SystemSampler`. Every period it reads `GetSystemTimes`, `GlobalMemoryStatusEx` and PDH `\GPU Engine(*engtype_3D)\Utilization Percentage`. It keeps 30-sample histories and posts `msg`.
  - `snapshot(&self) -> SystemView`. `Drop` stops and joins.
  - PDH missing → `gpu = None`.
- **pomodoro:**
  - `DURATION: Duration = 25 min`.
  - `duration() -> Duration` returns `DURATION`. Only in debug builds, the env var `BARHUB_POMODORO_SECS` overrides it, for the live test.
  - `Pomodoro::default()`, `toggle(&mut self, now: Instant)` (start, or cancel when running), `remaining(&self, now) -> Option<Duration>`, `take_finished(&mut self, now) -> bool` (true exactly once when the time is up; it then resets).
- **awake:** `KeepAwake::default()`, `set(&mut self, on: bool)` (`SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED)` / `ES_CONTINUOUS`), `is_on()`. `Drop` clears it.
- **notify:** `balloon(owner: HWND, title: &str, text: &str)`.
  - It adds a temporary notify icon (uid 900), shows an `NIF_INFO` balloon and removes the icon after 10 s, using a timer id the app forwards to `notify::on_timer(owner, id) -> bool`.
  - M3 replaces this with real toasts.

**Steps:**
- [ ] **Tests:**
  - `cpu_percent_basic`: idle 50 of 100 total → 50.
  - `gpu_sum_clamped`.
  - `pomodoro_toggle_remaining_finished_once`: use fake `Instant`s with `now + Duration`.
  - `keep_awake_state`: the state flag only.
- [ ] **Implement.** Then run an `#[ignore]` smoke test that samples the system 3× at 1 s and prints the values.
- [ ] **Commit:** `feat: system sampler, pomodoro, keep-awake and balloon notify`.

### Task 6: Wire the panel into the app (one worker, after 2–5)

**Files:** src/app.rs (plus small hooks in the panel or services if needed; list them).

**Behaviour:**
- **COM:** the UI thread calls `CoInitializeEx(COINIT_APARTMENTTHREADED)` at startup, if it does not already.
- **Left click on the strip or a tray icon:** toggle the panel.
  - Click guard: ignore an open request that arrives within 300 ms after the panel closed through deactivation. This is a pure helper, `should_open(now, last_closed_by_deactivate: Option<Instant>) -> bool`.
- **On open:**
  - build the `PanelModel` from `State`, with all known devices including hidden ones,
  - read `mic_muted`/`default_output`,
  - start `MediaService`, `SystemSampler` (1 s) and `MicWatch`,
  - start a 1 s UI timer only if the Pomodoro is running, to refresh its tile,
  - open the panel anchored at the strip's right edge (or the tray area when in fallback) and `taskbar_top`.
- **On `WM_APP_MEDIA`/`SYSTEM`/`MIC`/readings:** rebuild the model and call `update`.
- **Actions:**
  - Mic → toggle.
  - Output → `cycle_output`.
  - Pomodoro → toggle. Schedule a one-shot timer at the end. When it fires: `take_finished` → `balloon("Pomodoro", "Tempo! Faça uma pausa.")`.
  - Awake → toggle.
  - Capture → close the panel, then `ShellExecuteW("ms-screenclip:")`.
  - Media → `send`.
- **On `WM_APP_PANEL_CLOSED`, Esc or a toggle:** close the panel; drop the media service, the sampler, the mic watch and the 1 s timer.
- **Exit:** clear keep-awake and remove any balloon icon.

**Steps:**
- [ ] **Tests:** `click_within_300ms_of_deactivate_close_does_not_reopen` (via `should_open`); the model builder includes hidden devices.
- [ ] **Implement.** Run `cargo test` and `cargo build --release`.
- [ ] **Commit:** `feat: open the quick-settings panel from the bar`.

### Task 7: Live verification and memory (coordinator, owner's desktop)

- [ ] Run paneldemo, then the release app. Click the numbers → the panel appears above them, right-aligned, and looks like the board. Click again → it closes. Click outside → it closes. Esc → it closes. Tab/Enter work.
- [ ] Tiles:
  - Mic mute shows in the Windows sound settings and back.
  - Output cycles, or the settings open.
  - Pomodoro counts down (test with a temporarily shortened duration via `BARHUB_POMODORO_SECS`, a debug-only env var added in Task 5) and the balloon appears.
  - Keep-awake: check `powercfg /requests` shows barhub.
  - Capture opens the Snipping Tool.
- [ ] Media: play something (browser or Spotify) → title, progress, play/pause and next work. Close the player → "Nada tocando".
- [ ] System values look plausible next to Task Manager.
- [ ] Memory: private bytes before opening, with the panel open, and 5 s after closing (target: closed ≤ 15 MB; after close within 2 MB of before). Thread count back to the pre-open number.
- [ ] Test on the 1366×768 monitor if available. Update README and push.
