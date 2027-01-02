use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const LOG_FILE_NAME: &str = "nestcast.log";
const BACKUP_COUNT: usize = 2;
const MAX_ACTIVITY_ENTRIES: usize = 100;

static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();
static LOGGER: OnceLock<FileLogger> = OnceLock::new();
static ACTIVITY_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVITY_LOG: OnceLock<Mutex<VecDeque<ActivityEntry>>> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityEntry {
    pub id: u64,
    pub timestamp: String,
    pub level: String,
    pub message: String,
    pub detail: Option<String>,
}

fn activity_store() -> &'static Mutex<VecDeque<ActivityEntry>> {
    ACTIVITY_LOG.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_ACTIVITY_ENTRIES)))
}

pub fn record_activity(
    app: &AppHandle,
    level: &str,
    message: impl Into<String>,
    detail: Option<String>,
) {
    let entry = ActivityEntry {
        id: ACTIVITY_SEQ.fetch_add(1, Ordering::Relaxed),
        timestamp: format_utc_millis(SystemTime::now()),
        level: level.into(),
        message: message.into(),
        detail,
    };
    if let Ok(mut list) = activity_store().lock() {
        if list.len() >= MAX_ACTIVITY_ENTRIES {
            list.pop_front();
        }
        list.push_back(entry.clone());
    }
    let _ = app.emit("activity-event", entry);
}

pub fn list_activity() -> Vec<ActivityEntry> {
    activity_store()
        .lock()
        .map(|list| list.iter().cloned().collect())
        .unwrap_or_default()
}

pub fn clear_activity() {
    if let Ok(mut list) = activity_store().lock() {
        list.clear();
    }
}

pub fn logs_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("logs")
}

pub fn init(config_dir: &Path) -> Result<PathBuf, String> {
    let dir = logs_dir(config_dir);
    if let Some(existing) = LOG_DIR.get() {
        return Ok(existing.clone());
    }
    fs::create_dir_all(&dir).map_err(|err| format!("Could not create logs directory: {err}"))?;
    let path = dir.join(LOG_FILE_NAME);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| format!("Could not open log file: {err}"))?;
    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);

    let logger = LOGGER.get_or_init(|| FileLogger {
        path,
        state: Mutex::new(LogState { file, size }),
    });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Debug);
    }
    let _ = LOG_DIR.set(dir.clone());
    Ok(dir)
}

struct LogState {
    file: File,
    size: u64,
}

struct FileLogger {
    path: PathBuf,
    state: Mutex<LogState>,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let target = metadata.target();
        if target.starts_with("nestcast") || target.starts_with("cidermill_airplay") {
            metadata.level() <= Level::Debug
        } else {
            metadata.level() <= Level::Warn
        }
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format_record(record);
        #[cfg(debug_assertions)]
        eprint!("{line}");
        if let Ok(mut state) = self.state.lock() {
            write_rotated(&self.path, &mut state, line.as_bytes(), MAX_LOG_BYTES);
        }
    }

    fn flush(&self) {
        if let Ok(mut state) = self.state.lock() {
            let _ = state.file.flush();
        }
    }
}

fn format_record(record: &Record<'_>) -> String {
    let ts = format_utc_millis(SystemTime::now());
    let level = match record.level() {
        Level::Error => "ERROR",
        Level::Warn => "WARN ",
        Level::Info => "INFO ",
        Level::Debug => "DEBUG",
        Level::Trace => "TRACE",
    };
    format!("{ts} {level} [{}] {}\n", record.target(), record.args())
}

fn write_rotated(path: &Path, state: &mut LogState, bytes: &[u8], max_bytes: u64) {
    if state.size > 0 && state.size.saturating_add(bytes.len() as u64) > max_bytes {
        rotate_files(path, state);
    }
    if state.file.write_all(bytes).is_ok() {
        state.size = state.size.saturating_add(bytes.len() as u64);
        let _ = state.file.flush();
    }
}

fn rotate_files(path: &Path, state: &mut LogState) {
    let _ = state.file.flush();
    for index in (1..=BACKUP_COUNT).rev() {
        let dst = rotated_path(path, index);
        if index == 1 {
            let _ = fs::rename(path, &dst);
        } else {
            let src = rotated_path(path, index - 1);
            if src.exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
    }
    if let Ok(file) = OpenOptions::new().create(true).truncate(true).write(true).open(path) {
        state.file = file;
        state.size = 0;
    }
}

fn rotated_path(path: &Path, index: usize) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(LOG_FILE_NAME);
    path.with_file_name(format!("{name}.{index}"))
}

/// Formats `SystemTime` as `YYYY-MM-DDTHH:MM:SS.mmmZ` without pulling in a date crate.
fn format_utc_millis(time: SystemTime) -> String {
    let duration = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = duration.as_secs();
    let millis = duration.subsec_millis();
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days((total_secs / 86_400) as i64);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::{format_utc_millis, rotated_path, write_rotated, LogState};
    use std::fs::{self, OpenOptions};
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn formats_utc_timestamp() {
        assert_eq!(format_utc_millis(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        // 2027-01-02T14:30:15.250Z = 20820 days + 52215s
        let ts = UNIX_EPOCH + Duration::new(20_820 * 86_400 + 52_215, 250_000_000);
        assert_eq!(format_utc_millis(ts), "2027-01-02T14:30:15.250Z");
    }

    #[test]
    fn rotates_log_when_size_limit_exceeded() {
        let dir = std::env::temp_dir().join(format!("nestcast-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("nestcast.log");
        let file = OpenOptions::new().create(true).write(true).open(&path).unwrap();
        let mut state = LogState { file, size: 0 };

        write_rotated(&path, &mut state, b"12345678\n", 10);
        write_rotated(&path, &mut state, b"abcdef\n", 10);
        write_rotated(&path, &mut state, b"ZZZZZZ\n", 10);

        assert_eq!(fs::read_to_string(&path).unwrap(), "ZZZZZZ\n");
        assert_eq!(fs::read_to_string(rotated_path(&path, 1)).unwrap(), "abcdef\n");
        assert_eq!(fs::read_to_string(rotated_path(&path, 2)).unwrap(), "12345678\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
