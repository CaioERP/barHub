//! Helper to open a specific HID vendor collection by device path over hidapi.

use std::ffi::CStr;

use hidapi::{HidApi, HidDevice};

/// Open a HID collection directly by its OS device path.
///
/// Never panics; initialization or open errors are logged and reported as `None`.
pub fn open_path(path: &CStr) -> Option<HidDevice> {
    let api = match HidApi::new() {
        Ok(api) => api,
        Err(e) => {
            log::warn!(
                "HidApi init failed while opening {}: {e}",
                path.to_string_lossy()
            );
            return None;
        }
    };

    match api.open_path(path) {
        Ok(dev) => {
            log::debug!("Opened HID collection at {}", path.to_string_lossy());
            Some(dev)
        }
        Err(e) => {
            log::warn!(
                "Failed to open HID collection at {}: {e}",
                path.to_string_lossy()
            );
            None
        }
    }
}
