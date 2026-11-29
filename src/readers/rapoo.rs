//! Rapoo family battery reader thread (strictly passive).

use std::time::SystemTime;

use crate::model::{BatteryReading, DeviceInfo};
use crate::protocol::rapoo;
use crate::readers::families::FoundDevice;
use crate::readers::{hid_util, BatteryReader, ReaderCtx};

const READ_TIMEOUT_MS: i32 = 1000;
const REPORT_BUF_LEN: usize = 64;

/// Passive HID reader for a discovered Rapoo family receiver.
///
/// Never writes to the device. Opens the discovered collection path once, emits
/// `Seen`, and passively decodes incoming status reports. While the collection is
/// open and silent (e.g. mouse asleep), nothing is emitted so the UI keeps the
/// last reading or "—". Exits (after emitting `Disconnected`) when a read fails.
pub struct RapooReader {
    found: FoundDevice,
}

impl RapooReader {
    pub fn new(found: FoundDevice) -> Self {
        Self { found }
    }
}

impl BatteryReader for RapooReader {
    fn info(&self) -> DeviceInfo {
        self.found.info.clone()
    }

    fn run(self: Box<Self>, ctx: ReaderCtx) {
        let info = self.found.info;
        let path = self.found.path;
        let mut last_sent: Option<BatteryReading> = None;
        let mut seen_sent = false;

        let Some(dev) = hid_util::open_path(&path) else {
            log::warn!(
                "Rapoo: could not open {} at {}",
                info.id.0,
                path.to_string_lossy()
            );
            return;
        };

        log::info!(
            "Rapoo collection opened (passive listener) for {} ({})",
            info.id.0,
            info.name
        );
        if ctx.emit_seen(&info) {
            seen_sent = true;
        }

        let mut buf = [0u8; REPORT_BUF_LEN];
        while !ctx.is_stopped() {
            match dev.read_timeout(&mut buf, READ_TIMEOUT_MS) {
                Ok(0) => {}
                Ok(n) => {
                    let len = n.min(buf.len());
                    if let Some((percent, state)) = rapoo::decode(&buf[..len]) {
                        let reading = BatteryReading {
                            device: info.id.clone(),
                            percent,
                            state,
                            at: SystemTime::now(),
                        };
                        ctx.emit_reading(&info, reading, &mut last_sent, &mut seen_sent);
                    }
                }
                Err(e) => {
                    if !ctx.is_stopped() {
                        log::warn!("Rapoo read failed for {}: {e}", info.id.0);
                        ctx.emit_disconnected_reading(&info, &mut last_sent, &mut seen_sent);
                    }
                    break;
                }
            }
        }
    }
}
