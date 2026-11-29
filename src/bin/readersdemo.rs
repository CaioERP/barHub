//! Manual verification binary for battery reader threads.
//!
//! Spawns all registered readers with a no-op notify callback, prints every
//! emitted reading with a timestamp for `--seconds N` (default 90), then sets
//! `stop` and joins the threads.
//!
//! Usage: readersdemo [--seconds N] [--debug]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

use barhub::model::{BatteryReading, DeviceInfo};
use barhub::readers::{all_devices, spawn_all, ReaderCtx, ReaderMsg, RescanSignal};

static START: OnceLock<Instant> = OnceLock::new();

struct StderrLogger {
    max_level: log::LevelFilter,
}

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= self.max_level
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let elapsed = START.get().map_or(0.0, |t| t.elapsed().as_secs_f64());
            eprintln!(
                "[+{:>7.3}s {:<5} {}] {}",
                elapsed,
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

fn format_seen(start: Instant, info: &DeviceInfo) -> String {
    format!(
        "+{:>7.3}s  SEEN  {:<24} kind={:?} name={:?} model={:?}",
        start.elapsed().as_secs_f64(),
        info.id.0,
        info.kind,
        info.name,
        info.model
    )
}

fn format_reading(start: Instant, r: &BatteryReading) -> String {
    let pct = match r.percent {
        Some(p) => format!("{p}%"),
        None => "—".to_string(),
    };
    format!(
        "+{:>7.3}s  {:<24} percent={:<4} state={:?}",
        start.elapsed().as_secs_f64(),
        r.device.0,
        pct,
        r.state
    )
}

fn format_msg(start: Instant, msg: &ReaderMsg) -> String {
    match msg {
        ReaderMsg::Seen(info) => format_seen(start, info),
        ReaderMsg::Reading(r) => format_reading(start, r),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let seconds: u64 = args
        .iter()
        .position(|a| a == "--seconds")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(90);
    let debug = args.iter().any(|a| a == "--debug");

    let start = Instant::now();
    let _ = START.set(start);

    let level = if debug {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Info
    };
    let logger = Box::leak(Box::new(StderrLogger { max_level: level }));
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }

    let devices = all_devices();
    println!(
        "readersdemo: listening for {seconds}s across {} device(s): {}",
        devices.len(),
        devices
            .iter()
            .map(|d| format!("{} ({})", d.id.0, d.model))
            .collect::<Vec<_>>()
            .join(", ")
    );

    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let ctx = ReaderCtx {
        tx,
        notify: Arc::new(|| {}),
        rescan: RescanSignal::new(),
        stop: Arc::clone(&stop),
    };

    let handles = spawn_all(ctx);
    let deadline = start + Duration::from_secs(seconds);
    let mut count = 0usize;

    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(500))) {
            Ok(msg) => {
                count += 1;
                println!("{}", format_msg(start, &msg));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    println!(
        "readersdemo: stopping after {:.3}s...",
        start.elapsed().as_secs_f64()
    );
    let join_start = Instant::now();
    stop.store(true, Ordering::Relaxed);

    let thread_count = handles.len();
    for handle in handles {
        if handle.join().is_err() {
            eprintln!("readersdemo: a reader thread panicked!");
        }
    }
    let join_elapsed = join_start.elapsed();

    while let Ok(msg) = rx.try_recv() {
        count += 1;
        println!("{}", format_msg(start, &msg));
    }

    println!(
        "readersdemo: joined {thread_count} thread(s) in {:.3}s (readings received: {count})",
        join_elapsed.as_secs_f64()
    );
    if join_elapsed > Duration::from_secs(2) {
        eprintln!(
            "readersdemo: WARNING: join took {:.3}s (> 2s target)",
            join_elapsed.as_secs_f64()
        );
    }
}
