//! Single-instance guard using a named Win32 mutex.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

const MUTEX_NAME: &str = "Local\\barHub.singleton";

/// RAII guard holding the process-wide single-instance mutex until dropped.
pub struct Guard {
    handle: HANDLE,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: `self.handle` was created by `CreateMutexW` and is owned exclusively by this guard.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
            self.handle = HANDLE::default();
        }
    }
}

/// Acquire the application's single-instance mutex (`Local\barHub.singleton`).
///
/// Returns `None` if another instance already holds the mutex.
pub fn acquire() -> Option<Guard> {
    acquire_named(MUTEX_NAME)
}

fn acquire_named(name: &str) -> Option<Guard> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string for the duration of the call.
    let handle = match unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) } {
        Ok(h) if !h.is_invalid() => h,
        _ => return None,
    };

    // SAFETY: `GetLastError` reads thread-local last error set by `CreateMutexW`.
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_exists {
        // SAFETY: We received a valid handle to the existing mutex; close it so we don't leak.
        unsafe {
            let _ = CloseHandle(handle);
        }
        return None;
    }

    Some(Guard { handle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquire_blocks_second_caller_and_recovers_after_drop() {
        let name = format!("Local\\barHub.test.singleton.{}", std::process::id());
        let first = acquire_named(&name);
        assert!(first.is_some(), "first acquire should succeed");

        let second = acquire_named(&name);
        assert!(
            second.is_none(),
            "second acquire while guard is held must return None"
        );

        drop(first);

        let third = acquire_named(&name);
        assert!(
            third.is_some(),
            "acquire after dropping first guard should succeed"
        );
    }
}
