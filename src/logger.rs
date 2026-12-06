use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
#[cfg(not(windows))]
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;

const MAX_LOG_LINES: usize = 500;

#[derive(Clone, Default)]
pub struct Logger {
    inner: Arc<Mutex<LoggerInner>>,
    file: Arc<Mutex<Option<File>>>,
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
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let mut guard = self
            .file
            .lock()
            .map_err(|_| io::Error::other("logger lock poisoned"))?;
        *guard = Some(file);
        Ok(())
    }

    pub fn push(&self, message: impl AsRef<str>) {
        let line = format!("[{}] {}", current_timestamp(), message.as_ref());
        let ctx = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.buffer_lines {
                if guard.lines.len() >= MAX_LOG_LINES {
                    guard.lines.pop_front();
                }
                guard.lines.push_back(line.clone());
            }
            guard.ctx.clone()
        };
        let file_line = format!("{line}\n");
        let file_error = match self.file.lock() {
            Ok(mut guard) => {
                let error = guard
                    .as_mut()
                    .and_then(|file| file.write_all(file_line.as_bytes()).err());
                if error.is_some() {
                    *guard = None;
                }
                error
            }
            Err(_) => None,
        };
        if let Some(err) = file_error {
            // English on purpose: the logger reports its own failure
            // here; it must not depend on i18n.
            let _ = writeln!(io::stderr().lock(), "headless log write failed: {err}");
        }
        if let Some(ctx) = ctx {
            ctx.request_repaint();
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

#[cfg(windows)]
fn current_timestamp() -> String {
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
    format!("{:02}:{:02}:{:02}", time.wHour, time.wMinute, time.wSecond)
}

#[cfg(not(windows))]
fn current_timestamp() -> String {
    // Fallback for development builds only; the app ships on Windows,
    // where the local time above is used.
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day_secs = secs % 86_400;
    let hours = day_secs / 3_600;
    let minutes = (day_secs % 3_600) / 60;
    let seconds = day_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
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
    fn default_logger_still_buffers_lines_for_the_gui() {
        let logger = Logger::new();
        logger.push("gui line");

        assert_eq!(logger.line_count(), 1);
        assert!(logger.snapshot()[0].contains("gui line"));
    }
}
