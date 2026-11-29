# barHub M1.5 — Vários aparelhos e ocultar itens: plano de implementação

> **For agentic workers:** executado via Orca (workers Antigravity), coordenado pelo agente principal. Steps use checkbox (`- [ ]`) syntax.

**Goal:** show every known battery device (HID families Rapoo/MCHOSE by shape, plus any Bluetooth device Windows knows the battery of) in the strip, ordered, with a right-click menu to hide items.

**Architecture:**
- Devices become dynamic. A HID supervisor thread discovers devices by family shape and runs one reader per device.
- A Bluetooth thread polls Windows' battery property.
- Readers send `ReaderMsg::{Seen, Reading}` over the existing channel.
- The app keeps a persisted list of known devices with a hidden flag.

**Tech Stack:** Rust, windows 0.62 (adds `Win32_Devices_DeviceAndDriverInstallation`, `Win32_Devices_Properties`), hidapi 2. No new crates.

**Spec:** docs/superpowers/specs/2026-11-28-barhub-design.md §9 (also §6.1–6.8). M1 plan: docs/superpowers/plans/2026-11-28-barhub-m1-baterias-na-barra.md.

## Global Constraints

Same as M1, plus:
- Device ids are stable strings:
  - `hid:<family>:<VID>:<PID>` for HID devices, with VID and PID in 4 uppercase hex digits, e.g. `hid:rapoo:24AE:1413`,
  - `bt:<PnP instance id>` for Bluetooth.
- Owner's devices keep working exactly as in M1: Rapoo VT7 passive, MCHOSE polled. See docs/hardware-notes.md.
- Unknown devices are ignored silently. No panics in reader threads.
- No new crates. The persisted prefs file is a plain UTF-8 text format written by hand, one device per line.
- pt-BR user-visible strings; English code and comments.

## Review Focus

1. A device unplugged and replugged must not get a second strip item (same id) or a second reader thread.
2. A Bluetooth device whose battery property is missing must not appear at all (not even as "—").
3. Hiding every device must leave no empty strip: hide the strip and the tray icons, but keep the app running and reachable. While all are hidden, keep one plain tray icon whose right-click opens the same menu.
4. A corrupt or old prefs file must be ignored and rewritten, not crash startup.
5. Six or more devices must still fall back to Compact/Fallback cleanly via `choose_mode`.

---

### Task A: Dynamic device model (one worker, first)

**Files:**
- Modify:
  - src/model.rs
  - src/strip_text.rs
  - src/readers/mod.rs
  - src/readers/mchose.rs
  - src/readers/rapoo.rs
  - src/app.rs (only what the type change requires, plus tests)
  - src/fallback_tray.rs (type change only)
  - Cargo.toml (add the two windows features)
- Create: src/readers/bluetooth.rs (stub: `pub fn spawn(ctx: ReaderCtx) -> std::thread::JoinHandle<()>`, which spawns a thread that returns immediately), src/device_prefs.rs (stub doc comment), and declare both modules.

**Interfaces (produces):**
- `DeviceId(pub Arc<str>)`. Derives Clone, Debug, PartialEq, Eq, Hash, PartialOrd and Ord. Construct it with `DeviceId::new(&str)`.
- `DeviceKind { Headset, Mouse, Keyboard, Other }`.
- `DeviceInfo { id: DeviceId, kind: DeviceKind, name: String, model: String }`. Derives Clone, Debug, PartialEq and Eq.
- `model::kind_from_usages(usages: &[(u16, u16)], family_hint: Option<DeviceKind>) -> DeviceKind`. The rule: `family_hint` wins; then 0001:0002 → Mouse; any 000B:* → Headset; 0001:0006 → Keyboard; otherwise Other.
- `model::display_order(a: &DeviceInfo, b: &DeviceInfo) -> Ordering`. The rule: Headset, Mouse, Keyboard, Other, then name (case-insensitive), then id.
- `readers::ReaderMsg { Seen(DeviceInfo), Reading(BatteryReading) }`. `ReaderCtx.tx` becomes `Sender<ReaderMsg>`.
- `ReaderCtx::emit(&self, info: &DeviceInfo, reading, last: &mut Option<BatteryReading>)`. It sends `Seen` once per reader lifetime before the first reading, then the reading if `should_emit`.
- Remove `HEADSET`, `MOUSE`, `HEADSET_INFO` and `MOUSE_INFO`. Tests use local fixtures.

**Steps:**
- [ ] **Tests first:**
  - `kind_from_usages` covers the Rapoo usages → Mouse, MCHOSE + hint → Headset, Akko 0001:0006 + 0001:0002 → Mouse, an empty list → Other.
  - `display_order` sorts [Other "z", Mouse "b", Headset "a", Mouse "A2"] into Headset a, Mouse A2, Mouse b, Other z.
  - `strip_item` gains `DeviceKind::Keyboard`/`Other` icons, using Segoe Fluent glyphs: keyboard E765, battery E83F.
- [ ] **Readers:** keep M1 behaviour unchanged, adapted to the new types (still the two fixed readers for now; Task B replaces them). Build the `DeviceInfo` with the ids `hid:mchose:291D:385D` and `hid:rapoo:24AE:1413`.
- [ ] **App:** `State` stores `BTreeMap<DeviceId, (DeviceInfo, Option<BatteryReading>)>` and handles `ReaderMsg`. `items()` follows `display_order`. Keep the M1 State tests, adapted.
- [ ] **Verify:** `cargo test` all green, `cargo build --release` OK.
- [ ] **Commit:** `refactor: dynamic device model and reader messages`.

### Task B: HID family discovery (parallel after A)

**Files:**
- src/readers/mod.rs
- src/readers/hid_util.rs
- src/readers/mchose.rs
- src/readers/rapoo.rs
- new src/readers/families.rs

**Interfaces:**
- `families::Family { Rapoo, Mchose }`.
- `families::match_family(vid: u16, usage_page: u16, usage: u16) -> Option<Family>`:
  - VID 24AE + FF00:0002 → Rapoo,
  - VID 291D + FF90:0001 → Mchose.
- `families::scan(api: &HidApi) -> Vec<FoundDevice>`.
  - `FoundDevice { info: DeviceInfo, family: Family, path: CString }`.
  - One entry per VID:PID.
  - The name is the HID product string, or "Rapoo"/"MCHOSE" if it is empty.
  - The kind comes from `kind_from_usages` over all collections of that VID:PID, with the hint Headset for Mchose.
- `spawn_all(ctx)`:
  - starts a supervisor thread that scans at start and on every `rescan` notify (and every 60 s),
  - keeps a `HashMap<DeviceId, JoinHandle>` and spawns a reader for each new device whose thread is not alive,
  - also calls `bluetooth::spawn(ctx.clone())` once.

  Readers take a `FoundDevice` and stop (after emitting `Disconnected`) when the device is gone. The supervisor restarts them on the next scan that finds the device again.

**Steps:**
- [ ] **Tests:**
  - `match_family` covers both families, a wrong usage, and a wrong VID.
  - Kind/name selection is tested on a pure helper that takes `(vid, pid, usage_page, usage, product)` tuples.
  - The supervisor's "don't double-spawn" decision is a pure function `to_spawn(found: &[DeviceId], running: &HashSet<DeviceId>) -> Vec<DeviceId>`.
- [ ] **Implement.** Keep the MCHOSE poll cadence and the Rapoo passivity from M1.
- [ ] **Verify:** `cargo run --bin readersdemo -- --seconds 30` prints `Seen` for both owner devices and the Rapoo 100% reading.
- [ ] **Commit:** `feat: discover HID battery devices by family shape`.

### Task C: Bluetooth battery (parallel after A)

**Files:** src/readers/bluetooth.rs.

**Interfaces:** `bluetooth::spawn(ctx: ReaderCtx) -> JoinHandle<()>`.
- Every 60 s, and on `rescan`, enumerate present device nodes whose instance id starts with `BTHENUM\` or `BTHLE\`. Use `CM_Get_Device_ID_ListW` with `CM_GETIDLIST_FILTER_PRESENT`, or SetupDi.
- Read `DEVPKEY_Bluetooth_Battery` = fmtid `{104EA319-6EE2-4701-BD47-8DDBF425BBE5}`, pid 2, a BYTE percent.
- For each node with the property:
  - Group by `DEVPKEY_Device_ContainerId`, so one physical device is one entry. Prefer the node with the property.
  - The name is `DEVPKEY_Device_FriendlyName`, or else the container's name.
  - The kind comes from the instance id or class: `BTHENUM` audio/HFP profile → Headset; a HID class child with the mouse usage → Mouse; otherwise Other. Best effort.
  - Emit `Seen` + a `Reading` (Discharging, percent).
- A previously seen container that is no longer present → `Disconnected`.

**Steps:**
- [ ] **Tests:** pure helpers.
  - Parsing the property buffer (1 byte → percent; > 100 → ignored).
  - Grouping by container: two nodes, one with the property → one device.
  - The id format `bt:<instance>`.
- [ ] **Implement.** The owner has no Bluetooth devices, so the live check is only "no crash, nothing shown". State this in worker_done.
- [ ] **Commit:** `feat: Bluetooth battery via Windows device properties`.

### Task D: Known devices, hiding and the menu (parallel after A)

**Files:**
- src/device_prefs.rs
- src/app.rs
- src/fallback_tray.rs (only if N icons need changes)

**Interfaces:**
- `device_prefs::Prefs { known: Vec<KnownDevice> }`.
  - `KnownDevice { id: DeviceId, kind: DeviceKind, name: String, hidden: bool }`.
  - `load(dir: &Path) -> Prefs` (missing or corrupt → empty), `save(&self, dir: &Path) -> io::Result<()>` (write a temp file, then rename),
  - `remember(&mut self, info: &DeviceInfo) -> bool` (true if new or renamed), `set_hidden(&mut self, id: &DeviceId, hidden: bool)`, `is_hidden(&self, id) -> bool`.
  - File: `%LOCALAPPDATA%\barHub\devices.txt`. Line format: `v1\t<hidden 0|1>\t<kind>\t<id>\t<name>`. Tabs and newlines in names are replaced by spaces.
- The app:
  - On startup, known devices are loaded as "—", so the owner's devices show even before their first reading.
  - `Seen` → `remember` + save if changed.
  - `items()` skips hidden devices.
  - Right-click on the strip or the tray opens a popup menu:
    - one checkable item per known device, `"<name>"`, checked = shown, in display order,
    - a separator,
    - `Sair`.
  - Toggling an item → `set_hidden`, save, relayout immediately.
  - All hidden → Review Focus 3.

**Steps:**
- [ ] **Tests:**
  - prefs round-trip; a corrupt line is skipped; an unknown version is ignored.
  - `remember` dedups by id and updates the name.
  - `State::items()` omits hidden devices and keeps the order.
  - The menu model is a pure `menu_items(&State, &Prefs) -> Vec<(DeviceId, String, bool)>`.
- [ ] **Implement.**
- [ ] **Commit:** `feat: remember devices and hide them from the bar via right-click menu`.

### Task E: Live verification (coordinator, owner's desktop)

- [ ] The release build shows both owner devices. Right-click → uncheck Mouse → only the headset shows. Re-check it → it's back. Restart barHub → the choice persists.
- [ ] Hide both → no strip, one plain tray icon; its right-click menu can show them again.
- [ ] Unplug/replug the Rapoo receiver: one item, no duplicates; the reading comes back.
- [ ] Update docs/hardware-notes.md and README (devices supported: Rapoo and MCHOSE families, Bluetooth with Windows battery), then push.
