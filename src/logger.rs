use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
#[cfg(not(windows))]
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;

const MAX_LOG_LINES: usize = 500;

#[derive(Clone, Default)]
pub struct Logger {
    inner: Arc<Mutex<LoggerInner>>,
}

#[derive(Default)]
struct LoggerInner {
    lines: VecDeque<String>,
    ctx: Option<egui::Context>,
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

    pub fn push(&self, message: impl AsRef<str>) {
        let line = format!("[{}] {}", current_timestamp(), message.as_ref());
        let ctx = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard.lines.len() >= MAX_LOG_LINES {
                guard.lines.pop_front();
            }
            guard.lines.push_back(line);
            guard.ctx.clone()
        };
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
        self.inner.lock().map(|guard| guard.lines.len()).unwrap_or(0)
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
    format!(
        "{:02}:{:02}:{:02}",
        time.wHour, time.wMinute, time.wSecond
    )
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
