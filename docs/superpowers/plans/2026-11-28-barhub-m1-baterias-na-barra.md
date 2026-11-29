# barHub M1 — Real batteries in the taskbar — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Rust app that reads the battery of the owner's MCHOSE V9 PRO headset and Rapoo mouse from their 2.4 GHz receivers and shows "icon + NN%" for each in the Windows 11 taskbar, just left of the tray, never covering Windows' own icons, with a tray-icon fallback.

**Architecture:**
- One process.
- Reader threads (one per device) talk HID through `hidapi` and push `BatteryReading`s over an `mpsc` channel. They wake the UI thread with `PostMessageW`.
- The UI thread owns a layered child window of `Shell_TrayWnd`. It renders with Direct2D/DirectWrite and redraws only when a displayed value changes.
- Pure logic (protocol decoding, label rules, layout math) lives in small modules with unit tests. Win32/COM code stays in thin modules that are verified by hand.

**Tech Stack:**
- Rust stable, target `x86_64-pc-windows-gnu` (no Visual Studio needed).
- Crates:
  - `windows` (Win32, Direct2D, DirectWrite, UI Automation),
  - `hidapi` 2.x with `windows-native` (pure-Rust HID backend),
  - `log`.

**Spec:** `docs/superpowers/specs/2026-11-28-barhub-design.md` (Portuguese). Executors read both documents.

**Later plans (not this one):**
- M2: panel and services (spec §6.5).
- M3: config file, notifications, time estimate, start with Windows (spec §6.4, §6.6, §6.7).

## Global Constraints

- Windows 11 x64. The owner's machine has 1920×1080 primary and 1366×768 secondary displays at 100% scale, centered taskbar.
- Memory target: ≤ 15 MB private bytes when idle (target, not hard limit). CPU ≈ 0% when idle. No busy loops. Redraw only on change.
- Never cover Windows' taskbar icons (center buttons, tray, Widgets). If space runs out: Full → Compact (numbers only) → Fallback (tray icons).
- Do not copy or line-by-line translate BatteryHub (GPL-3) source. Reading its `docs/*.md` is allowed. Every protocol decoder gets a one-line provenance comment.
- Code identifiers and comments in English. Small single-purpose modules. `unsafe` only inside thin Win32/COM/HID wrappers. Threads + channels, no async runtime.
- The UI thread must never block on I/O. The strip window is a child of Explorer's taskbar, and a blocked UI thread can stall Explorer.
- Devices:
  - Headset MCHOSE V9 PRO, USB `291D:385D`, vendor collection usage page `0xFF90`, usage `0x0001`.
  - Mouse Rapoo, USB `24AE:1413`, vendor collection usage page `0xFF00`, usage `0x0002`.
- Low-battery threshold: below 20% → amber `#f7b955` (dark theme) / `#b06d00` (light theme). Charging → lightning glyph. Disconnected → dimmed icon + "—".
- User-visible strings in Portuguese (pt-BR).

## Review Focus

1. **Receiver unplugged or headset powered off while running:** the item shows "—" or a dimmed last value within ~2 s and recovers by itself on replug, with no restart. Pinned by tests in Task 1 (`merge`, `should_emit`) and Task 5 (manual replug check).
2. **Headset goes to sleep (`state 0x1A`):** keep the last percent, dimmed. Never show 0% or "—" for sleep. Pinned in Task 1 (`merge_keeps_percent_when_sleeping`).
3. **Other reports on the same HID collection** (mouse motion, report `0x08`, short frames): ignored, no flicker. Pinned in Tasks 2 and 3 (wrong-ID / short-frame tests).
4. **Many apps open, so center buttons approach the tray:** switch to Compact, then Fallback, never overlap. Pinned in Task 6 (`choose_mode` tests) and Task 10 (manual check).
5. **Explorer restarts** (`taskkill /f /im explorer.exe` then `start explorer`): the strip comes back on `TaskbarCreated`. Pinned in Task 10 (manual check).

---

## File Structure

```
Cargo.toml                       crate "barhub"; bins: barhub (main.rs), hidprobe, taskbarprobe
src/lib.rs                       module declarations (shared by bins and tests)
src/model.rs                     DeviceId, DeviceKind, DeviceInfo, BatteryState, BatteryReading, merge, should_emit
src/strip_text.rs                StripItem, Tone, strip_item() — what the bar shows for a reading
src/protocol/mod.rs              Decoded type alias
src/protocol/mchose.rs           MCHOSE constants, query_frame(), decode()
src/protocol/rapoo.rs            Rapoo constants, decode()
src/readers/mod.rs               BatteryReader trait, RescanSignal, spawn_all()
src/readers/hid_util.rs          open_collection() over hidapi
src/readers/mchose.rs            MchoseReader
src/readers/rapoo.rs             RapooReader
src/taskbar/mod.rs
src/taskbar/geometry.rs          Rect, StripMode, choose_mode(), strip_rect(), fallback_free_left()
src/taskbar/locate.rs            find_taskbar() -> TaskbarInfo
src/taskbar/free_space.rs        last_app_button_right() via UI Automation
src/taskbar/theme.rs             Theme, current_theme()
src/taskbar/strip_window.rs      StripWindow: layered child window + D2D/DWrite rendering + tooltip
src/fallback_tray.rs             FallbackTray: one Shell_NotifyIcon per device
src/app.rs                       State (pure) + run(): UI-thread message handling, mode switching
src/single_instance.rs           acquire() named mutex
src/logging.rs                   file logger with 1 MB rotation
src/main.rs                      entry point (windows subsystem)
src/bin/hidprobe.rs              hardware investigation CLI
src/bin/taskbarprobe.rs          prints taskbar/tray/free-space geometry
docs/hardware-notes.md           captured frames + findings from real devices
```

**Parallelism (for Orca workers):**
- Task 1 first.
- Then Tasks 2, 3, 6, 7, 8 and 9 can run in parallel.
- Task 4 needs 2 and 3, plus the real hardware. The main agent does it on the owner's machine.
- Task 5 needs 4.
- Task 10 needs everything before it.
- Task 11 is last.

---

### Task 1: Toolchain, crate scaffold, core model and strip label rules

**Files:**
- Create: `Cargo.toml`, `src/lib.rs`, `src/model.rs`, `src/strip_text.rs`, `src/main.rs` (stub `fn main() {}` for now)

**Interfaces:**
- Produces:
  - `model::DeviceId(pub &'static str)`, deriving `Clone, Copy, Debug, PartialEq, Eq, Hash`. Constants: `model::HEADSET = DeviceId("mchose-v9pro")` and `model::MOUSE = DeviceId("rapoo-1413")`.
  - `model::DeviceKind { Headset, Mouse }`.
  - `model::DeviceInfo { id: DeviceId, kind: DeviceKind, name: &'static str, model: &'static str }`. The names are `"Fone"` and `"Mouse"`. The models are `"MCHOSE V9 PRO"` and `"Rapoo"`.
  - `model::BatteryState { Discharging, Charging, Full, Sleeping, Disconnected, Unknown }`.
  - `model::BatteryReading { device: DeviceId, percent: Option<u8>, state: BatteryState, at: std::time::SystemTime }`.
  - `model::merge(prev: Option<&BatteryReading>, new: BatteryReading) -> BatteryReading`. It keeps `prev.percent` when `new` is `Sleeping`, or `Disconnected` with `percent == None`.
  - `model::should_emit(last_sent: Option<&BatteryReading>, new: &BatteryReading) -> bool`. True when `percent` or `state` differ. The timestamp is ignored.
  - `strip_text::Tone { Normal, Low, Dimmed }`.
  - `strip_text::StripItem { kind: DeviceKind, text: String, tone: Tone, charging: bool }`.
  - `strip_text::LOW_THRESHOLD: u8 = 20`.
  - `strip_text::strip_item(kind: DeviceKind, reading: Option<&BatteryReading>) -> StripItem`.

- [ ] **Step 1: Install the toolchain**

Run (PowerShell):
```
winget install --id Rustlang.Rustup -e --accept-source-agreements --accept-package-agreements
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu
cargo --version
```
Expected: `cargo 1.x` prints. Open a new shell if `cargo` is not found.

- [ ] **Step 2: Create `Cargo.toml`**

Settings:
- package `barhub`, edition 2021,
- `[lib] path = "src/lib.rs"`,
- dependencies `log = "0.4"`, `hidapi = { version = "2", default-features = false, features = ["windows-native"] }`, `windows` (latest; add features as later tasks need them),
- `[profile.release]`: `opt-level = "s"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.

- [ ] **Step 3: Write the failing tests** in `src/model.rs` and `src/strip_text.rs` (`#[cfg(test)] mod tests`)

```rust
// model.rs
fn r(p: Option<u8>, s: BatteryState) -> BatteryReading { BatteryReading { device: HEADSET, percent: p, state: s, at: SystemTime::UNIX_EPOCH } }
#[test] fn merge_keeps_percent_when_sleeping() { assert_eq!(merge(Some(&r(Some(40), Discharging)), r(None, Sleeping)).percent, Some(40)); }
#[test] fn merge_keeps_percent_when_disconnected_without_value() { assert_eq!(merge(Some(&r(Some(40), Discharging)), r(None, Disconnected)).percent, Some(40)); }
#[test] fn merge_takes_new_percent() { assert_eq!(merge(Some(&r(Some(40), Discharging)), r(Some(39), Discharging)).percent, Some(39)); }
#[test] fn merge_without_prev_is_identity() { assert_eq!(merge(None, r(None, Sleeping)).percent, None); }
#[test] fn emit_on_first_and_on_change_only() {
    assert!(should_emit(None, &r(Some(40), Discharging)));
    assert!(!should_emit(Some(&r(Some(40), Discharging)), &r(Some(40), Discharging)));
    assert!(should_emit(Some(&r(Some(40), Discharging)), &r(Some(40), Charging)));
}
// strip_text.rs
#[test] fn normal() { let i = strip_item(Headset, Some(&r(Some(30), Discharging))); assert_eq!((i.text.as_str(), i.tone, i.charging), ("30%", Tone::Normal, false)); }
#[test] fn low_below_20() { assert_eq!(strip_item(Headset, Some(&r(Some(19), Discharging))).tone, Tone::Low); assert_eq!(strip_item(Headset, Some(&r(Some(20), Discharging))).tone, Tone::Normal); }
#[test] fn charging_flag() { let i = strip_item(Mouse, Some(&r(Some(50), Charging))); assert!(i.charging); assert_eq!(i.tone, Tone::Normal); }
#[test] fn sleeping_is_dimmed_with_value() { let i = strip_item(Headset, Some(&r(Some(40), Sleeping))); assert_eq!((i.text.as_str(), i.tone), ("40%", Tone::Dimmed)); }
#[test] fn disconnected_or_none_is_dash() { assert_eq!(strip_item(Mouse, None).text, "—"); assert_eq!(strip_item(Mouse, Some(&r(None, Disconnected))).tone, Tone::Dimmed); }
#[test] fn disconnected_with_last_value_is_dimmed_value() { assert_eq!(strip_item(Mouse, Some(&r(Some(70), Disconnected))).text, "70%"); }
```

- [ ] **Step 4: Run** `cargo test`. Expected: FAIL to compile (items not defined).

- [ ] **Step 5: Implement the types and functions listed under Produces.** Rules:
  - `Full` maps to `Tone::Normal` and `charging: false`.
  - `Unknown` with a value shows the value as `Normal`.
  - `Unknown` without a value shows "—" as `Dimmed`.

- [ ] **Step 6: Run** `cargo test`. Expected: all pass.

- [ ] **Step 7: Commit** `git add -A && git commit -m "feat: crate scaffold, battery model and strip label rules"`

---

### Task 2: MCHOSE V9 PRO protocol decoder

**Files:**
- Create: `src/protocol/mod.rs`, `src/protocol/mchose.rs`

**Interfaces:**
- Produces:
  - `protocol::Decoded = (Option<u8>, model::BatteryState)`.
  - `mchose::{VID: u16 = 0x291D, PID: u16 = 0x385D, USAGE_PAGE: u16 = 0xFF90, USAGE: u16 = 0x0001}`.
  - `mchose::query_frame() -> [u8; 64]`.
  - `mchose::decode(report: &[u8]) -> Option<Decoded>`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn query_is_55_65_01_padded() { let f = query_frame(); assert_eq!(&f[..3], &[0x55, 0x65, 0x01]); assert!(f[3..].iter().all(|b| *b == 0)); }
#[test] fn discharging_40() { assert_eq!(decode(&[0x55, 0x65, 0x28, 0x02]), Some((Some(40), Discharging))); }
#[test] fn charging() { assert_eq!(decode(&[0x55, 0x65, 0x32, 0x03]), Some((Some(50), Charging))); }
#[test] fn full() { assert_eq!(decode(&[0x55, 0x65, 0x64, 0x04]), Some((Some(100), Full))); }
#[test] fn sleep_has_no_percent() { assert_eq!(decode(&[0x55, 0x65, 0x00, 0x1A]), Some((None, Sleeping))); }
#[test] fn percent_over_100_rejected() { assert_eq!(decode(&[0x55, 0x65, 0x65, 0x02]), None); }
#[test] fn unknown_state_keeps_percent() { assert_eq!(decode(&[0x55, 0x65, 0x28, 0x07]), Some((Some(40), Unknown))); }
#[test] fn wrong_header_or_short_ignored() { assert_eq!(decode(&[0x55, 0x66, 0x28, 0x02]), None); assert_eq!(decode(&[0x55, 0x65, 0x28]), None); }
#[test] fn trailing_padding_ok() { let mut v = vec![0x55, 0x65, 0x28, 0x02]; v.resize(64, 0); assert_eq!(decode(&v), Some((Some(40), Discharging))); }
```

- [ ] **Step 2: Run** `cargo test mchose`. Expected: FAIL (not defined).
- [ ] **Step 3: Implement.**
  - Byte 2 is the percent and byte 3 the state.
  - State mapping: 2 → Discharging, 3 → Charging, 4 → Full, 0x1A → Sleeping (percent ignored), anything else → Unknown.
  - Add the provenance comment: `// Protocol per BatteryHub docs/driver description (BLK, report 0x55 cmd 0x65); reimplemented, not copied.`
- [ ] **Step 4: Run** `cargo test mchose`. Expected: PASS.
- [ ] **Step 5: Commit** `git add src/protocol && git commit -m "feat: MCHOSE V9 PRO battery protocol decoder"`.

---

### Task 3: Rapoo protocol decoder

**Files:**
- Create: `src/protocol/rapoo.rs` (register it in `protocol/mod.rs`)

**Interfaces:**
- Consumes: `protocol::Decoded` (Task 2). If Task 2 hasn't landed, create `protocol/mod.rs` with the same alias.
- Produces:
  - `rapoo::{VID: u16 = 0x24AE, PID: u16 = 0x1413, USAGE_PAGE: u16 = 0xFF00, USAGE: u16 = 0x0002}`.
  - `rapoo::decode(report: &[u8]) -> Option<Decoded>`.

- [ ] **Step 1: Write the failing tests**

```rust
fn hex(s: &str) -> Vec<u8> { s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect() }
#[test] fn receiver_25_discharging() { assert_eq!(decode(&hex("07 20 03 20 03 20 03 01 19 00 04 84 00 17 46 00 02 03 BC")), Some((Some(25), Discharging))); }
#[test] fn receiver_100() { assert_eq!(decode(&hex("07 10 03 40 06 40 06 01 64 00 03 01 00 14 46 01")), Some((Some(100), Discharging))); }
#[test] fn charging_state_2() { assert_eq!(decode(&hex("07 20 03 20 03 20 03 02 32 00 00 00 00 00 00 00")), Some((Some(50), Charging))); }
#[test] fn invalid_state_0_ignored() { assert_eq!(decode(&hex("07 20 03 20 03 20 03 00 32 00 00 00 00 00 00 00")), None); }
#[test] fn other_report_id_ignored() { assert_eq!(decode(&hex("08 20 03 20 03 20 03 01 32 00 00 00 00 00 00 00")), None); }
#[test] fn short_ignored() { assert_eq!(decode(&hex("07 20 03 20 03 20 03 01")), None); }
#[test] fn percent_over_100_ignored() { assert_eq!(decode(&hex("07 20 03 20 03 20 03 01 65 00 00 00 00 00 00 00")), None); }
```

- [ ] **Step 2: Run** `cargo test rapoo`. Expected: FAIL.
- [ ] **Step 3: Implement.**
  - Requires `report[0] == 0x07` and `len >= 9`.
  - State is byte 7: 1 → Discharging, 2 → Charging, anything else → `None`.
  - Percent is byte 8, and must be ≤ 100.
  - Add the provenance comment (BatteryHub `docs/rapoo.md`; reimplemented). Note in the comment that the format is **unverified for PID 1413** until Task 4.
- [ ] **Step 4: Run** `cargo test rapoo`. Expected: PASS.
- [ ] **Step 5: Commit** `git add src/protocol && git commit -m "feat: Rapoo battery report decoder"`.

---

### Task 4: `hidprobe` and hands-on verification on the real receivers (main agent, owner's machine)

**Files:**
- Create: `src/bin/hidprobe.rs`, `docs/hardware-notes.md`
- Modify: `src/protocol/mchose.rs` and `src/protocol/rapoo.rs` (add tests with the real captured frames, and fix the decoders if reality differs)

**Interfaces:**
- Consumes: `mchose::*`, `rapoo::*` (Tasks 2–3).
- Produces: the confirmed (VID, PID, usage page, usage, report length) for each device. Write it in `docs/hardware-notes.md`, and update the constants if it differs.

- [ ] **Step 1: Implement the `hidprobe` CLI.**
  - Usage: `hidprobe <vid:pid> [--seconds N] [--query-mchose]`.
  - It lists every HID collection of that device with `path`, `usage_page`, `usage` and `interface_number`.
  - It then opens each vendor collection (usage page ≥ `0xFF00`), with `read_timeout(500)`, and prints `HH:MM:SS.mmm <usage_page:usage> <hex bytes>` for every input report, for N seconds (default 30).
  - With `--query-mchose`, it writes `query_frame()` to the `0xFF90` collection at start and every 5 s. If a 64-byte write errors, it retries with 65 bytes (`0x55` + 64), and logs which length worked.
- [ ] **Step 2: Run the headset probe:** `cargo run --bin hidprobe -- 291d:385d --seconds 30 --query-mchose`. Expected: frames starting `55 65`. Confirm that `decode()` gives a plausible value, matching the headset's own indicator if it has one.
- [ ] **Step 3: Run the mouse probe:** `cargo run --bin hidprobe -- 24ae:1413 --seconds 60` while moving and clicking the mouse. Then plug in its charging cable for part of the run. Expected per spec: `07 …` frames on `FF00:0002`, where byte 8 is the percent and byte 7 changes 1→2 when charging.
- [ ] **Step 4: If the Rapoo frames differ, investigate.**
  - Diff the frames across idle, moving and charging. Find the byte that tracks battery and the byte that tracks charging. Check the other vendor collections (`COL05`–`COL0A`, `MI_02`).
  - Update `rapoo::decode`, the constants and the provenance comment to match.
  - If no battery data appears passively, record that in `docs/hardware-notes.md`, keep the mouse showing "—", and report to the owner. Do not block Task 5 for the headset.
- [ ] **Step 5: Record findings in `docs/hardware-notes.md`:**
  - the collections list,
  - which collection carries battery data,
  - the report length,
  - 3 or more real frames per device with their meaning.
- [ ] **Step 6: Add the real frames as unit tests** (`real_frame_*`) in the decoder modules, with the expected values from Step 2/3. Run `cargo test`. Expected: PASS.
- [ ] **Step 7: Commit** `git add -A && git commit -m "test: verify battery protocols on real receivers; add hidprobe"`.

---

### Task 5: Reader threads

**Files:**
- Create: `src/readers/mod.rs`, `src/readers/hid_util.rs`, `src/readers/mchose.rs`, `src/readers/rapoo.rs`

**Interfaces:**
- Consumes: `model::*` (Task 1), `mchose::*`, `rapoo::*` (Tasks 2–4).
- Produces:
  - `readers::BatteryReader` trait: `fn info(&self) -> DeviceInfo; fn run(self: Box<Self>, ctx: ReaderCtx)`.
  - `readers::ReaderCtx { tx: Sender<BatteryReading>, notify: Arc<dyn Fn() + Send + Sync>, rescan: RescanSignal, stop: Arc<AtomicBool> }`, deriving `Clone`.
  - `readers::RescanSignal`: `Clone`, with `fn new() -> Self`, `fn notify(&self)` and `fn wait(&self, timeout: Duration)`. It wraps `Arc<(Mutex<u64>, Condvar)>`, and `wait` returns early when `notify` bumps the generation.
  - `readers::spawn_all(ctx: ReaderCtx) -> Vec<JoinHandle<()>>`. It spawns `MchoseReader` and `RapooReader`.
  - `readers::all_devices() -> Vec<DeviceInfo>` (headset first, then mouse).
  - `hid_util::open_collection(api: &mut HidApi, vid: u16, pid: u16, usage_page: u16, usage: u16) -> Option<HidDevice>`.

- [ ] **Step 1: Write the failing test** for `RescanSignal` in `readers/mod.rs`:

```rust
#[test] fn rescan_wakes_waiter_early() {
    let s = RescanSignal::new(); let s2 = s.clone();
    let t = std::thread::spawn(move || { let t0 = Instant::now(); s2.wait(Duration::from_secs(10)); t0.elapsed() });
    std::thread::sleep(Duration::from_millis(100)); s.notify();
    assert!(t.join().unwrap() < Duration::from_secs(2));
}
```

- [ ] **Step 2: Run** `cargo test rescan`. Expected: FAIL.
- [ ] **Step 3: Implement `RescanSignal`, `hid_util::open_collection`** (`HidApi::refresh_devices`, then match all four ids from `device_list()` and open by `path`) **and `spawn_all`/`all_devices`.**
- [ ] **Step 4: Implement `MchoseReader::run`.**
  - Loop until `stop`. Open the collection.
    - If it is absent: emit `Disconnected` (only via `should_emit`), then `rescan.wait(60s)` and loop.
    - If it is present: write `query_frame()` (length as found in Task 4), then loop `read_timeout(1000)` → `decode` → build a reading → `should_emit` → `tx.send` + `notify()`.
  - Re-query every 60 s.
  - On a read/write error: emit `Disconnected` and drop the handle.
- [ ] **Step 5: Implement `RapooReader::run`.** Same loop shape, but passive: no writes.
- [ ] **Step 6: Run** `cargo test`. Expected: PASS.
- [ ] **Step 7: Manual check.** Add a `--readers-only` path to `main.rs`, compiled only under `cfg(debug_assertions)`, that prints readings to stdout. Run it, unplug and replug each receiver, and power-cycle the headset. Expected: `Disconnected` on unplug, and a value back within 60 s of replug (the fallback wait). Task 10 shortens this with `WM_DEVICECHANGE`.
- [ ] **Step 8: Commit** `git add -A && git commit -m "feat: battery reader threads with rescan signal"`.

---

### Task 6: Taskbar geometry (pure)

**Files:**
- Create: `src/taskbar/mod.rs`, `src/taskbar/geometry.rs`

**Interfaces:**
- Produces:
  - `geometry::Rect { left: i32, top: i32, right: i32, bottom: i32 }`, deriving `Clone, Copy, Debug, PartialEq`.
  - `geometry::StripMode { Full, Compact, Fallback }`.
  - `geometry::scale(px_at_96: i32, dpi: u32) -> i32`.
  - `geometry::GAP_PX: i32 = 8`.
  - `geometry::choose_mode(free_left: i32, tray_left: i32, full_w: i32, compact_w: i32, dpi: u32) -> StripMode`. Available space = `tray_left - free_left - 2*scale(GAP_PX)`.
  - `geometry::strip_rect(taskbar: Rect, tray_left: i32, width: i32, dpi: u32) -> Rect`. Right edge = `tray_left - scale(2)`. It spans the full taskbar height. Coordinates are client-relative to the taskbar.
  - `geometry::fallback_free_left(taskbar: Rect, dpi: u32) -> i32` = `taskbar.left + width/2 + scale(300)`. This is the conservative estimate used when UI Automation fails.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn full_when_room() { assert_eq!(choose_mode(748, 1105, 150, 100, 96), StripMode::Full); }
#[test] fn compact_when_tight() { assert_eq!(choose_mode(960, 1105, 150, 100, 96), StripMode::Compact); } // avail 129
#[test] fn fallback_when_no_room() { assert_eq!(choose_mode(1040, 1105, 150, 100, 96), StripMode::Fallback); } // avail 49
#[test] fn gap_scales_with_dpi() { assert_eq!(scale(8, 144), 12); assert_eq!(choose_mode(748, 1105, 333, 100, 144), StripMode::Full); assert_eq!(choose_mode(748, 1105, 334, 100, 144), StripMode::Compact); }
#[test] fn strip_sits_left_of_tray() { let r = strip_rect(Rect { left: 0, top: 0, right: 1920, bottom: 48 }, 1680, 120, 96); assert_eq!(r, Rect { left: 1558, top: 0, right: 1678, bottom: 48 }); }
#[test] fn fallback_estimate() { assert_eq!(fallback_free_left(Rect { left: 0, top: 0, right: 1920, bottom: 48 }, 96), 1260); }
```

- [ ] **Step 2: Run** `cargo test geometry`. Expected: FAIL.
- [ ] **Step 3: Implement.** `scale` rounds to nearest (`(px * dpi + 48) / 96`).
- [ ] **Step 4: Run** `cargo test geometry`. Expected: PASS.
- [ ] **Step 5: Commit** `git add src/taskbar && git commit -m "feat: taskbar layout math"`.

---

### Task 7: Locate the taskbar and measure free space (Win32 + UI Automation)

**Files:**
- Create: `src/taskbar/locate.rs`, `src/taskbar/free_space.rs`, `src/bin/taskbarprobe.rs`

**Interfaces:**
- Consumes: `geometry::{Rect, fallback_free_left}` (Task 6).
- Produces:
  - `locate::TaskbarInfo { taskbar_hwnd: HWND, taskbar: Rect /*screen*/, tray_left: i32 /*client x*/, dpi: u32 }`.
  - `locate::find_taskbar() -> Option<TaskbarInfo>`. It uses `FindWindowW("Shell_TrayWnd")`, then `FindWindowExW(.., "TrayNotifyWnd")`, `GetWindowRect` and `GetDpiForWindow`.
  - `free_space::last_app_button_right(taskbar_hwnd: HWND, tray_left_screen: i32, exclude: HWND) -> Option<i32>` (client x). It creates `CUIAutomation` and calls `ElementFromHandle(taskbar)`. Then `FindAll(TreeScope_Descendants, ControlType == Button)`, keeping elements whose bounding rect has `right <= tray_left_screen` and is not inside `exclude`'s rect, and returns the max `right`. COM is initialized and released inside the call. Nothing is cached between calls.

- [ ] **Step 1: Implement `find_taskbar`** and **`last_app_button_right`** as specified.
- [ ] **Step 2: Implement the `taskbarprobe` bin.** It prints `TaskbarInfo`, `last_app_button_right` and `fallback_free_left`, plus the time the UIA call took.
- [ ] **Step 3: Manual check** with `cargo run --bin taskbarprobe`, 3 runs:
  - with few apps open,
  - with ~10 apps open,
  - with the taskbar set to left alignment (Settings → Personalization → Taskbar → Taskbar behaviors), then set it back.

  Expected:
  - `tray_left` matches the left edge of the `^` chevron (if `TrayNotifyWnd` starts to the right of the chevron, document it and subtract the chevron width from `GetWindowRect` of the chevron button found via UIA),
  - `last_app_button_right` grows with more apps,
  - the UIA call takes < 100 ms.

  Write the numbers in `docs/hardware-notes.md` under "Taskbar".
- [ ] **Step 4: Commit** `git add -A && git commit -m "feat: locate taskbar and measure free space via UIA"`.

---

### Task 8: Strip window rendering

**Files:**
- Create: `src/taskbar/theme.rs`, `src/taskbar/strip_window.rs`

**Interfaces:**
- Consumes: `strip_text::{StripItem, Tone}` (Task 1), `geometry::{Rect, scale}` (Task 6).
- Produces:
  - `theme::Theme { Light, Dark }`.
  - `theme::current_theme() -> Theme`. It reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme` (1 = Light; missing = Dark).
  - `strip_window::WM_APP_STRIP_CLICK: u32 = WM_APP + 3`. `wparam` 0 = left and 1 = right, plus screen coordinates packed in `lparam`.
  - `strip_window::StripWindow::create(parent: HWND, notify_target: HWND) -> windows::core::Result<StripWindow>`.
  - `StripWindow::measure(&self, items: &[StripItem], dpi: u32) -> (i32 /*full_w*/, i32 /*compact_w*/)`.
  - `StripWindow::show(&mut self, rect: Rect, items: &[StripItem], compact: bool, theme: Theme, dpi: u32)`.
  - `StripWindow::set_tooltip(&mut self, text: &str)`.
  - `StripWindow::hide(&mut self)`.
  - `StripWindow::hwnd(&self) -> HWND`.

- [ ] **Step 1: Implement `current_theme`.**
- [ ] **Step 2: Implement `StripWindow`.**
  - Window class `barHubStrip`, created `WS_CHILD | WS_VISIBLE` with `WS_EX_LAYERED | WS_EX_TOOLWINDOW` and parented to `parent` (the taskbar).
  - Rendering: Direct2D `ID2D1DCRenderTarget` into a 32-bpp premultiplied DIB, then `UpdateLayeredWindow` with per-pixel alpha.
  - Text uses DirectWrite "Segoe UI Variable Text" at `12 DIP` scaled by dpi. Icons use "Segoe Fluent Icons" glyphs (headphone, mouse, lightning); the implementer picks code points and checks them visually.
  - Layout per item: `icon 6px number`, with `14px` between items (scaled). Compact mode drops the device icons but keeps the lightning when charging.
  - Colors:
    - Dark theme text `#ffffff`, light theme text `#1b1b1b`.
    - `Tone::Low` → `#f7b955` dark / `#b06d00` light.
    - `Tone::Dimmed` → text color at 50% alpha.
  - Tooltip: a `TOOLTIPS_CLASS` tool covering the window.
  - Left and right clicks are posted to `notify_target` as `WM_APP_STRIP_CLICK`.
  - D2D factory and text formats are created once. The DIB is re-created only when the size changes.
- [ ] **Step 3: Manual check.** Add a `--demo` path in `main.rs` (debug builds only) that creates the window on the real taskbar at `strip_rect(..)` with fixed items: `30%` headset, `93%` mouse, then `12%` low and `—` disconnected. Toggle the Windows theme dark/light. Expected:
  - it renders crisp and vertically centered like the clock,
  - the transparent background matches the taskbar,
  - the colors follow the theme,
  - the tooltip appears on hover.

  Take a screenshot and save it to `docs/img/m1-strip.png`.
- [ ] **Step 4: Commit** `git add -A && git commit -m "feat: layered strip window rendered with Direct2D"`.

---

### Task 9: Fallback tray icons

**Files:**
- Create: `src/fallback_tray.rs`

**Interfaces:**
- Consumes: `strip_text::StripItem` (Task 1), `model::DeviceInfo` (Task 1).
- Produces:
  - `fallback_tray::WM_APP_TRAY: u32 = WM_APP + 2`.
  - `fallback_tray::FallbackTray::new(owner: HWND) -> FallbackTray`.
  - `FallbackTray::show(&mut self, items: &[(DeviceInfo, StripItem, String /*tooltip*/)], dpi: u32)`. It adds or modifies one icon per device, with `uID` = index and `uCallbackMessage = WM_APP_TRAY`.
  - `FallbackTray::hide(&mut self)` (NIM_DELETE all).
  - `FallbackTray::show_pin_hint_once(&mut self, state_dir: &Path)`. It sends a balloon (`NIF_INFO`) titled `barHub está na bandeja` with the text `Arraste os ícones do barHub para fora da setinha ^ para deixá-los sempre visíveis.`, then creates the marker file `state_dir/pin_hint_shown` so it never repeats.

- [ ] **Step 1: Implement icon drawing.** Draw a 16×16 icon (scaled by dpi) with just the number (no `%`) via GDI or D2D into an `HICON`, using the same color rules as Task 8. "—" when no value.
- [ ] **Step 2: Implement `show`/`hide`/`show_pin_hint_once`.** Destroy the old `HICON`s on modify, so they don't leak.
- [ ] **Step 3: Manual check** via a `--demo-tray` path (debug builds only). Expected:
  - two icons appear (in the `^` overflow by default),
  - the tooltips are correct,
  - the balloon shows once, and on a second run does not.
- [ ] **Step 4: Commit** `git add -A && git commit -m "feat: fallback tray icons with one-time pin hint"`.

---

### Task 10: App wiring

**Files:**
- Create: `src/app.rs`, `src/single_instance.rs`, `src/logging.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: everything above.
- Produces:
  - `single_instance::acquire() -> Option<Guard>`. It uses `CreateMutexW("Local\\barHub.singleton")` and returns `None` on `ERROR_ALREADY_EXISTS`.
  - `logging::init(dir: &Path)`. It logs to `dir/barhub.log` and rotates to `barhub.log.1` above 1 MB. `dir` = `%LOCALAPPDATA%\barHub`.
  - `app::WM_APP_READING: u32 = WM_APP + 1`.
  - `app::State`: `new(devices: Vec<DeviceInfo>)`, `apply(&mut self, r: BatteryReading) -> bool` (true when the displayed items changed; uses `model::merge`), `items(&self) -> Vec<StripItem>`, `tooltip_for(&self, i: usize) -> String`.
  - `app::run() -> windows::core::Result<()>`.

- [ ] **Step 1: Write the failing tests** for `State`:

```rust
fn r(d: DeviceId, p: Option<u8>, s: BatteryState) -> BatteryReading { BatteryReading { device: d, percent: p, state: s, at: SystemTime::UNIX_EPOCH } }
#[test] fn apply_reports_change_only_when_display_changes() {
    let mut s = State::new(all_devices());
    assert!(s.apply(r(HEADSET, Some(30), Discharging)));
    assert!(!s.apply(r(HEADSET, Some(30), Discharging)));
    assert!(s.apply(r(HEADSET, None, Sleeping)));        // dims, keeps 30%
    assert_eq!(s.items()[0].text, "30%");
    assert_eq!(s.items()[0].tone, Tone::Dimmed);
}
#[test] fn items_in_fixed_order_headset_then_mouse() { let s = State::new(all_devices()); assert_eq!(s.items().len(), 2); assert_eq!(s.items()[0].kind, DeviceKind::Headset); assert_eq!(s.items()[1].text, "—"); }
#[test] fn tooltip_text() { let mut s = State::new(all_devices()); s.apply(r(HEADSET, Some(30), Discharging)); assert_eq!(s.tooltip_for(0), "Fone · MCHOSE V9 PRO · 30% · descarregando"); }
```

State words for the tooltip: descarregando, carregando, carregado, dormindo, desconectado, desconhecido. The tooltip uses "—" in place of the percent when there is none.

- [ ] **Step 2: Run** `cargo test app`. Expected: FAIL.
- [ ] **Step 3: Implement `State`.** Run `cargo test app`. Expected: PASS.
- [ ] **Step 4: Implement `app::run`.**
  - Startup:
    - `single_instance::acquire` (if it fails, exit 0),
    - `logging::init`,
    - create a hidden owner window (class `barHubMain`),
    - `RegisterWindowMessageW("TaskbarCreated")`,
    - `RegisterDeviceNotificationW` for `GUID_DEVINTERFACE_HID`,
    - `spawn_all` with `notify` = `PostMessageW(owner, WM_APP_READING)`.
  - On `WM_APP_READING`: drain the channel through `State::apply`. If anything changed, call `relayout()`.
  - `relayout()`:
    - `find_taskbar()`,
    - `free_left = last_app_button_right(..).unwrap_or(fallback_free_left(..))`,
    - `measure`, then `choose_mode`,
    - Full/Compact → `StripWindow::show` + `set_tooltip` + `FallbackTray::hide`; Fallback → `StripWindow::hide` + `FallbackTray::show` + `show_pin_hint_once`.
    - Cache `free_left` and redo UIA only on layout triggers. Value-only changes reuse the cached `free_left`.
  - Layout triggers:
    - `TaskbarCreated`: re-create the strip window, since its parent died,
    - `WM_DISPLAYCHANGE`, `WM_DPICHANGED`, `WM_SETTINGCHANGE` (theme or `TraySettings`),
    - a `SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE, WINEVENT_OUTOFCONTEXT)` filtered to top-level windows (`idObject == OBJID_WINDOW`, no parent).

    All of them are debounced through `SetTimer(500 ms)` → `relayout()`.
  - `WM_DEVICECHANGE` (`DBT_DEVICEARRIVAL`/`DBT_DEVICEREMOVECOMPLETE`) → `rescan.notify()`.
  - `WM_APP_STRIP_CLICK` / `WM_APP_TRAY`: right click → popup menu with one item `Sair`, which sets `stop`, removes the tray icons and posts quit. Left click → log only (the panel arrives in M2).
  - `main.rs`: `#![windows_subsystem = "windows"]` (release builds), call `app::run()`, log errors.
- [ ] **Step 5: Manual checks** (`cargo run --release`). Each must pass:
  1. Both numbers show the real values, left of `^`, matching `hidprobe`.
  2. Unplug the mouse receiver: "—" within ~2 s. Replug: the value comes back within ~5 s.
  3. Turn the headset off and on: dimmed last value, then live.
  4. Open ~15 windows: Compact or Fallback, never overlapping the app buttons. Close them: back to Full.
  5. `taskkill /f /im explorer.exe` then `start explorer.exe`: the strip returns.
  6. Toggle dark/light theme: the colors follow.
  7. Start a second instance: it exits immediately.
  8. Right click → `Sair`: the process ends and no tray icons remain.
- [ ] **Step 6: Commit** `git add -A && git commit -m "feat: wire readers, strip and fallback into the app"`.

---

### Task 11: Measure, document, release

**Files:**
- Modify: `README.md`, `docs/hardware-notes.md`

- [ ] **Step 1: Measure.** Run `cargo build --release`, start the release `barhub.exe`, wait 2 minutes, then run in PowerShell: `Get-Process barhub | Select-Object @{n='PrivateMB';e={[math]::Round($_.PrivateMemorySize64/1MB,1)}}, @{n='WorkingSetMB';e={[math]::Round($_.WorkingSet64/1MB,1)}}, CPU`. Wait 10 more minutes, run it again, and confirm that CPU seconds barely moved. Expected: PrivateMB ≤ 15 (the target). If it's over, record which component dominates (comment out the strip or the readers to bisect) and report. Do not restructure inside this task.
- [ ] **Step 2: Document.** Write the numbers in `docs/hardware-notes.md` under "Measurements". Update the README status to "M1: baterias na barra funcionando", with run instructions (`cargo run --release`) and the screenshot.
- [ ] **Step 3: Commit and push.** `git add -A && git commit -m "docs: M1 measurements and README"` then `git push`.
