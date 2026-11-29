//! Rapoo mouse battery reader thread (strictly passive).

use std::time::{Duration, SystemTime};

use hidapi::HidApi;

use crate::model::{BatteryReading, DeviceId, DeviceInfo, DeviceKind};
use crate::protocol::rapoo;
use crate::readers::{hid_util, BatteryReader, ReaderCtx};

const RESCAN_WAIT: Duration = Duration::from_secs(60);
const ERROR_BACKOFF: Duration = Duration::from_secs(2);
const READ_TIMEOUT_MS: i32 = 1000;
const REPORT_BUF_LEN: usize = 64;

/// Passive HID reader for the Rapoo 2.4 GHz mouse receiver.
///
/// Never writes to the device. While the collection is open and silent, nothing
/// is emitted so the UI keeps displaying "—". `Disconnected` is emitted only
/// when the collection is absent or a read fails.
pub struct RapooReader;

impl BatteryReader for RapooReader {
    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new("hid:rapoo:24AE:1413"),
            kind: DeviceKind::Mouse,
            name: "Mouse".to_string(),
            model: "Rapoo".to_string(),
        }
    }

    fn run(self: Box<Self>, ctx: ReaderCtx) {
        let info = self.info();
        let mut last_sent: Option<BatteryReading> = None;
        let mut api: Option<HidApi> = None;

        while !ctx.is_stopped() {
            if api.is_none() {
                let gen = ctx.rescan.generation();
                match HidApi::new() {
                    Ok(a) => api = Some(a),
                    Err(e) => {
                        log::warn!("Rapoo: HidApi init failed: {e}");
                        ctx.emit_disconnected(&info, &mut last_sent);
                        ctx.wait_or_stop(gen, RESCAN_WAIT);
                        continue;
                    }
                }
            }

            let gen = ctx.rescan.generation();
            let dev = match api.as_mut() {
                Some(api_ref) => hid_util::open_collection(
                    api_ref,
                    rapoo::VID,
                    rapoo::PID,
                    rapoo::USAGE_PAGE,
                    rapoo::USAGE,
                ),
                None => continue,
            };

            let Some(dev) = dev else {
                log::debug!(
                    "Rapoo collection {:04X}:{:04X} ({:04X}:{:04X}) not present",
                    rapoo::VID,
                    rapoo::PID,
                    rapoo::USAGE_PAGE,
                    rapoo::USAGE
                );
                ctx.emit_disconnected(&info, &mut last_sent);
                ctx.wait_or_stop(gen, RESCAN_WAIT);
                continue;
            };

            log::info!("Rapoo collection opened (passive listener)");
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
                            ctx.emit(&info, reading, &mut last_sent);
                        }
                    }
                    Err(e) => {
                        log::warn!("Rapoo read failed: {e}");
                        ctx.emit_disconnected(&info, &mut last_sent);
                        break;
                    }
                }
            }

            drop(dev);

            if !ctx.is_stopped() {
                let gen = ctx.rescan.generation();
                ctx.wait_or_stop(gen, ERROR_BACKOFF);
            }
        }
    }
}
