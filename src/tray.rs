//! Notification-area (tray) icon, hand-rolled on windows-sys.
//!
//! A dedicated thread owns a hidden top-level window and blocks
//! in GetMessageW; it never polls. Show and Exit are not delivered
//! as egui viewport commands (a hidden window runs no frames to
//! drain them): the tray thread sets flags in TrayChannel and
//! wakes the window with plain Win32, and the app polls the flags
//! in a frame. The tray thread also activates the main window
//! itself at the moment of the pick, because a background process
//! loses its foreground right once the click's moment passes; the
//! app's in-frame Focus runs only when the tray-side activation
//! did not land.
//!
//! Hiding hands the foreground back to the window the user came
//! from: an EVENT_SYSTEM_FOREGROUND hook records recent foreign
//! foreground windows that pass judge_foreground, and once the
//! main window is actually invisible the tray thread activates
//! the first candidate still live and eligible. A completed
//! hand-off is guarded briefly against programmatic switches
//! away from the target. A tray Exit picked while hidden runs
//! its foreground sequence in the tray thread and wakes the app
//! without presenting its window (see win::exit_from_hidden).
//!
//! The icon is pinned to NOTIFYICON_VERSION_4; callbacks are
//! decoded accepting both that layout and the legacy one. When
//! Explorer restarts, the TaskbarCreated broadcast re-registers
//! the icon. The app counts the tray as available only while the
//! thread runs and the icon is registered, so losing either
//! re-shows a hidden window instead of stranding it.
//!
//! Layout: logic.rs holds the OS-independent decisions,
//! foreground.rs the hand-off eligibility and history, win.rs
//! the Windows thread and Win32 calls. The tray writes nothing
//! in ordinary operation; the app log keeps only its failure
//! lines, all localized.

use std::sync::atomic::{AtomicBool, AtomicUsize};

pub(crate) mod foreground;
pub(crate) mod logic;
#[cfg(windows)]
mod win;

pub(crate) use foreground::*;
pub(crate) use logic::*;
#[cfg(windows)]
pub use win::{capture_startup_foreground, TrayIcon};
#[cfg(windows)]
pub(crate) use win::{request_exit_installer, request_foreground_handoff, seed_startup_foreground};

/// The one channel between the app and the tray thread, created
/// once by the app and shared with every tray spawn, so a settings
/// toggle that restarts the tray can never split it. The tray
/// thread sets the request flags; the app polls them and acts
/// itself. `main_hwnd` goes the other way: the app publishes its
/// main window handle (0 = not known yet) so the tray thread can
/// wake and show that window. `show_activation` carries the tray
/// thread's activation outcome (see activation_code) so the app
/// knows whether its in-frame Focus is still needed.
/// `icon_registered` is the tray thread's report that the shell
/// holds the icon; the app counts the tray as available only
/// while the thread runs and this is set (see tray_is_available).
/// `foreground_history` and `pinned_target` hold the hand-off
/// candidates (see foreground.rs); `pending_handoff` is the hide
/// snapshot the tray thread consumes once the window is hidden.
/// `exit_latched` lets the tray thread verify its hidden-exit
/// wake landed; nothing in the app waits on the tray thread in
/// return, so the exit path cannot deadlock against the wake.
pub struct TrayChannel {
    pub show_requested: AtomicBool,
    pub exit_requested: AtomicBool,
    pub exit_latched: AtomicBool,
    pub show_activation: AtomicUsize,
    // Read only by the Windows tray thread's wake; on other
    // platforms the app still publishes it (there is no tray).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub main_hwnd: AtomicUsize,
    // Read and written only on Windows (the foreground tracking);
    // the app still creates the channel everywhere.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub tray_hwnd: AtomicUsize,
    // Written by the tray thread (and reset by each spawn) on
    // Windows; the app reads it in its availability check.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub icon_registered: AtomicBool,
    // Written only by the tray thread's hook callback on Windows;
    // the history type itself is platform-independent.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub foreground_history: std::sync::Mutex<ForegroundHistory>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub pinned_target: std::sync::Mutex<Option<usize>>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub pending_handoff: std::sync::Mutex<Option<PendingHandoff>>,
}

impl TrayChannel {
    pub fn new() -> Self {
        Self {
            show_requested: AtomicBool::new(false),
            exit_requested: AtomicBool::new(false),
            show_activation: AtomicUsize::new(ACTIVATION_NONE),
            main_hwnd: AtomicUsize::new(0),
            tray_hwnd: AtomicUsize::new(0),
            icon_registered: AtomicBool::new(false),
            foreground_history: std::sync::Mutex::new(ForegroundHistory::new()),
            pinned_target: std::sync::Mutex::new(None),
            pending_handoff: std::sync::Mutex::new(None),
            exit_latched: AtomicBool::new(false),
        }
    }
}

/// Whether the tray counts as available to hide the window into:
/// the tray thread must be running AND the shell must actually
/// hold the icon. Thread liveness alone is not enough — after an
/// Explorer restart the thread survives, and if the icon's
/// re-registration failed there is nothing to click and no way
/// back from a hidden window, so that state must read as absent
/// and take the same tray-lost path as a dead thread.
#[allow(dead_code)] // Used by the app's availability check; tests cover it everywhere.
pub(crate) fn tray_is_available(thread_alive: bool, icon_registered: bool) -> bool {
    thread_alive && icon_registered
}

/// A focus hand-off snapshot, taken by the app in the frame that
/// decides to hide: the pinned target (the window the user came
/// from when the main window last became the foreground) and the
/// foreground history at that moment. The tray thread works from
/// the snapshot, not the live values, because the hide itself
/// fires a foreground event — to whatever window the OS picks —
/// that must not become the target.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // Built by the app's hide handler on Windows; tests cover it everywhere.
pub struct PendingHandoff {
    pub pinned: Option<usize>,
    pub history: Vec<usize>,
}

/// Non-Windows stub: there is no notification area integration, so no
/// tray icon is ever created and closing the window exits as usual.
#[cfg(not(windows))]
pub struct TrayIcon;

#[cfg(not(windows))]
impl TrayIcon {
    pub fn spawn(
        _ctx: eframe::egui::Context,
        _channel: std::sync::Arc<TrayChannel>,
        _logger: crate::logger::Logger,
    ) -> Option<Self> {
        None
    }

    pub fn spawn_headless(
        _stop_requested: std::sync::Arc<std::sync::atomic::AtomicBool>,
        _logger: crate::logger::Logger,
    ) -> Option<Self> {
        None
    }

    pub fn is_alive(&self) -> bool {
        false
    }

    pub fn show_balloon(&self, _title: &str, _text: &str) {}

    pub fn shutdown(self) {}
}

#[cfg(test)]
mod tests {
    use super::tray_is_available;

    #[test]
    fn tray_availability_needs_the_thread_and_the_icon() {
        // The ordinary case: a running thread whose icon the
        // shell holds.
        assert!(tray_is_available(true, true));
        // The thread ended: it took the icon with it.
        assert!(!tray_is_available(false, true));
        // The case this check exists for: the thread survived an
        // Explorer restart but the icon's re-registration failed,
        // so there is no icon to click and no way back from a
        // hidden window — the tray must read as absent.
        assert!(!tray_is_available(true, false));
        assert!(!tray_is_available(false, false));
    }
}
