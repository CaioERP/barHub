//! MCHOSE family battery reader thread (polled).

use std::time::{Duration, Instant, SystemTime};

use hidapi::HidDevice;

use crate::model::{BatteryReading, BatteryState, DeviceInfo};
use crate::protocol::mchose;
use crate::readers::families::FoundDevice;
use crate::readers::{hid_util, BatteryReader, ReaderCtx};

const POLL_INTERVAL: Duration = Duration::from_secs(60);
const FAST_RETRY_DELAY: Duration = Duration::from_secs(2);
const FAST_RETRY_MIN_INTERVAL: Duration = Duration::from_secs(10);
const REPLY_WAIT: Duration = Duration::from_millis(1000);
const IDLE_READ_TIMEOUT_MS: i32 = 1000;
const REPORT_BUF_LEN: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueryOutcome {
    Active,
    SleepingOrTimeout,
}

/// Compute when the next query should be sent and whether it counts as a
/// fast-retry query (rate-limited to at most once per 10 s).
fn next_query_instant(
    now: Instant,
    outcome: QueryOutcome,
    last_fast_query: Option<Instant>,
) -> (Instant, bool) {
    match outcome {
        QueryOutcome::Active => (now + POLL_INTERVAL, false),
        QueryOutcome::SleepingOrTimeout => {
            let earliest = now + FAST_RETRY_DELAY;
            let scheduled = match last_fast_query {
                Some(prev) => earliest.max(prev + FAST_RETRY_MIN_INTERVAL),
                None => earliest,
            };
            (scheduled, true)
        }
    }
}

/// Polling HID reader for a discovered MCHOSE family receiver.
///
/// Opens the discovered collection path once, emits `Seen`, polls with the M1
/// cadence, and exits (after emitting `Disconnected`) when the device disappears.
pub struct MchoseReader {
    found: FoundDevice,
}

impl MchoseReader {
    pub fn new(found: FoundDevice) -> Self {
        Self { found }
    }
}

impl BatteryReader for MchoseReader {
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
                "MCHOSE: could not open {} at {}",
                info.id.0,
                path.to_string_lossy()
            );
            return;
        };

        log::info!("MCHOSE collection opened for {} ({})", info.id.0, info.name);
        if ctx.emit_seen(&info) {
            seen_sent = true;
        }

        run_connected(&dev, &info, &ctx, &mut last_sent, &mut seen_sent);
    }
}

fn run_connected(
    dev: &HidDevice,
    info: &DeviceInfo,
    ctx: &ReaderCtx,
    last_sent: &mut Option<BatteryReading>,
    seen_sent: &mut bool,
) {
    let mut buf = [0u8; REPORT_BUF_LEN];
    let query = mchose::query_frame();
    let mut last_fast_query: Option<Instant> = None;
    let mut next_query_is_fast = false;

    while !ctx.is_stopped() {
        if next_query_is_fast {
            last_fast_query = Some(Instant::now());
        }

        if let Err(e) = dev.write(&query) {
            if !ctx.is_stopped() {
                log::warn!("MCHOSE query write failed for {}: {e}", info.id.0);
                ctx.emit_disconnected_reading(info, last_sent, seen_sent);
            }
            return;
        }
        log::debug!("MCHOSE query sent for {}", info.id.0);

        let reply_deadline = Instant::now() + REPLY_WAIT;
        let mut outcome = QueryOutcome::SleepingOrTimeout;

        while !ctx.is_stopped() {
            let Some(rem) = reply_deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let timeout_ms = rem.as_millis().clamp(1, 1000) as i32;
            match dev.read_timeout(&mut buf, timeout_ms) {
                Ok(0) => break,
                Ok(n) => {
                    let len = n.min(buf.len());
                    if let Some((percent, state)) = mchose::decode(&buf[..len]) {
                        let reading = BatteryReading {
                            device: info.id.clone(),
                            percent,
                            state,
                            at: SystemTime::now(),
                        };
                        ctx.emit_reading(info, reading, last_sent, seen_sent);
                        outcome = if state == BatteryState::Sleeping {
                            QueryOutcome::SleepingOrTimeout
                        } else {
                            QueryOutcome::Active
                        };
                        break;
                    }
                }
                Err(e) => {
                    if !ctx.is_stopped() {
                        log::warn!("MCHOSE read failed for {}: {e}", info.id.0);
                        ctx.emit_disconnected_reading(info, last_sent, seen_sent);
                    }
                    return;
                }
            }
        }

        if ctx.is_stopped() {
            return;
        }

        let (mut next_query_at, is_fast) =
            next_query_instant(Instant::now(), outcome, last_fast_query);
        next_query_is_fast = is_fast;

        // Wait until the next scheduled poll while keeping an overlapped read active,
        // so receiver unplugs fail immediately and stop finishes within ~1 s.
        while !ctx.is_stopped() {
            let Some(rem) = next_query_at.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let timeout_ms = rem
                .as_millis()
                .clamp(1, IDLE_READ_TIMEOUT_MS as u128) as i32;
            match dev.read_timeout(&mut buf, timeout_ms) {
                Ok(0) => {}
                Ok(n) => {
                    let len = n.min(buf.len());
                    if let Some((percent, state)) = mchose::decode(&buf[..len]) {
                        let reading = BatteryReading {
                            device: info.id.clone(),
                            percent,
                            state,
                            at: SystemTime::now(),
                        };
                        ctx.emit_reading(info, reading, last_sent, seen_sent);
                        let idle_outcome = if state == BatteryState::Sleeping {
                            QueryOutcome::SleepingOrTimeout
                        } else {
                            QueryOutcome::Active
                        };
                        let (scheduled, fast) =
                            next_query_instant(Instant::now(), idle_outcome, last_fast_query);
                        next_query_at = scheduled;
                        next_query_is_fast = fast;
                    }
                }
                Err(e) => {
                    if !ctx.is_stopped() {
                        log::warn!("MCHOSE idle read failed for {}: {e}", info.id.0);
                        ctx.emit_disconnected_reading(info, last_sent, seen_sent);
                    }
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_reply_schedules_60s_poll() {
        let t0 = Instant::now();
        let (next, is_fast) = next_query_instant(t0, QueryOutcome::Active, None);
        assert!(!is_fast);
        assert_eq!(next.duration_since(t0), Duration::from_secs(60));
    }

    #[test]
    fn first_sleep_or_timeout_retries_in_2s() {
        let t0 = Instant::now();
        let (next, is_fast) = next_query_instant(t0, QueryOutcome::SleepingOrTimeout, None);
        assert!(is_fast);
        assert_eq!(next.duration_since(t0), Duration::from_secs(2));
    }

    #[test]
    fn repeated_sleep_or_timeout_is_capped_at_once_per_10s() {
        let t0 = Instant::now();
        // Fast query fired at t0; reply arrived 25 ms later with Sleeping.
        let reply_at = t0 + Duration::from_millis(25);
        let (next, is_fast) =
            next_query_instant(reply_at, QueryOutcome::SleepingOrTimeout, Some(t0));
        assert!(is_fast);
        assert_eq!(next.duration_since(t0), Duration::from_secs(10));
    }

    #[test]
    fn sleep_after_long_active_period_retries_in_2s_again() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(60);
        let (next, is_fast) =
            next_query_instant(later, QueryOutcome::SleepingOrTimeout, Some(t0));
        assert!(is_fast);
        assert_eq!(next.duration_since(later), Duration::from_secs(2));
    }
}
