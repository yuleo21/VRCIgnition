use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(windows))]
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;

const MAX_LOG_LINES: usize = 500;

/// The size a log file may reach before it rotates to a ".old" file.
pub(crate) const LOG_FILE_CAP_BYTES: u64 = 1 << 20;

#[derive(Clone)]
pub struct Logger {
    inner: Arc<Mutex<LoggerInner>>,
    file: Arc<Mutex<Option<LogFile>>>,
    repaint_enabled: Arc<AtomicBool>,
    // Diagnostic lines (memory readings, font loading, tray
    // notice bookkeeping) only reach the log while this is on;
    // the setting defaults off so the log stays readable.
    debug_enabled: Arc<AtomicBool>,
    // Set while a log-file write failure episode is ongoing: the
    // failure is surfaced once per episode (in-memory line plus
    // stderr), and a line that reaches the file again clears it,
    // so a later failure is reported again.
    file_error_reported: Arc<AtomicBool>,
}

impl Default for Logger {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(LoggerInner::default())),
            file: Arc::new(Mutex::new(None)),
            repaint_enabled: Arc::new(AtomicBool::new(true)),
            debug_enabled: Arc::new(AtomicBool::new(false)),
            file_error_reported: Arc::new(AtomicBool::new(false)),
        }
    }
}

struct LogFile {
    file: Option<File>,
    path: PathBuf,
    bytes_written: u64,
    limit: u64,
}

impl LogFile {
    fn write_line(&mut self, line: &str) -> io::Result<()> {
        // A handle dropped by an earlier failure is reopened
        // first: the state (path, rotation count) is kept across
        // failures, so a later line retries instead of file
        // logging staying off for the rest of the run.
        if self.file.is_none() {
            self.file = Some(open_log_file(&self.path)?);
        }
        let result = self.write_open_line(line);
        if result.is_err() {
            self.file = None;
        }
        result
    }

    fn write_open_line(&mut self, line: &str) -> io::Result<()> {
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        file.write_all(line.as_bytes())?;
        self.bytes_written = self.bytes_written.saturating_add(line.len() as u64);
        if self.bytes_written >= self.limit {
            self.rotate()?;
        }
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file = None;
        rotate_log_file(&self.path)?;
        self.file = Some(open_log_file(&self.path)?);
        self.bytes_written = 0;
        Ok(())
    }
}

fn open_log_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

fn rotate_log_file(path: &Path) -> io::Result<()> {
    std::fs::rename(path, rotated_path(path))
}

struct LoggerInner {
    lines: VecDeque<String>,
    ctx: Option<egui::Context>,
    buffer_lines: bool,
}

impl Default for LoggerInner {
    fn default() -> Self {
        Self {
            lines: VecDeque::new(),
            ctx: None,
            buffer_lines: true,
        }
    }
}

impl Logger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_egui_ctx(&self, ctx: egui::Context) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.ctx = Some(ctx);
        }
    }

    /// Drops the retained window context (background mode: the
    /// window is gone, and keeping the context would keep its
    /// font atlas and widget state allocated for the whole
    /// background phase). Lines keep buffering and writing to
    /// the file; they just stop asking a window to repaint.
    pub fn clear_egui_ctx(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.ctx = None;
        }
    }

    /// While disabled, push() still buffers and writes lines but does
    /// not request a repaint for each one. The app disables this while
    /// the window is hidden in the tray, so log lines do not keep
    /// waking the hidden window.
    pub fn set_repaint_enabled(&self, enabled: bool) {
        self.repaint_enabled.store(enabled, Ordering::SeqCst);
    }

    /// Stops retaining log lines in memory and releases any already buffered lines.
    /// File logging remains enabled when configured.
    pub fn disable_in_memory_buffering(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.buffer_lines = false;
            guard.lines.clear();
        }
    }

    /// Appends every subsequent log line to `path`. Used by headless
    /// mode, where there is no log panel to display the in-memory lines.
    pub fn set_log_file(&self, path: &Path) -> io::Result<()> {
        let bytes_written = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        let file = open_log_file(path)?;
        let mut guard = self
            .file
            .lock()
            .map_err(|_| io::Error::other("logger lock poisoned"))?;
        *guard = Some(LogFile {
            file: Some(file),
            path: path.to_path_buf(),
            bytes_written,
            limit: LOG_FILE_CAP_BYTES,
        });
        self.file_error_reported.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub fn set_debug_enabled(&self, enabled: bool) {
        self.debug_enabled.store(enabled, Ordering::SeqCst);
    }

    /// A diagnostic line: kept only while the diagnostic-log
    /// setting is on.
    pub fn push_debug(&self, message: impl AsRef<str>) {
        if self.debug_enabled.load(Ordering::SeqCst) {
            self.push(message);
        }
    }

    pub fn push(&self, message: impl AsRef<str>) {
        // Each line is formatted only for the sinks that will use
        // it: the panel line is wasted work once in-memory buffering
        // is disabled (headless), and the file line is wasted when
        // no log file is set (GUI). The timestamps are still taken
        // at most once per push, so the two sinks never disagree.
        let mut timestamps: Option<(String, String)> = None;
        let ctx = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.buffer_lines {
                let (time, _) = timestamps.get_or_insert_with(current_timestamps);
                let line = format!("[{}] {}", time, message.as_ref());
                if guard.lines.len() >= MAX_LOG_LINES {
                    guard.lines.pop_front();
                }
                guard.lines.push_back(line);
            }
            guard.ctx.clone()
        };
        let (file_configured, file_error) = match self.file.lock() {
            Ok(mut guard) => {
                let configured = guard.is_some();
                let error = guard.as_mut().and_then(|state| {
                    let (_, datetime) = timestamps.get_or_insert_with(current_timestamps);
                    let file_line = format!("[{}] {}\n", datetime, message.as_ref());
                    state.write_line(&file_line).err()
                });
                (configured, error)
            }
            Err(_) => (false, None),
        };
        match &file_error {
            Some(err) => {
                // Surface the failure once per episode: a line in
                // the in-memory log (the GUI's log panel) plus the
                // stderr line. The file state is kept, so later
                // lines retry the write (see LogFile::write_line)
                // instead of file logging staying off.
                if !self.file_error_reported.swap(true, Ordering::SeqCst) {
                    // English on purpose: the logger reports its
                    // own failure here; it must not depend on i18n.
                    let _ = writeln!(io::stderr().lock(), "headless log write failed: {err}");
                    if let Ok(mut guard) = self.inner.lock() {
                        if guard.buffer_lines {
                            let (time, _) = current_timestamps();
                            let notice = format!("[{time}] Log file write failed: {err}");
                            if guard.lines.len() >= MAX_LOG_LINES {
                                guard.lines.pop_front();
                            }
                            guard.lines.push_back(notice);
                        }
                    }
                }
            }
            None => {
                if file_configured {
                    // A line reached the file again: the episode
                    // is over, and a later failure reports afresh.
                    self.file_error_reported.store(false, Ordering::SeqCst);
                }
            }
        }
        if let Some(ctx) = ctx {
            if self.repaint_enabled.load(Ordering::SeqCst) {
                ctx.request_repaint();
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.lines.clear();
        }
    }

    pub fn snapshot(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|guard| guard.lines.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn line_count(&self) -> usize {
        self.inner
            .lock()
            .map(|guard| guard.lines.len())
            .unwrap_or(0)
    }

    /// Copies only the lines in `range` (clamped to what exists), so
    /// the log view can render the visible rows without cloning the
    /// whole buffer every frame.
    pub fn lines_in_range(&self, range: std::ops::Range<usize>) -> Vec<String> {
        self.inner
            .lock()
            .map(|guard| {
                let start = range.start.min(guard.lines.len());
                let end = range.end.min(guard.lines.len()).max(start);
                guard
                    .lines
                    .iter()
                    .skip(start)
                    .take(end - start)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// All lines joined with newlines, for the Copy button.
    pub fn text(&self) -> String {
        self.snapshot().join("\n")
    }
}

/// Returns the time as "HH:MM:SS" and as "YYYY-MM-DD HH:MM:SS".
#[cfg(windows)]
fn current_timestamps() -> (String, String) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;

    let mut time = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe { GetLocalTime(&mut time) };
    let time_text = format!("{:02}:{:02}:{:02}", time.wHour, time.wMinute, time.wSecond);
    let datetime_text = format!(
        "{:04}-{:02}-{:02} {}",
        time.wYear, time.wMonth, time.wDay, time_text
    );
    (time_text, datetime_text)
}

/// Returns the time as "HH:MM:SS" and as "YYYY-MM-DD HH:MM:SS".
#[cfg(not(windows))]
fn current_timestamps() -> (String, String) {
    // Fallback for development builds only; the app ships on Windows,
    // where the local time above is used. This path uses UTC.
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let day_secs = secs % 86_400;
    let hours = day_secs / 3_600;
    let minutes = (day_secs % 3_600) / 60;
    let seconds = day_secs % 60;
    let (year, month, day) = civil_from_days(days);
    let time_text = format!("{hours:02}:{minutes:02}:{seconds:02}");
    let datetime_text = format!("{year:04}-{month:02}-{day:02} {time_text}");
    (time_text, datetime_text)
}

#[cfg(not(windows))]
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_log_appends_lines_written_after_setup() {
        let path = std::env::temp_dir().join(format!(
            "vrc_ignition_logger_test_{}.log",
            std::process::id()
        ));
        let logger = Logger::new();
        logger.set_log_file(&path).expect("open log file");
        logger.push("first line");
        logger.push("second line");
        drop(logger);

        let contents = std::fs::read_to_string(&path).expect("read log file");
        assert!(contents.contains("first line"));
        assert!(contents.contains("second line"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn disabling_buffering_keeps_file_logging_but_does_not_retain_lines() {
        let path = std::env::temp_dir().join(format!(
            "vrc_ignition_logger_headless_test_{}.log",
            std::process::id()
        ));
        let logger = Logger::new();
        logger.disable_in_memory_buffering();
        logger.set_log_file(&path).expect("open log file");
        logger.push("headless line");

        assert_eq!(logger.line_count(), 0);
        assert!(logger.snapshot().is_empty());
        drop(logger);

        let contents = std::fs::read_to_string(&path).expect("read log file");
        assert!(contents.contains("headless line"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn file_lines_carry_a_date_but_in_memory_lines_do_not() {
        let path = std::env::temp_dir().join(format!(
            "vrc_ignition_logger_date_test_{}.log",
            std::process::id()
        ));
        let logger = Logger::new();
        logger.set_log_file(&path).expect("open log file");
        logger.push("dated line");

        let memory_line = logger.snapshot()[0].clone();
        drop(logger);

        let contents = std::fs::read_to_string(&path).expect("read log file");
        let file_line = contents.lines().next().expect("file line");
        // File: "[YYYY-MM-DD HH:MM:SS] dated line"
        assert!(file_line[1..5].chars().all(|c| c.is_ascii_digit()));
        assert_eq!(&file_line[5..6], "-");
        assert_eq!(&file_line[8..9], "-");
        assert!(file_line.contains("dated line"));
        // In memory: "[HH:MM:SS] dated line", with no date.
        assert!(!memory_line.contains('-'));
        assert!(memory_line.contains("dated line"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rotate_log_file_renames_to_old_and_opens_fresh() {
        let path = std::env::temp_dir().join(format!(
            "vrc_ignition_logger_rotate_test_{}.log",
            std::process::id()
        ));
        std::fs::write(&path, "previous contents\n").expect("write log file");
        rotate_log_file(&path).expect("rotate log file");
        let old_path = rotated_path(&path);
        assert_eq!(
            std::fs::read_to_string(&old_path).expect("read old log"),
            "previous contents\n"
        );
        assert!(!path.exists());
        let _ = std::fs::remove_file(old_path);
    }

    #[test]
    fn file_log_rotates_when_the_limit_is_reached() {
        let path = std::env::temp_dir().join(format!(
            "vrc_ignition_logger_limit_test_{}.log",
            std::process::id()
        ));
        let logger = Logger::new();
        logger.set_log_file(&path).expect("open log file");
        if let Ok(mut guard) = logger.file.lock() {
            if let Some(state) = guard.as_mut() {
                state.limit = 40;
            }
        }
        logger.push("first line that fills the file past the small limit");
        logger.push("second line");
        drop(logger);

        let old_path = rotated_path(&path);
        let old_contents = std::fs::read_to_string(&old_path).expect("read old log");
        assert!(old_contents.contains("first line"));
        let contents = std::fs::read_to_string(&path).expect("read log file");
        assert!(contents.contains("second line"));
        assert!(!contents.contains("first line"));
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(old_path);
    }

    // /dev/full accepts opens but fails every write with ENOSPC,
    // which makes it a deterministic failing log target.
    #[cfg(unix)]
    #[test]
    fn file_write_failure_is_reported_once_and_later_lines_retry() {
        let logger = Logger::new();
        logger
            .set_log_file(Path::new("/dev/full"))
            .expect("open /dev/full");
        logger.push("first failing line");
        logger.push("second failing line");
        let notices = logger
            .snapshot()
            .iter()
            .filter(|line| line.contains("Log file write failed"))
            .count();
        assert_eq!(notices, 1);

        // Point the logger at a writable file: lines flow again,
        // because the failure kept the file state and retried.
        let path = std::env::temp_dir().join(format!(
            "vrc_ignition_logger_recovery_test_{}.log",
            std::process::id()
        ));
        logger.set_log_file(&path).expect("open log file");
        logger.push("recovered line");
        drop(logger);

        let contents = std::fs::read_to_string(&path).expect("read log file");
        assert!(contents.contains("recovered line"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn repaint_flag_defaults_to_enabled_and_is_shared_by_clones() {
        let logger = Logger::new();
        assert!(logger.repaint_enabled.load(Ordering::SeqCst));

        let clone = logger.clone();
        clone.set_repaint_enabled(false);
        assert!(!logger.repaint_enabled.load(Ordering::SeqCst));

        logger.set_repaint_enabled(true);
        assert!(clone.repaint_enabled.load(Ordering::SeqCst));
    }

    #[test]
    fn default_logger_still_buffers_lines_for_the_gui() {
        let logger = Logger::new();
        logger.push("gui line");

        assert_eq!(logger.line_count(), 1);
        assert!(logger.snapshot()[0].contains("gui line"));
    }
}
