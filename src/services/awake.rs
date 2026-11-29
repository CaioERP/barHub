//! Keep-awake thread execution state guard.

use log::warn;
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};

/// Prevents system sleep and display idle timeout on the owning thread while enabled.
///
/// Clears the execution state automatically on `Drop`.
#[derive(Debug, Default)]
pub struct KeepAwake {
    on: bool,
}

impl KeepAwake {
    /// Enable or disable keep-awake via `SetThreadExecutionState`.
    pub fn set(&mut self, on: bool) {
        if self.on == on {
            return;
        }
        let flags = if on {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        let prev = unsafe { SetThreadExecutionState(flags) };
        if prev.0 == 0 {
            warn!("awake: SetThreadExecutionState({flags:?}) failed");
            return;
        }
        self.on = on;
    }

    /// Return whether keep-awake is currently active.
    pub fn is_on(&self) -> bool {
        self.on
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        if self.on {
            self.set(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_awake_state() {
        let mut awake = KeepAwake::default();
        assert!(!awake.is_on());

        awake.set(true);
        assert!(awake.is_on());

        // Idempotent when already enabled.
        awake.set(true);
        assert!(awake.is_on());

        awake.set(false);
        assert!(!awake.is_on());

        // Re-enable before drop to exercise Drop cleanup.
        awake.set(true);
        assert!(awake.is_on());
    }
}
