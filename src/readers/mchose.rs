//! MCHOSE V9 PRO headset battery reader thread.

use std::time::{Duration, Instant, SystemTime};

use hidapi::{HidApi, HidDevice};

use crate::model::{BatteryReading, BatteryState, DeviceId, DeviceInfo, DeviceKind};
use crate::protocol::mchose;
use crate::readers::{hid_util, BatteryReader, ReaderCtx};

const POLL_INTERVAL: Duration = Duration::from_secs(60);
const FAST_RETRY_DELAY: Duration = Duration::from_secs(2);
const FAST_RETRY_MIN_INTERVAL: Duration = Duration::from_secs(10);
const RESCAN_WAIT: Duration = Duration::from_secs(60);
const ERROR_BACKOFF: Duration = Duration::from_secs(2);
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

/// Polling HID reader for the MCHOSE V9 PRO 2.4 GHz headset receiver.
pub struct MchoseReader;

impl BatteryReader for MchoseReader {
    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new("hid:mchose:291D:385D"),
            kind: DeviceKind::Headset,
            name: "Fone".to_string(),
            model: "MCHOSE V9 PRO".to_string(),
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
                        log::warn!("MCHOSE: HidApi init failed: {e}");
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
                    mchose::VID,
                    mchose::PID,
                    mchose::USAGE_PAGE,
                    mchose::USAGE,
                ),
                None => continue,
            };

            let Some(dev) = dev else {
                log::debug!(
                    "MCHOSE collection {:04X}:{:04X} ({:04X}:{:04X}) not present",
                    mchose::VID,
                    mchose::PID,
                    mchose::USAGE_PAGE,
                    mchose::USAGE
                );
                ctx.emit_disconnected(&info, &mut last_sent);
                ctx.wait_or_stop(gen, RESCAN_WAIT);
                continue;
            };

            log::info!("MCHOSE collection opened");
            run_connected(&dev, &info, &ctx, &mut last_sent);
            drop(dev);

            if !ctx.is_stopped() {
                let gen = ctx.rescan.generation();
                ctx.wait_or_stop(gen, ERROR_BACKOFF);
            }
        }
    }
}

fn run_connected(
    dev: &HidDevice,
    info: &DeviceInfo,
    ctx: &ReaderCtx,
    last_sent: &mut Option<BatteryReading>,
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
            log::warn!("MCHOSE query write failed: {e}");
            ctx.emit_disconnected(info, last_sent);
            return;
        }
        log::debug!("MCHOSE query sent");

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
                        ctx.emit(info, reading, last_sent);
                        outcome = if state == BatteryState::Sleeping {
                            QueryOutcome::SleepingOrTimeout
                        } else {
                            QueryOutcome::Active
                        };
                        break;
                    }
                }
                Err(e) => {
                    log::warn!("MCHOSE read failed: {e}");
                    ctx.emit_disconnected(info, last_sent);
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
                        ctx.emit(info, reading, last_sent);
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
                    log::warn!("MCHOSE idle read failed: {e}");
                    ctx.emit_disconnected(info, last_sent);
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
