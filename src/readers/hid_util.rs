//! Helper to open a specific HID vendor collection over hidapi.

use hidapi::{HidApi, HidDevice};

/// Refresh the HID device list, find the collection matching `(vid, pid, usage_page, usage)`,
/// and open it by path. Never panics; errors are logged and reported as `None`.
pub fn open_collection(
    api: &mut HidApi,
    vid: u16,
    pid: u16,
    usage_page: u16,
    usage: u16,
) -> Option<HidDevice> {
    if let Err(e) = api.refresh_devices() {
        log::warn!(
            "HID refresh_devices failed for {vid:04X}:{pid:04X} ({usage_page:04X}:{usage:04X}): {e}"
        );
        return None;
    }

    for info in api.device_list() {
        if info.vendor_id() == vid
            && info.product_id() == pid
            && info.usage_page() == usage_page
            && info.usage() == usage
        {
            match api.open_path(info.path()) {
                Ok(dev) => {
                    log::debug!(
                        "Opened HID collection {vid:04X}:{pid:04X} ({usage_page:04X}:{usage:04X}) at {}",
                        info.path().to_string_lossy()
                    );
                    return Some(dev);
                }
                Err(e) => {
                    log::warn!(
                        "Failed to open HID collection {vid:04X}:{pid:04X} ({usage_page:04X}:{usage:04X}) at {}: {e}",
                        info.path().to_string_lossy()
                    );
                }
            }
        }
    }

    None
}
