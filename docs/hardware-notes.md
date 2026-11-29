# Hardware and Platform Notes

Measured on the owner's machine on 2026-11-28. Tools: `cargo run --bin taskbarprobe` and `cargo run --bin hidprobe -- <vid:pid> ...`.

## Taskbar

The primary display is 1920×1080 at 96 DPI. The taskbar is centered and uses the light theme.

- `Shell_TrayWnd` (screen coordinates): 0,1032 → 1920,1080, so 48 px tall.
- `TrayNotifyWnd` left edge: **1598**. Its left edge **is** the `^` chevron: UIA's `SystemTrayIcon` button "Mostrar ícones ocultos" spans 1598–1630. The strip therefore sits right next to the chevron, as designed.
- Last app button right edge (UIA), with 11 buttons (Start, Search, 9 apps): **1203**. The UIA call took about 53 ms, which is fine because it runs only on layout triggers.
- `fallback_free_left` = 1260. This is conservative compared with the real 1203.
- Free gap: 1598 − 1203 = 395 px. With a 150 px strip this gives `Full`, and the strip lands at client x 1446–1596.
- Each app button is 44 px wide. Every extra app moves the right edge by 22 px, because the buttons stay centered. Full mode (about 150 px plus gaps) keeps fitting until roughly 9 more apps are open.
- Win32 children of `Shell_TrayWnd`: `Start` (717–762), `ReBarWindow32`, `TrayNotifyWnd`, `DesktopWindowContentBridge` (full bar), `TrayDummySearchControl` (empty).
- Not done:
  - The "many apps" run was not measured live.
  - The left-alignment run was skipped, because it would have changed the owner's settings.
  - The second display (1366×768) has not been checked yet.

Strip window:
- The Orca workers' shells run on an isolated desktop (`WinSta0\exebox-*`). They cannot see Explorer, so every live check was done by the coordinator.
- Rendering works in Full, Low/Disconnected and Compact modes: `docs/img/m1-strip.png`, `docs/img/m1-strip-2.png` and `docs/img/m1-strip-compact.png`.
- `WS_CHILD | WS_EX_LAYERED` fails when the exe has no Win8+ manifest. `StripWindow` then falls back to a popup and calls `SetParent`. M1 Task 10 should embed a manifest.

Fallback tray:
- Icons and the one-time pin-hint balloon work: `docs/img/m1-tray.png`.
- A second run with the same state dir showed no balloon.

## MCHOSE V9 PRO headset: 291D:385D

Collections, all on interface 0:

| Col | Usage page:usage |
|---|---|
| 01 | FF21:0001 |
| 02 | FF22:0001 |
| 03 | 000C:0001 (consumer) |
| 04 | 000B:0001 (telephony) |
| 05 | **FF90:0001: battery** |
| 06 | FF82:0001 |

- Writing the 64-byte `query_frame()` (`55 65 01 00…`) works on the first try. The 65-byte retry is never needed.
- The reply arrives in about 23 ms. It is a 64-byte input report.
- Real frame: `55 65 5A 02 00…`, which means 90 %, discharging. The same frame came back on 4 queries, 5 s apart.
- No unsolicited frames were seen in 20 s, so the reader must poll.
- Reading `FF22:0001` with a 128-byte buffer fails with Windows error 1784, an invalid buffer for that collection. It is not needed.

## Rapoo mouse: 24AE:1413 (still open)

Collections:

| Iface | Col | Usage page:usage | Report |
|---|---|---|---|
| 0 | | 0001:0002 (mouse) | |
| 1 | 01, 02 | 0001:0006 (keyboard) | |
| 1 | 03 | 000C:0001 | |
| 1 | 04 | 0001:0080 | |
| 1 | 05 | FF00:000E | in/out id 06, 32 B |
| 1 | 06 | FF00:000F | feature id 08, 32 B |
| 1 | 07 | FF00:0010 | feature id 09, 32 B |
| 1 | 08 | FF00:0011 | in/out id 0B, 31 B |
| 1 | 09 | **FF00:0002** | **in/out id 07, 18 B**. This is the collection the spec expects. |
| 1 | 0A | FF00:0012 | in/out id 0C, 13 B |
| 2 | | FF00:0001 | in/out 128 × 32-bit |

- Passive listening for 40 s and then 120 s produced **no input reports** on any vendor collection.
- The read-only feature-report sweep found only `FF00:000F` id 08 answering, with `02 00…`. Its meaning is unknown.
- Report 07 on `FF00:0002` is also an *output* report of the same size. This suggests the receiver answers a request instead of broadcasting.
- Next step: capture the request that Rapoo's own software sends, if any, before writing anything to the device. A wrong command could change its DPI or other settings.
- Until then the mouse shows "—", as the spec allows.
