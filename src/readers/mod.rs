//! Battery reader trait, reader messages, rescan signal, and dynamic reader supervision.

pub mod bluetooth;
pub mod families;
pub mod hid_util;
pub mod mchose;
pub mod rapoo;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use hidapi::HidApi;

use crate::model::{self, BatteryReading, BatteryState, DeviceId, DeviceInfo, DeviceKind};
use crate::readers::families::{Family, FoundDevice};

const HID_SCAN_INTERVAL: Duration = Duration::from_secs(60);

/// Messages sent by battery reader threads to the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReaderMsg {
    Seen(DeviceInfo),
    Reading(BatteryReading),
}

/// Shared wake-up signal used to prompt sleeping reader threads to re-scan USB
/// HID collections immediately (for example on `WM_DEVICECHANGE`).
#[derive(Clone, Default)]
pub struct RescanSignal {
    inner: Arc<(Mutex<u64>, Condvar)>,
}

impl RescanSignal {
    pub fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(0), Condvar::new())),
        }
    }

    /// Bump the generation counter and wake all threads waiting in `wait`.
    pub fn notify(&self) {
        let (lock, cvar) = &*self.inner;
        let mut gen = lock.lock().unwrap_or_else(|e| e.into_inner());
        *gen = gen.wrapping_add(1);
        cvar.notify_all();
    }

    /// Current notification generation, used to avoid missed wakeups across an
    /// open-then-wait sequence.
    pub(crate) fn generation(&self) -> u64 {
        let (lock, _) = &*self.inner;
        *lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Block until `notify()` is called or `timeout` elapses.
    pub fn wait(&self, timeout: Duration) {
        let start_gen = self.generation();
        let _ = self.wait_since(start_gen, timeout);
    }

    /// Block until the generation advances past `since` or `timeout` elapses.
    /// Returns `true` if woken by `notify()`.
    pub(crate) fn wait_since(&self, since: u64, timeout: Duration) -> bool {
        let (lock, cvar) = &*self.inner;
        let deadline = Instant::now() + timeout;
        let mut gen = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *gen == since {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let (g, res) = cvar
                .wait_timeout(gen, remaining)
                .unwrap_or_else(|e| e.into_inner());
            gen = g;
            if *gen != since {
                return true;
            }
            if res.timed_out() {
                return false;
            }
        }
        true
    }
}

/// Runtime context shared with every battery reader thread.
#[derive(Clone)]
pub struct ReaderCtx {
    pub tx: Sender<ReaderMsg>,
    pub notify: Arc<dyn Fn() + Send + Sync>,
    pub rescan: RescanSignal,
    pub stop: Arc<AtomicBool>,
}

impl ReaderCtx {
    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Emit `ReaderMsg::Seen` once per reader lifetime before the first reading,
    /// then emit `ReaderMsg::Reading` if `model::should_emit` passes, and invoke `notify()`.
    pub fn emit(
        &self,
        info: &DeviceInfo,
        reading: BatteryReading,
        last: &mut Option<BatteryReading>,
    ) {
        let first = last.is_none();
        if !first && !model::should_emit(last.as_ref(), &reading) {
            return;
        }

        if first {
            if let Err(e) = self.tx.send(ReaderMsg::Seen(info.clone())) {
                log::debug!("Reader channel closed before Seen for {}: {e}", info.id.0);
                return;
            }
        }

        *last = Some(reading.clone());
        log::info!(
            "Battery reading: {} percent={:?} state={:?}",
            reading.device.0,
            reading.percent,
            reading.state
        );
        if let Err(e) = self.tx.send(ReaderMsg::Reading(reading)) {
            log::debug!("Reading channel closed for {}: {e}", info.id.0);
            return;
        }
        (self.notify)();
    }

    /// Emit `ReaderMsg::Seen` immediately when a device collection opens (even
    /// before the first battery report arrives) and wake the UI thread.
    pub(crate) fn emit_seen(&self, info: &DeviceInfo) -> bool {
        if let Err(e) = self.tx.send(ReaderMsg::Seen(info.clone())) {
            log::debug!("Reader channel closed before Seen for {}: {e}", info.id.0);
            return false;
        }
        (self.notify)();
        true
    }

    /// Emit a reading for a reader that tracks `seen_sent` separately so `Seen`
    /// is never sent twice during a single reader lifetime.
    pub(crate) fn emit_reading(
        &self,
        info: &DeviceInfo,
        reading: BatteryReading,
        last: &mut Option<BatteryReading>,
        seen_sent: &mut bool,
    ) {
        if !*seen_sent {
            if !self.emit_seen(info) {
                return;
            }
            *seen_sent = true;
        }
        if !model::should_emit(last.as_ref(), &reading) {
            return;
        }
        *last = Some(reading.clone());
        log::info!(
            "Battery reading: {} percent={:?} state={:?}",
            reading.device.0,
            reading.percent,
            reading.state
        );
        if let Err(e) = self.tx.send(ReaderMsg::Reading(reading)) {
            log::debug!("Reading channel closed for {}: {e}", info.id.0);
            return;
        }
        (self.notify)();
    }

    /// Convenience helper to emit a `Disconnected` reading without a percentage.
    #[allow(dead_code)]
    pub(crate) fn emit_disconnected(
        &self,
        info: &DeviceInfo,
        last: &mut Option<BatteryReading>,
    ) {
        let reading = BatteryReading {
            device: info.id.clone(),
            percent: None,
            state: BatteryState::Disconnected,
            at: SystemTime::now(),
        };
        self.emit(info, reading, last);
    }

    /// Convenience helper to emit a `Disconnected` reading while avoiding a duplicate `Seen`.
    pub(crate) fn emit_disconnected_reading(
        &self,
        info: &DeviceInfo,
        last: &mut Option<BatteryReading>,
        seen_sent: &mut bool,
    ) {
        let reading = BatteryReading {
            device: info.id.clone(),
            percent: None,
            state: BatteryState::Disconnected,
            at: SystemTime::now(),
        };
        self.emit_reading(info, reading, last, seen_sent);
    }

    /// Wait up to `timeout` for a rescan notification while checking `stop`
    /// periodically so shutdown completes promptly. Returns `true` if woken by
    /// `rescan.notify()`.
    pub(crate) fn wait_or_stop(&self, since_gen: u64, timeout: Duration) -> bool {
        const STOP_POLL_STEP: Duration = Duration::from_millis(500);
        let deadline = Instant::now() + timeout;
        while !self.is_stopped() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            if self
                .rescan
                .wait_since(since_gen, remaining.min(STOP_POLL_STEP))
            {
                return true;
            }
        }
        false
    }
}

/// Pluggable device battery reader running on its own OS thread.
pub trait BatteryReader: Send {
    fn info(&self) -> DeviceInfo;
    fn run(self: Box<Self>, ctx: ReaderCtx);
}

/// Default M1 device list kept for callers that have not yet switched to persisted `device_prefs`.
pub fn all_devices() -> Vec<DeviceInfo> {
    vec![
        DeviceInfo {
            id: DeviceId::new("hid:mchose:291D:385D"),
            kind: DeviceKind::Headset,
            name: "Fone".to_string(),
            model: "MCHOSE V9 PRO".to_string(),
        },
        DeviceInfo {
            id: DeviceId::new("hid:rapoo:24AE:1413"),
            kind: DeviceKind::Mouse,
            name: "Mouse".to_string(),
            model: "Rapoo".to_string(),
        },
    ]
}

/// Pure supervisor helper: return discovered device IDs that are not currently running.
///
/// Preserves the order of first appearance in `found` and deduplicates repeated IDs.
pub fn to_spawn(found: &[DeviceId], running: &HashSet<DeviceId>) -> Vec<DeviceId> {
    let mut scheduled = HashSet::new();
    let mut result = Vec::new();
    for id in found {
        if !running.contains(id) && scheduled.insert(id) {
            result.push(id.clone());
        }
    }
    result
}

/// Spawn the HID discovery supervisor thread and the Bluetooth battery reader thread.
pub fn spawn_all(ctx: ReaderCtx) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();

    let hid_ctx = ctx.clone();
    match thread::Builder::new()
        .name("hid-supervisor".to_string())
        .spawn(move || {
            log::info!("Starting HID discovery supervisor");
            run_hid_supervisor(hid_ctx);
            log::info!("Stopped HID discovery supervisor");
        }) {
        Ok(handle) => handles.push(handle),
        Err(e) => log::error!("Failed to spawn HID supervisor thread: {e}"),
    }

    handles.push(bluetooth::spawn(ctx));
    handles
}

fn spawn_hid_reader(found: FoundDevice, ctx: ReaderCtx) -> Option<JoinHandle<()>> {
    let reader: Box<dyn BatteryReader> = match found.family {
        Family::Rapoo => Box::new(rapoo::RapooReader::new(found)),
        Family::Mchose => Box::new(mchose::MchoseReader::new(found)),
    };
    let info = reader.info();
    let id_label = info.id.0.clone();
    let name = format!("reader-{id_label}");

    match thread::Builder::new().name(name).spawn(move || {
        log::info!("Starting battery reader for {} ({})", info.id.0, info.name);
        reader.run(ctx);
        log::info!("Stopped battery reader for {}", info.id.0);
    }) {
        Ok(handle) => Some(handle),
        Err(e) => {
            log::error!("Failed to spawn reader thread for {id_label}: {e}");
            None
        }
    }
}

fn run_hid_supervisor(ctx: ReaderCtx) {
    let mut readers: HashMap<DeviceId, JoinHandle<()>> = HashMap::new();
    let mut api: Option<HidApi> = None;

    while !ctx.is_stopped() {
        // Reap any reader threads that exited (e.g. after unplug).
        let finished: Vec<DeviceId> = readers
            .iter()
            .filter(|(_, h)| h.is_finished())
            .map(|(id, _)| id.clone())
            .collect();
        for id in finished {
            if let Some(handle) = readers.remove(&id) {
                if handle.join().is_err() {
                    log::error!("HID reader thread panicked for {}", id.0);
                }
            }
        }

        let gen = ctx.rescan.generation();

        let refresh_ok = match api.as_mut() {
            None => match HidApi::new() {
                Ok(new_api) => {
                    api = Some(new_api);
                    true
                }
                Err(e) => {
                    log::warn!("HID supervisor: HidApi init failed: {e}");
                    false
                }
            },
            Some(existing) => match existing.refresh_devices() {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("HID supervisor: refresh_devices failed: {e}");
                    false
                }
            },
        };

        if refresh_ok {
            if let Some(api_ref) = api.as_ref() {
                let found = families::scan(api_ref);
                let found_ids: Vec<DeviceId> =
                    found.iter().map(|d| d.info.id.clone()).collect();
                let running: HashSet<DeviceId> = readers.keys().cloned().collect();
                let spawn_set: HashSet<DeviceId> =
                    to_spawn(&found_ids, &running).into_iter().collect();

                for device in found {
                    if !spawn_set.contains(&device.info.id)
                        || readers.contains_key(&device.info.id)
                    {
                        continue;
                    }
                    let id = device.info.id.clone();
                    if let Some(handle) = spawn_hid_reader(device, ctx.clone()) {
                        readers.insert(id, handle);
                    }
                }
            }
        }

        ctx.wait_or_stop(gen, HID_SCAN_INTERVAL);
    }

    for (id, handle) in readers {
        if handle.join().is_err() {
            log::error!("HID reader thread panicked during shutdown for {}", id.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DeviceId, DeviceKind};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    fn sample_headset() -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new("hid:mchose:291D:385D"),
            kind: DeviceKind::Headset,
            name: "Fone".to_string(),
            model: "MCHOSE V9 PRO".to_string(),
        }
    }

    #[test]
    fn rescan_wakes_waiter_early() {
        let s = RescanSignal::new();
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            let t0 = Instant::now();
            s2.wait(Duration::from_secs(10));
            t0.elapsed()
        });
        std::thread::sleep(Duration::from_millis(100));
        s.notify();
        assert!(t.join().unwrap() < Duration::from_secs(2));
    }

    #[test]
    fn wait_or_stop_exits_promptly_on_stop() {
        let (tx, _rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = ReaderCtx {
            tx,
            notify: Arc::new(|| {}),
            rescan: RescanSignal::new(),
            stop: Arc::clone(&stop),
        };
        let gen = ctx.rescan.generation();
        let ctx2 = ctx.clone();
        let t = std::thread::spawn(move || {
            let t0 = Instant::now();
            let woken = ctx2.wait_or_stop(gen, Duration::from_secs(60));
            (woken, t0.elapsed())
        });
        std::thread::sleep(Duration::from_millis(100));
        stop.store(true, Ordering::Relaxed);
        let (woken, elapsed) = t.join().unwrap();
        assert!(!woken);
        assert!(elapsed < Duration::from_secs(2));
    }

    #[test]
    fn emit_sends_seen_once_filters_duplicates_and_calls_notify() {
        let (tx, rx) = mpsc::channel();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = Arc::clone(&hits);
        let ctx = ReaderCtx {
            tx,
            notify: Arc::new(move || {
                hits2.fetch_add(1, Ordering::Relaxed);
            }),
            rescan: RescanSignal::new(),
            stop: Arc::new(AtomicBool::new(false)),
        };

        let info = sample_headset();
        let mut last = None;
        let r1 = BatteryReading {
            device: info.id.clone(),
            percent: Some(90),
            state: BatteryState::Discharging,
            at: SystemTime::UNIX_EPOCH,
        };
        ctx.emit(&info, r1.clone(), &mut last);
        ctx.emit(&info, r1, &mut last);
        ctx.emit_disconnected(&info, &mut last);
        ctx.emit_disconnected(&info, &mut last);

        let received: Vec<_> = rx.try_iter().collect();
        assert_eq!(received.len(), 3);
        assert_eq!(received[0], ReaderMsg::Seen(info.clone()));
        match &received[1] {
            ReaderMsg::Reading(r) => {
                assert_eq!(r.device, info.id);
                assert_eq!(r.percent, Some(90));
                assert_eq!(r.state, BatteryState::Discharging);
            }
            other => panic!("expected Reading, got {other:?}"),
        }
        match &received[2] {
            ReaderMsg::Reading(r) => {
                assert_eq!(r.device, info.id);
                assert_eq!(r.state, BatteryState::Disconnected);
            }
            other => panic!("expected Disconnected Reading, got {other:?}"),
        }
        assert_eq!(hits.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn emit_seen_then_emit_reading_sends_seen_only_once() {
        let (tx, rx) = mpsc::channel();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = Arc::clone(&hits);
        let ctx = ReaderCtx {
            tx,
            notify: Arc::new(move || {
                hits2.fetch_add(1, Ordering::Relaxed);
            }),
            rescan: RescanSignal::new(),
            stop: Arc::new(AtomicBool::new(false)),
        };

        let info = sample_headset();
        let mut last = None;
        let mut seen_sent = ctx.emit_seen(&info);
        assert!(seen_sent);

        let r1 = BatteryReading {
            device: info.id.clone(),
            percent: Some(100),
            state: BatteryState::Discharging,
            at: SystemTime::UNIX_EPOCH,
        };
        ctx.emit_reading(&info, r1.clone(), &mut last, &mut seen_sent);
        ctx.emit_reading(&info, r1, &mut last, &mut seen_sent);
        ctx.emit_disconnected_reading(&info, &mut last, &mut seen_sent);

        let received: Vec<_> = rx.try_iter().collect();
        assert_eq!(received.len(), 3);
        assert_eq!(received[0], ReaderMsg::Seen(info.clone()));
        assert!(matches!(received[1], ReaderMsg::Reading(ref r) if r.percent == Some(100)));
        assert!(
            matches!(received[2], ReaderMsg::Reading(ref r) if r.state == BatteryState::Disconnected)
        );
        assert_eq!(hits.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn to_spawn_skips_running_and_dedups_found() {
        let a = DeviceId::new("hid:mchose:291D:385D");
        let b = DeviceId::new("hid:rapoo:24AE:1413");
        let c = DeviceId::new("hid:rapoo:24AE:9999");

        let empty = HashSet::new();
        assert_eq!(to_spawn(&[a.clone(), b.clone()], &empty), vec![a.clone(), b.clone()]);
        assert_eq!(
            to_spawn(&[a.clone(), a.clone(), b.clone()], &empty),
            vec![a.clone(), b.clone()]
        );

        let running_a: HashSet<DeviceId> = [a.clone()].into_iter().collect();
        assert_eq!(to_spawn(&[a.clone(), b.clone()], &running_a), vec![b.clone()]);
        assert_eq!(to_spawn(&[], &running_a), Vec::<DeviceId>::new());

        let running_ab: HashSet<DeviceId> = [a.clone(), b.clone()].into_iter().collect();
        assert_eq!(to_spawn(&[a.clone(), b.clone()], &running_ab), Vec::<DeviceId>::new());
        assert_eq!(
            to_spawn(&[a.clone(), c.clone(), b.clone()], &running_ab),
            vec![c]
        );
    }

    #[test]
    fn all_devices_returns_headset_then_mouse() {
        let devices = all_devices();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id, DeviceId::new("hid:mchose:291D:385D"));
        assert_eq!(devices[0].kind, DeviceKind::Headset);
        assert_eq!(devices[1].id, DeviceId::new("hid:rapoo:24AE:1413"));
        assert_eq!(devices[1].kind, DeviceKind::Mouse);
    }
}
