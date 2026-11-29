//! File logger with 1 MB log rotation.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};

static LOGGER: OnceLock<FileLogger> = OnceLock::new();

const LOG_FILE_NAME: &str = "barhub.log";
const ROTATED_LOG_FILE_NAME: &str = "barhub.log.1";
const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// Return the default per-user state directory (`%LOCALAPPDATA%\barHub`).
pub fn default_state_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        if !local.is_empty() {
            return PathBuf::from(local).join("barHub");
        }
    }
    std::env::temp_dir().join("barHub")
}

/// Initialize global `log` output to `dir/barhub.log`, rotating to `barhub.log.1` above 1 MB.
///
/// Creates `dir` if missing. Errors during setup are ignored rather than panicking so the app
/// can continue running even if the log directory is unavailable.
pub fn init(dir: &Path) {
    let level = configured_level();
    let logger = LOGGER.get_or_init(|| FileLogger {
        level,
        writer: Mutex::new(LogWriter::new(dir.to_path_buf(), MAX_LOG_BYTES)),
    });

    if log::set_logger(logger).is_ok() {
        log::set_max_level(logger.level);
    }
}

fn configured_level() -> LevelFilter {
    match std::env::var("BARHUB_LOG")
        .ok()
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("trace") => LevelFilter::Trace,
        Some("debug") => LevelFilter::Debug,
        Some("warn") => LevelFilter::Warn,
        Some("error") => LevelFilter::Error,
        Some("off") => LevelFilter::Off,
        _ => LevelFilter::Info,
    }
}

struct FileLogger {
    level: LevelFilter,
    writer: Mutex<LogWriter>,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let ts = format_utc_timestamp(SystemTime::now());
        let line = format!(
            "{ts} [{}] [{}] {}\n",
            level_tag(record.level()),
            record.target(),
            record.args()
        );
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.write_line(&line);
    }

    fn flush(&self) {
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.flush();
    }
}

fn level_tag(level: Level) -> &'static str {
    match level {
        Level::Error => "ERROR",
        Level::Warn => "WARN ",
        Level::Info => "INFO ",
        Level::Debug => "DEBUG",
        Level::Trace => "TRACE",
    }
}

struct LogWriter {
    dir: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    bytes_written: u64,
}

impl LogWriter {
    fn new(dir: PathBuf, max_bytes: u64) -> Self {
        let mut writer = Self {
            dir,
            max_bytes: max_bytes.max(1),
            file: None,
            bytes_written: 0,
        };
        writer.open_or_rotate_on_start();
        writer
    }

    fn log_path(&self) -> PathBuf {
        self.dir.join(LOG_FILE_NAME)
    }

    fn rotated_path(&self) -> PathBuf {
        self.dir.join(ROTATED_LOG_FILE_NAME)
    }

    fn open_or_rotate_on_start(&mut self) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.log_path();
        if let Ok(meta) = fs::metadata(&path) {
            if meta.len() >= self.max_bytes {
                self.rotate_files();
            }
        }
        self.open_append();
    }

    fn open_append(&mut self) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.log_path();
        if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
            self.bytes_written = file.metadata().map(|m| m.len()).unwrap_or(0);
            self.file = Some(file);
        }
    }

    fn rotate_files(&mut self) {
        self.file = None;
        let current = self.log_path();
        let rotated = self.rotated_path();
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(&current, &rotated);
        self.bytes_written = 0;
    }

    fn write_line(&mut self, line: &str) {
        let incoming = line.len() as u64;
        if self.bytes_written > 0 && self.bytes_written.saturating_add(incoming) > self.max_bytes {
            self.rotate_files();
        }
        if self.file.is_none() {
            self.open_append();
        }
        if let Some(file) = self.file.as_mut() {
            if file.write_all(line.as_bytes()).is_ok() {
                let _ = file.flush();
                self.bytes_written = self.bytes_written.saturating_add(incoming);
            }
        }
    }

    fn flush(&mut self) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
    }
}

/// Format a `SystemTime` as `YYYY-MM-DD HH:MM:SS.mmmZ` (UTC) without extra crate dependencies.
fn format_utc_timestamp(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();

    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn utc_timestamp_formats_known_dates() {
        assert_eq!(format_utc_timestamp(UNIX_EPOCH), "1970-01-01 00:00:00.000Z");

        // 2024-02-29 12:34:56.789Z (leap day): 19782 days since 1970-01-01
        let secs = 19_782 * 86_400 + 12 * 3_600 + 34 * 60 + 56;
        let t = UNIX_EPOCH + Duration::new(secs, 789_000_000);
        assert_eq!(format_utc_timestamp(t), "2024-02-29 12:34:56.789Z");
    }

    #[test]
    fn log_writer_creates_dir_and_rotates_above_limit() {
        let dir = std::env::temp_dir().join(format!("barhub-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let mut writer = LogWriter::new(dir.clone(), 50);
        writer.write_line("012345678901234567890123456789\n"); // 31 bytes
        assert!(dir.join(LOG_FILE_NAME).exists());
        assert!(!dir.join(ROTATED_LOG_FILE_NAME).exists());

        // Second line pushes total to 62 > 50, triggering rotation.
        writer.write_line("second-line-after-rotation----\n");
        let rotated = fs::read_to_string(dir.join(ROTATED_LOG_FILE_NAME)).expect("rotated log");
        let current = fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("current log");
        assert_eq!(rotated, "012345678901234567890123456789\n");
        assert_eq!(current, "second-line-after-rotation----\n");

        // Third line rotates again, replacing barhub.log.1 cleanly on Windows.
        writer.write_line("third-line-replaces-backup----\n");
        let rotated2 = fs::read_to_string(dir.join(ROTATED_LOG_FILE_NAME)).expect("rotated log 2");
        let current2 = fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("current log 2");
        assert_eq!(rotated2, "second-line-after-rotation----\n");
        assert_eq!(current2, "third-line-replaces-backup----\n");

        drop(writer);
        let _ = fs::remove_dir_all(&dir);
    }
}
