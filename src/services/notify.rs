//! Temporary taskbar balloon notifications.
//!
//! Adds a short-lived notification icon (UID 900) to display an `NIF_INFO`
//! balloon and removes it after 10 seconds via a Win32 timer on the owner window.
//! Replaced by proper Windows toasts in M3.

use std::mem::size_of;

use log::warn;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, LoadIconW, SetTimer, IDI_APPLICATION,
};

const BALLOON_UID: u32 = 900;
const BALLOON_TIMER_ID: usize = 900;
const BALLOON_DURATION_MS: u32 = 10_000;

/// Display a temporary balloon notification owned by `owner`.
///
/// The temporary tray icon (UID 900) is automatically removed after 10 seconds
/// when the owner forwards `WM_TIMER` to [`on_timer`].
pub fn balloon(owner: HWND, title: &str, text: &str) {
    let mut nid = base_nid(owner);
    nid.uFlags = NIF_TIP | NIF_INFO;
    nid.szTip = encode_utf16_fixed("barHub");
    nid.szInfoTitle = encode_utf16_fixed(title);
    nid.szInfo = encode_utf16_fixed(text);
    nid.dwInfoFlags = NIIF_INFO;

    if let Ok(hicon) = unsafe { LoadIconW(None, IDI_APPLICATION) } {
        nid.uFlags |= NIF_ICON;
        nid.hIcon = hicon;
    }

    let shown = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
        || unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
    if !shown {
        warn!("notify: Shell_NotifyIconW failed to display balloon");
        return;
    }

    let timer = unsafe { SetTimer(Some(owner), BALLOON_TIMER_ID, BALLOON_DURATION_MS, None) };
    if timer == 0 {
        warn!("notify: SetTimer failed for balloon cleanup");
    }
}

/// Handle `WM_TIMER` on `owner`. Returns `true` if `id` belonged to the balloon
/// cleanup timer (killing the timer and removing UID 900).
pub fn on_timer(owner: HWND, id: usize) -> bool {
    if id != BALLOON_TIMER_ID {
        return false;
    }
    clear(owner);
    true
}

/// Immediately cancel any pending balloon timer and remove the temporary UID 900 icon.
pub fn clear(owner: HWND) {
    unsafe {
        let _ = KillTimer(Some(owner), BALLOON_TIMER_ID);
    }
    let nid = base_nid(owner);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn base_nid(owner: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: owner,
        uID: BALLOON_UID,
        ..Default::default()
    }
}

/// Encode `text` as NUL-terminated UTF-16 inside a fixed-size array without splitting surrogates.
fn encode_utf16_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    if N == 0 {
        return buf;
    }
    let max_units = N - 1;
    let mut pos = 0;
    let mut tmp = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut tmp);
        if pos + encoded.len() > max_units {
            break;
        }
        buf[pos..pos + encoded.len()].copy_from_slice(encoded);
        pos += encoded.len();
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_timer_ignores_unrelated_ids() {
        assert!(!on_timer(HWND::default(), 1));
        assert!(!on_timer(HWND::default(), 2));
        assert!(!on_timer(HWND::default(), 899));
    }

    #[test]
    fn encode_utf16_fixed_preserves_pt_br_and_truncates_safely() {
        let title: [u16; 64] = encode_utf16_fixed("Pomodoro");
        let end = title.iter().position(|&c| c == 0).unwrap();
        assert_eq!(String::from_utf16_lossy(&title[..end]), "Pomodoro");

        let body: [u16; 256] = encode_utf16_fixed("Tempo! Faça uma pausa.");
        let end = body.iter().position(|&c| c == 0).unwrap();
        assert_eq!(
            String::from_utf16_lossy(&body[..end]),
            "Tempo! Faça uma pausa."
        );

        let small: [u16; 3] = encode_utf16_fixed("a😀");
        assert_eq!(small, ['a' as u16, 0, 0]);
    }
}
