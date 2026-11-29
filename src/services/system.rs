//! Periodic CPU, memory, and GPU utilization sampler.

use std::ffi::c_void;
use std::mem::{size_of, MaybeUninit};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::warn;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_NO_INSTANCE, PDH_CSTATUS_VALID_DATA,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::panel::model::SystemView;

const HISTORY_LEN: usize = 30;
const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const GPU_ENGINE_3D_COUNTER: PCWSTR = w!(r"\GPU Engine(*engtype_3D)\Utilization Percentage");

/// Cumulative system CPU times from `GetSystemTimes` (100 ns ticks).
///
/// Matches Windows semantics where `kernel` includes `idle`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

/// Compute overall CPU utilization (0..=100) between two `GetSystemTimes` snapshots.
///
/// Busy ticks are `(kernel + user - idle)` deltas over `(kernel + user)` deltas.
pub fn cpu_percent(prev: CpuTimes, cur: CpuTimes) -> u8 {
    let d_idle = cur.idle.saturating_sub(prev.idle) as u128;
    let d_kernel = cur.kernel.saturating_sub(prev.kernel) as u128;
    let d_user = cur.user.saturating_sub(prev.user) as u128;
    let total = d_kernel + d_user;
    if total == 0 {
        return 0;
    }
    let busy = total.saturating_sub(d_idle);
    let pct = (busy * 100 + total / 2) / total;
    pct.min(100) as u8
}

/// Sum all `engtype_3D` GPU engine utilization instances, clamped to `0..=100`.
pub fn gpu_percent(engine_3d: &[f64]) -> u8 {
    let sum: f64 = engine_3d
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .sum();
    sum.round().clamp(0.0, 100.0) as u8
}

/// Background thread that periodically samples CPU, memory, and 3D GPU usage
/// and notifies `notify` with `msg` (`services::WM_APP_SYSTEM`) on each update.
pub struct SystemSampler {
    state: Arc<Mutex<SystemView>>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl SystemSampler {
    /// Start periodic system sampling on a background thread.
    ///
    /// Initial memory usage is populated immediately; CPU and GPU percentages
    /// become available after the first `period` elapses so deltas are meaningful.
    pub fn start(notify: HWND, msg: u32, period: Duration) -> SystemSampler {
        let initial_mem = read_memory_gb();
        let initial_view = SystemView {
            cpu: None,
            mem_used_gb: initial_mem.map_or(0.0, |(used, _)| used),
            mem_total_gb: initial_mem.map_or(0.0, |(_, total)| total),
            gpu: None,
            cpu_hist: Vec::with_capacity(HISTORY_LEN),
            gpu_hist: Vec::with_capacity(HISTORY_LEN),
        };

        let state = Arc::new(Mutex::new(initial_view));
        let stop = Arc::new((Mutex::new(false), Condvar::new()));

        let state_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        let notify_raw = notify.0 as isize;

        let handle = thread::Builder::new()
            .name("barhub-sys".to_string())
            .spawn(move || {
                sampler_loop(notify_raw, msg, period, state_bg, stop_bg);
            })
            .ok();

        SystemSampler {
            state,
            stop,
            thread: handle,
        }
    }

    /// Return the latest CPU, memory, and GPU snapshot.
    pub fn snapshot(&self) -> SystemView {
        self.state
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl Drop for SystemSampler {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn sampler_loop(
    notify_raw: isize,
    msg: u32,
    period: Duration,
    state: Arc<Mutex<SystemView>>,
    stop: Arc<(Mutex<bool>, Condvar)>,
) {
    let start = Instant::now();
    let mut prev_cpu = read_cpu_times();
    let mut pdh = PdhGpu::open();
    if is_stopped(&stop) {
        return;
    }
    if let Some(ref mut gpu) = pdh {
        // Baseline collection so the first timed tick produces a valid rate delta.
        gpu.prime();
    }

    // Pace the first sample to `period` from start, ensuring at least a short
    // interval after PDH priming so rate counters have a non-zero denominator.
    let min_after_prime = period.min(Duration::from_millis(200));
    let mut next_tick = (start + period).max(Instant::now() + min_after_prime);

    loop {
        let wait = next_tick.saturating_duration_since(Instant::now());
        if wait_or_stop(&stop, wait) {
            break;
        }
        next_tick = Instant::now() + period;

        let cpu = match (prev_cpu, read_cpu_times()) {
            (Some(prev), Some(cur)) => {
                prev_cpu = Some(cur);
                Some(cpu_percent(prev, cur))
            }
            (None, Some(cur)) => {
                prev_cpu = Some(cur);
                None
            }
            (_, None) => None,
        };

        let mem = read_memory_gb();
        let gpu = pdh.as_mut().and_then(PdhGpu::sample);

        if let Ok(mut view) = state.lock() {
            view.cpu = cpu;
            if let Some(pct) = cpu {
                push_history(&mut view.cpu_hist, pct);
            }
            if let Some((used, total)) = mem {
                view.mem_used_gb = used;
                view.mem_total_gb = total;
            }
            view.gpu = gpu;
            if let Some(pct) = gpu {
                push_history(&mut view.gpu_hist, pct);
            }
        }

        if notify_raw != 0 {
            let hwnd = HWND(notify_raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn is_stopped(stop: &(Mutex<bool>, Condvar)) -> bool {
    stop.0.lock().map(|g| *g).unwrap_or(true)
}

fn wait_or_stop(stop: &(Mutex<bool>, Condvar), period: Duration) -> bool {
    let (lock, cvar) = stop;
    let Ok(guard) = lock.lock() else {
        return true;
    };
    if *guard {
        return true;
    }
    match cvar.wait_timeout(guard, period) {
        Ok((guard, _)) => *guard,
        Err(_) => true,
    }
}

fn push_history(hist: &mut Vec<u8>, value: u8) {
    if hist.len() >= HISTORY_LEN {
        hist.remove(0);
    }
    hist.push(value);
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_cpu_times() -> Option<CpuTimes> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    Some(CpuTimes {
        idle: filetime_to_u64(idle),
        kernel: filetime_to_u64(kernel),
        user: filetime_to_u64(user),
    })
}

fn read_memory_gb() -> Option<(f32, f32)> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    let used = status.ullTotalPhys.saturating_sub(status.ullAvailPhys);
    let used_gb = (used as f64 / BYTES_PER_GIB) as f32;
    let total_gb = (status.ullTotalPhys as f64 / BYTES_PER_GIB) as f32;
    Some((used_gb, total_gb))
}

/// RAII wrapper for a PDH query tracking `\GPU Engine(*engtype_3D)\Utilization Percentage`.
struct PdhGpu {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl PdhGpu {
    fn open() -> Option<Self> {
        let mut query = PDH_HQUERY::default();
        let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if status != ERROR_SUCCESS.0 {
            warn!("system: PdhOpenQueryW failed with 0x{status:08X}; GPU usage unavailable");
            return None;
        }

        let mut counter = PDH_HCOUNTER::default();
        let status = unsafe { PdhAddEnglishCounterW(query, GPU_ENGINE_3D_COUNTER, 0, &mut counter) };
        if status != ERROR_SUCCESS.0 {
            warn!(
                "system: PdhAddEnglishCounterW(GPU Engine 3D) failed with 0x{status:08X}; GPU usage unavailable"
            );
            unsafe {
                let _ = PdhCloseQuery(query);
            }
            return None;
        }

        Some(Self { query, counter })
    }

    fn prime(&mut self) {
        let _ = unsafe { PdhCollectQueryData(self.query) };
    }

    fn sample(&mut self) -> Option<u8> {
        let status = unsafe { PdhCollectQueryData(self.query) };
        if status != ERROR_SUCCESS.0 {
            return None;
        }

        // Wildcard instance counts can grow between the size query and the fetch call.
        for _ in 0..3 {
            let mut buf_size: u32 = 0;
            let mut item_count: u32 = 0;
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut buf_size,
                    &mut item_count,
                    None,
                )
            };

            if status == PDH_CSTATUS_NO_INSTANCE {
                return Some(0);
            }
            if status != PDH_MORE_DATA || buf_size == 0 {
                return None;
            }

            let item_size = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            let elem_count = (buf_size as usize).div_ceil(item_size);
            let mut buf: Vec<MaybeUninit<PDH_FMT_COUNTERVALUE_ITEM_W>> =
                vec![MaybeUninit::uninit(); elem_count];
            let mut alloc_bytes = (elem_count * item_size) as u32;

            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut alloc_bytes,
                    &mut item_count,
                    Some(buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>()),
                )
            };

            if status == PDH_MORE_DATA {
                continue;
            }
            if status == PDH_CSTATUS_NO_INSTANCE {
                return Some(0);
            }
            if status != ERROR_SUCCESS.0 {
                return None;
            }

            let count = (item_count as usize).min(elem_count);
            let mut values = Vec::with_capacity(count);
            for slot in &buf[..count] {
                let item = unsafe { slot.assume_init_ref() };
                let cstatus = item.FmtValue.CStatus;
                if cstatus == PDH_CSTATUS_VALID_DATA || cstatus == PDH_CSTATUS_NEW_DATA {
                    values.push(unsafe { item.FmtValue.Anonymous.doubleValue });
                }
            }
            return Some(gpu_percent(&values));
        }

        None
    }
}

impl Drop for PdhGpu {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_basic() {
        let prev = CpuTimes {
            idle: 100,
            kernel: 150,
            user: 50,
        };
        let cur = CpuTimes {
            idle: 150,   // +50 idle
            kernel: 220, // +70 kernel (includes idle)
            user: 80,    // +30 user -> total +100, busy +50
        };
        assert_eq!(cpu_percent(prev, cur), 50);

        // Zero delta -> 0 without dividing by zero.
        assert_eq!(cpu_percent(cur, cur), 0);

        // Fully busy -> 100.
        let busy_cur = CpuTimes {
            idle: 150,
            kernel: 270,
            user: 130,
        };
        assert_eq!(cpu_percent(cur, busy_cur), 100);

        // Fully idle -> 0.
        let idle_cur = CpuTimes {
            idle: 250,
            kernel: 320,
            user: 80,
        };
        assert_eq!(cpu_percent(cur, idle_cur), 0);
    }

    #[test]
    fn gpu_sum_clamped() {
        assert_eq!(gpu_percent(&[]), 0);
        assert_eq!(gpu_percent(&[12.4, 15.6]), 28);
        assert_eq!(gpu_percent(&[60.0, 55.5]), 100);
        assert_eq!(gpu_percent(&[-10.0, f64::NAN, f64::INFINITY, 23.4]), 23);
    }

    #[test]
    fn push_history_caps_at_30() {
        let mut hist = Vec::new();
        for i in 0..45u8 {
            push_history(&mut hist, i);
        }
        assert_eq!(hist.len(), HISTORY_LEN);
        assert_eq!(hist.first(), Some(&15));
        assert_eq!(hist.last(), Some(&44));
    }

    #[test]
    #[ignore]
    fn system_sampler_smoke() {
        let sampler = SystemSampler::start(
            HWND::default(),
            crate::services::WM_APP_SYSTEM,
            Duration::from_secs(1),
        );
        for i in 1..=3 {
            thread::sleep(Duration::from_millis(1100));
            let snap = sampler.snapshot();
            println!(
                "sample {i}: cpu={:?}% mem={:.2}/{:.2} GB gpu={:?}% cpu_hist={:?} gpu_hist={:?}",
                snap.cpu,
                snap.mem_used_gb,
                snap.mem_total_gb,
                snap.gpu,
                snap.cpu_hist,
                snap.gpu_hist
            );
            assert!(snap.mem_total_gb > 0.0);
            assert!(snap.cpu.is_some());
        }
        drop(sampler);
    }
}
