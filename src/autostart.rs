//! "Iniciar com o Windows": registers barHub under the per-user Run key.
//!
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `barHub` = `"<path to exe>"`.
//! The item counts as enabled only when that value points at the exe that is running now,
//! so a moved exe shows unchecked and checking it again re-registers the new path.
//! Task Manager's "Startup apps" switch lives in `...\Explorer\StartupApproved\Run`; a value
//! whose first byte is odd there means the user disabled it, so we show it unchecked, and
//! enabling from our menu removes that override.

use std::ffi::c_void;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY,
    RRF_RT_REG_SZ,
};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const APPROVED_KEY: PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
const VALUE_NAME: PCWSTR = w!("barHub");

/// The command line stored in the Run key for `exe`: the path in double quotes.
pub fn command_for(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// True when a stored Run command launches `exe` (quotes optional, case-insensitive).
pub fn command_matches(stored: &str, exe: &Path) -> bool {
    let stored = stored.trim();
    let path = stored
        .strip_prefix('"')
        .and_then(|rest| rest.split('"').next())
        .unwrap_or(stored);
    !path.is_empty() && path.to_lowercase() == exe.display().to_string().to_lowercase()
}

/// True when the StartupApproved bytes say the user turned the entry off in Task Manager.
pub fn approved_bytes_disabled(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|b| b & 1 == 1)
}

/// Whether barHub (this exe) is registered to start with Windows and not disabled by the user.
pub fn is_enabled() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(stored) = read_run_value() else {
        return false;
    };
    command_matches(&stored, &exe) && !read_approved_disabled()
}

/// Register (or unregister) this exe in the per-user Run key.
pub fn set_enabled(enabled: bool) -> windows::core::Result<()> {
    if enabled {
        let exe = std::env::current_exe().map_err(|_| windows::core::Error::from_thread())?;
        let wide: Vec<u16> = command_for(&exe).encode_utf16().chain(std::iter::once(0)).collect();
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE_NAME,
                REG_SZ.0,
                Some(wide.as_ptr().cast::<c_void>()),
                (wide.len() * 2) as u32,
            )
        };
        status.ok()?;
        // Clear a Task Manager "disabled" override; a missing value is fine.
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED_KEY, VALUE_NAME) };
        Ok(())
    } else {
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE_NAME) };
        if status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            status.ok()
        }
    }
}

fn read_run_value() -> Option<String> {
    let mut size: u32 = 0;
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE_NAME, RRF_RT_REG_SZ, None, None, Some(&mut size))
    };
    if status.is_err() || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE_NAME,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn read_approved_disabled() -> bool {
    let mut buf = [0u8; 16];
    let mut size = buf.len() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            APPROVED_KEY,
            VALUE_NAME,
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut size),
        )
    };
    status.is_ok() && approved_bytes_disabled(&buf[..(size as usize).min(buf.len())])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn command_quotes_path_with_spaces_and_accents() {
        let exe = PathBuf::from(r"C:\Users\Usuário\Meus Apps\barhub.exe");
        assert_eq!(command_for(&exe), "\"C:\\Users\\Usuário\\Meus Apps\\barhub.exe\"");
        assert!(command_matches(&command_for(&exe), &exe));
    }

    #[test]
    fn match_ignores_case_quotes_and_rejects_moved_exe() {
        let exe = PathBuf::from(r"C:\Apps\barhub.exe");
        assert!(command_matches(r#""c:\apps\BARHUB.exe""#, &exe));
        assert!(command_matches(r"C:\Apps\barhub.exe", &exe));
        assert!(command_matches(r#""C:\Apps\barhub.exe" --flag"#, &exe));
        assert!(!command_matches(r#""C:\Downloads\barhub.exe""#, &exe));
        assert!(!command_matches("", &exe));
    }

    #[test]
    fn approved_bytes() {
        assert!(!approved_bytes_disabled(&[0x02, 0, 0, 0]));
        assert!(approved_bytes_disabled(&[0x03, 0, 0, 0]));
        assert!(!approved_bytes_disabled(&[]));
    }
}
