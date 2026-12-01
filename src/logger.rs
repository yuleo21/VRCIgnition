use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;

const MAX_LOG_LINES: usize = 500;

/// UI とバックグラウンドタスク間で共有する簡易ログバッファ。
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
}

fn current_timestamp() -> String {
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
