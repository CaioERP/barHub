//! Windows taskbar light and dark theme detection.

use std::ffi::c_void;
use windows::core::w;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

/// Visual theme of the Windows taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
}

/// Read the current Windows taskbar theme from the registry.
///
/// Checks `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme`.
/// Returns `Theme::Light` when the DWORD value is `1`, and `Theme::Dark` otherwise (including when missing).
pub fn current_theme() -> Theme {
    theme_from_dword(read_system_uses_light_theme())
}

fn theme_from_dword(value: Option<u32>) -> Theme {
    match value {
        Some(1) => Theme::Light,
        _ => Theme::Dark,
    }
}

fn read_system_uses_light_theme() -> Option<u32> {
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast::<c_void>()),
            Some(&mut size),
        )
    };
    if status.is_ok() {
        Some(data)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dword_one_is_light() {
        assert_eq!(theme_from_dword(Some(1)), Theme::Light);
    }

    #[test]
    fn dword_zero_or_missing_is_dark() {
        assert_eq!(theme_from_dword(Some(0)), Theme::Dark);
        assert_eq!(theme_from_dword(None), Theme::Dark);
    }
}
