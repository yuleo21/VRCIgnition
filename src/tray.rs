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

/// Records a pending focus hand-off for the tray thread and
/// posts it the hand-off message. Called from the app's close
/// handler in the frame that decided to hide. A hand-off is
/// recorded only when the main window itself holds the
/// foreground at this moment (see we_hold_foreground): a
/// background close has no foreground to hand back, and raising
/// the remembered window would steal the one the user is in.
/// All this frame does is snapshot the pinned target and the
/// hook-tracked history into the channel: the activation
/// itself runs in the tray thread, after the queued
/// Visible(false) has drained and the window is actually
/// hidden (see perform_handoff), because an activation issued
/// before the hide is overwritten when the hide lands and the
/// OS runs its own foreground re-selection. The snapshot (not
/// the live values) is what the tray thread works from: the
/// hide itself fires a foreground event, to whatever window
/// the OS picks, and that event must not become the target.
#[cfg(test)]
mod tests {
    use super::{
        activation_code, activation_fallback_needed, activation_from_code, activation_outcome,
        decode_tray_callback, exit_wake, guard_reaction, handoff_candidates, in_frame_focus_needed,
        judge_foreground, preferred_handoff_candidate, tray_anchor, tray_event, tray_is_available,
        tray_menu_action, we_hold_foreground, ActivationOutcome, ExitWake, ForegroundFacts,
        ForegroundHistory, ForegroundReject, GuardReaction, TrayIntent, TrayMenuAction,
        ACTIVATION_NONE, FOREGROUND_CLASS_DENYLIST, FOREGROUND_HISTORY_CAP, GUARD_FRESH_INPUT_MS,
        GUARD_MAX_REASSERTS, MENU_EXIT, MENU_SHOW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };

    #[test]
    fn exit_wake_takes_the_handoff_path_only_for_a_known_hidden_window() {
        // The case being fixed: Exit picked while the window is
        // hidden into the tray — hand-off plus the no-flash wake.
        assert_eq!(exit_wake(true, false), ExitWake::HiddenExit);
        // The window is up: an ordinary close the user is
        // looking at — plain wake, standard OS exit behavior.
        assert_eq!(exit_wake(true, true), ExitWake::Plain);
        // The handle is not published yet (the tray was used
        // before the first frame): the plain wake's own
        // unknown-handle branch is the repaint fallback, and a
        // visibility reading for a window that may not exist
        // must never select the hand-off path.
        assert_eq!(exit_wake(false, false), ExitWake::Plain);
        assert_eq!(exit_wake(false, true), ExitWake::Plain);
    }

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

    #[test]
    fn handoff_requires_the_main_window_to_hold_the_foreground() {
        // The ordinary close: the user is looking at this
        // window, it is the foreground, and the hand-off may
        // give the foreground back.
        assert!(we_hold_foreground(0x100, 0x100));
        // The background close (taskbar thumbnail × while
        // working in another window): the foreground is the
        // other window, and nothing may be recorded.
        assert!(!we_hold_foreground(0x200, 0x100));
        // No foreground window at all: nothing to hand back.
        assert!(!we_hold_foreground(0, 0x100));
        // The main handle is not published yet: never treated
        // as holding the foreground, whatever the OS reports.
        assert!(!we_hold_foreground(0x100, 0));
        assert!(!we_hold_foreground(0, 0));
    }

    #[test]
    fn handoff_candidate_prefers_a_non_minimized_window() {
        // (window, is-minimized) pairs in preference order.
        // The first entry wins when it is not minimized.
        assert_eq!(
            preferred_handoff_candidate(&[(0x100, false), (0x200, false)]),
            Some(0x100)
        );
        // A minimized head is passed over for the next visible
        // window: SetForegroundWindow would not restore it.
        assert_eq!(
            preferred_handoff_candidate(&[(0x100, true), (0x200, false)]),
            Some(0x200)
        );
        // With only minimized candidates, the first is the
        // fallback — a hand-off to it beats none at all.
        assert_eq!(
            preferred_handoff_candidate(&[(0x100, true), (0x200, true)]),
            Some(0x100)
        );
        assert_eq!(preferred_handoff_candidate(&[]), None);
    }

    #[test]
    fn foreground_history_is_newest_first_deduped_and_capped() {
        // The hook's records, in the order the OS reported the
        // switches: newest first, a repeat moves to the front
        // instead of duplicating, and the cap drops the oldest.
        let mut history = ForegroundHistory::new();
        assert!(history.entries().is_empty());
        history.record(0x100);
        history.record(0x200);
        history.record(0x300);
        assert_eq!(history.entries(), &[0x300, 0x200, 0x100]);
        history.record(0x100);
        assert_eq!(history.entries(), &[0x100, 0x300, 0x200]);
        history.record(0x400);
        history.record(0x500);
        assert_eq!(history.entries().len(), FOREGROUND_HISTORY_CAP);
        assert_eq!(history.entries(), &[0x500, 0x400, 0x100, 0x300]);
        // Null is never a window and is never recorded.
        history.record(0);
        assert_eq!(history.entries(), &[0x500, 0x400, 0x100, 0x300]);
        // A snapshot is a copy of the same order.
        assert_eq!(history.snapshot(), history.entries().to_vec());
    }

    /// A plain work window's facts: the baseline the eligibility
    /// table mutates one fact at a time.
    fn work_window_facts() -> ForegroundFacts {
        ForegroundFacts {
            pid_is_ours: false,
            class_name: "CabinetWClass".to_string(),
            visible: true,
            cloaked: false,
            has_owner: false,
            ex_style: 0,
        }
    }

    #[test]
    fn judge_foreground_accepts_a_normal_work_window() {
        assert_eq!(judge_foreground(&work_window_facts()), Ok(()));
        // An empty title is not a rejection: a window between
        // titles is still a work window.
        let mut facts = work_window_facts();
        facts.class_name = "SomeAppMainWindow".to_string();
        assert_eq!(judge_foreground(&facts), Ok(()));
    }

    #[test]
    fn judge_foreground_rejects_our_own_process_first() {
        // Any window of this process — main, tray, or a helper —
        // is never a target, whatever else is true of it.
        let mut facts = work_window_facts();
        facts.pid_is_ours = true;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::OurProcess));
        // The process check outranks the rest of the table.
        facts.visible = false;
        facts.cloaked = true;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::OurProcess));
    }

    #[test]
    fn judge_foreground_rejects_every_denylisted_shell_class() {
        // The case-2 pollution: the taskbar, the notification
        // overflow and the Alt-Tab switcher itself flash through
        // the foreground around a tray click and must never be
        // recorded as the window the user was working in.
        for class in FOREGROUND_CLASS_DENYLIST {
            let mut facts = work_window_facts();
            facts.class_name = class.to_string();
            assert_eq!(
                judge_foreground(&facts),
                Err(ForegroundReject::DenylistedClass),
                "class {class} must be rejected"
            );
        }
        // The denylist is exact-match: a class that merely
        // contains a listed name is a different window.
        let mut facts = work_window_facts();
        facts.class_name = "MyShell_TrayWndClone".to_string();
        assert_eq!(judge_foreground(&facts), Ok(()));
    }

    #[test]
    fn judge_foreground_rejects_invisible_cloaked_and_owned_windows() {
        let mut facts = work_window_facts();
        facts.visible = false;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::NotVisible));

        let mut facts = work_window_facts();
        facts.cloaked = true;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::Cloaked));

        let mut facts = work_window_facts();
        facts.has_owner = true;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::HasOwner));
    }

    #[test]
    fn judge_foreground_toolwindow_needs_the_appwindow_bit() {
        // A bare tool window (floating palette) is not a task
        // window; a tool window that also forces itself onto the
        // taskbar is one.
        let mut facts = work_window_facts();
        facts.ex_style = WS_EX_TOOLWINDOW;
        assert_eq!(
            judge_foreground(&facts),
            Err(ForegroundReject::ToolwindowWithoutAppWindow)
        );

        let mut facts = work_window_facts();
        facts.ex_style = WS_EX_TOOLWINDOW | WS_EX_APPWINDOW;
        assert_eq!(judge_foreground(&facts), Ok(()));

        let mut facts = work_window_facts();
        facts.ex_style = WS_EX_APPWINDOW;
        assert_eq!(judge_foreground(&facts), Ok(()));
    }

    #[test]
    fn handoff_candidates_put_the_pin_first_and_dedupe() {
        // The pin is the window the user came from; the history
        // behind it is the fallback. The pin usually IS the
        // history's head and must not appear twice.
        assert_eq!(
            handoff_candidates(Some(0x100), &[0x100, 0x200, 0x300]),
            vec![0x100, 0x200, 0x300]
        );
        assert_eq!(
            handoff_candidates(Some(0x50), &[0x100, 0x200]),
            vec![0x50, 0x100, 0x200]
        );
        assert_eq!(
            handoff_candidates(None, &[0x100, 0x200]),
            vec![0x100, 0x200]
        );
        // No pin and no history: no candidates. Null is never a
        // candidate, from either source.
        assert!(handoff_candidates(None, &[]).is_empty());
        assert_eq!(handoff_candidates(Some(0), &[0, 0x100]), vec![0x100]);
    }

    #[test]
    fn guard_keeps_watching_while_the_target_holds() {
        // The target in the foreground is the state the guard
        // exists to protect: nothing about it ends or spends
        // anything — not even a spent cap or a fresh-input
        // reading (the user clicking the target window itself
        // is not a theft).
        assert_eq!(guard_reaction(true, false, 10_000, 0), GuardReaction::Keep);
        assert_eq!(
            guard_reaction(true, false, 0, GUARD_MAX_REASSERTS),
            GuardReaction::Keep
        );
        assert_eq!(
            guard_reaction(true, true, 0, GUARD_MAX_REASSERTS),
            GuardReaction::Keep
        );
    }

    #[test]
    fn guard_ends_when_the_main_window_is_shown_again() {
        // The user came back to this app: his intent changed,
        // and the guard ends whatever the other readings say —
        // shown outranks even a fresh-input reading.
        assert_eq!(
            guard_reaction(false, true, 10_000, 0),
            GuardReaction::EndShown
        );
        assert_eq!(guard_reaction(false, true, 0, 0), GuardReaction::EndShown);
        assert_eq!(
            guard_reaction(false, true, 10_000, GUARD_MAX_REASSERTS),
            GuardReaction::EndShown
        );
    }

    #[test]
    fn guard_yields_to_fresh_user_input() {
        // A switch within the fresh-input window of the last
        // input is the user taking the foreground himself; the
        // boundary itself counts as fresh. Fresh input also
        // outranks the cap: the user outranks the guard's
        // bookkeeping.
        assert_eq!(guard_reaction(false, false, 0, 0), GuardReaction::EndUser);
        assert_eq!(
            guard_reaction(false, false, GUARD_FRESH_INPUT_MS, 0),
            GuardReaction::EndUser
        );
        assert_eq!(
            guard_reaction(false, false, 0, GUARD_MAX_REASSERTS),
            GuardReaction::EndUser
        );
    }

    #[test]
    fn guard_reasserts_programmatic_theft_up_to_the_cap() {
        // No fresh input behind the switch: a programmatic
        // theft, re-asserted — from just past the fresh-input
        // boundary up to the last re-assert the cap allows.
        assert_eq!(
            guard_reaction(false, false, GUARD_FRESH_INPUT_MS + 1, 0),
            GuardReaction::Reassert
        );
        assert_eq!(
            guard_reaction(false, false, 10_000, GUARD_MAX_REASSERTS - 1),
            GuardReaction::Reassert
        );
        // A failed input read (u32::MAX) is "no recent input",
        // never a reason to yield.
        assert_eq!(
            guard_reaction(false, false, u32::MAX, 0),
            GuardReaction::Reassert
        );
        // The cap spent, the foreground still being taken: the
        // guard concedes to the taker instead of fighting on.
        assert_eq!(
            guard_reaction(false, false, 10_000, GUARD_MAX_REASSERTS),
            GuardReaction::EndCap
        );
        assert_eq!(
            guard_reaction(false, false, u32::MAX, GUARD_MAX_REASSERTS),
            GuardReaction::EndCap
        );
    }

    #[test]
    fn activation_fallback_runs_only_after_a_denial() {
        // The AttachThreadInput route exists for the denied direct
        // call (shell-delivered clicks give this process no
        // foreground right of its own); a landed direct call must
        // not trigger it.
        assert!(activation_fallback_needed(false));
        assert!(!activation_fallback_needed(true));
    }

    #[test]
    fn activation_outcome_combines_both_routes() {
        assert_eq!(
            activation_outcome(true, false),
            ActivationOutcome::Foreground
        );
        assert_eq!(
            activation_outcome(false, true),
            ActivationOutcome::Foreground
        );
        assert_eq!(
            activation_outcome(true, true),
            ActivationOutcome::Foreground
        );
        assert_eq!(activation_outcome(false, false), ActivationOutcome::Denied);
    }

    #[test]
    fn activation_codes_round_trip_and_none_reads_as_no_window() {
        for outcome in [
            ActivationOutcome::Foreground,
            ActivationOutcome::Denied,
            ActivationOutcome::NoWindow,
        ] {
            assert_eq!(activation_from_code(activation_code(outcome)), outcome);
        }
        // The channel's resting value and unknown codes both mean
        // "nothing is known to have landed".
        assert_eq!(
            activation_from_code(ACTIVATION_NONE),
            ActivationOutcome::NoWindow
        );
        assert_eq!(activation_from_code(99), ActivationOutcome::NoWindow);
    }

    #[test]
    fn in_frame_focus_is_a_last_resort_only() {
        // After a successful tray-side activation the in-frame
        // Focus is gated off, so it cannot race the result; when
        // the activation was denied or never attempted, the app
        // still tries it.
        assert!(!in_frame_focus_needed(ActivationOutcome::Foreground));
        assert!(in_frame_focus_needed(ActivationOutcome::Denied));
        assert!(in_frame_focus_needed(ActivationOutcome::NoWindow));
    }

    #[test]
    fn tray_event_reads_the_low_word() {
        // Version 4 layout: lParam = (icon id << 16) | event.
        let lparam = (1_isize << 16) | 0x0205; // WM_RBUTTONUP, icon id 1
        assert_eq!(tray_event(lparam), 0x0205);
        let balloon = (1_isize << 16) | 0x0405; // NIN_BALLOONUSERCLICK
        assert_eq!(tray_event(balloon), 0x0405);
        // No icon id packed in: the event alone survives too.
        assert_eq!(tray_event(0x0203), 0x0203); // WM_LBUTTONDBLCLK
    }

    #[test]
    fn tray_anchor_sign_extends_both_halves() {
        let packed = (300_usize << 16) | 120;
        assert_eq!(tray_anchor(packed), (120, 300));
        // Negative coordinates: a monitor left of or above the
        // primary one must come back negative, not as a huge value.
        let packed = (0xFF38_usize << 16) | 0xFFCE;
        assert_eq!(tray_anchor(packed), (-50, -200));
    }

    #[test]
    fn tray_menu_action_maps_picks() {
        assert_eq!(tray_menu_action(MENU_SHOW), Some(TrayMenuAction::Show));
        assert_eq!(tray_menu_action(MENU_EXIT), Some(TrayMenuAction::Exit));
        // 0 is a dismissed menu; anything else is not a command.
        assert_eq!(tray_menu_action(0), None);
        assert_eq!(tray_menu_action(99), None);
    }

    #[test]
    fn decode_accepts_the_legacy_layout() {
        // Legacy: lParam is the message itself and wParam is the
        // icon id (1). The id must not be read as an anchor (the
        // menu would open at (1, 0), the screen corner) and must
        // not be used as a filter.
        assert_eq!(
            decode_tray_callback(1, 0x0205), // WM_RBUTTONUP
            TrayIntent::ShowMenu(None)
        );
        assert_eq!(
            decode_tray_callback(1, 0x007B), // WM_CONTEXTMENU
            TrayIntent::ShowMenu(None)
        );
        assert_eq!(
            decode_tray_callback(1, 0x0203), // WM_LBUTTONDBLCLK
            TrayIntent::ShowWindow
        );
        assert_eq!(
            decode_tray_callback(1, 0x0400), // NIN_SELECT
            TrayIntent::ShowWindow
        );
        assert_eq!(
            decode_tray_callback(1, 0x0401), // NIN_KEYSELECT
            TrayIntent::ShowWindow
        );
        assert_eq!(
            decode_tray_callback(1, 0x0405), // NIN_BALLOONUSERCLICK
            TrayIntent::ShowWindow
        );
    }

    #[test]
    fn decode_accepts_the_v4_layout_with_coordinates_in_wparam() {
        // Version 4: lParam = (icon id << 16) | event and wParam
        // packs the anchor as two signed 16-bit halves. A decoder
        // (or filter) that expected wParam to be the icon id would
        // drop or misplace every one of these.
        let wparam = (300_usize << 16) | 120;
        assert_eq!(
            decode_tray_callback(wparam, (1_isize << 16) | 0x007B), // WM_CONTEXTMENU
            TrayIntent::ShowMenu(Some((120, 300)))
        );
        assert_eq!(
            decode_tray_callback(wparam, (1_isize << 16) | 0x0205), // WM_RBUTTONUP
            TrayIntent::ShowMenu(Some((120, 300)))
        );
        assert_eq!(
            decode_tray_callback(0, (1_isize << 16) | 0x0203), // WM_LBUTTONDBLCLK
            TrayIntent::ShowWindow
        );
        assert_eq!(
            decode_tray_callback(0, (1_isize << 16) | 0x0405), // NIN_BALLOONUSERCLICK
            TrayIntent::ShowWindow
        );
        // Negative anchor coordinates survive (multi-monitor).
        let wparam = (0xFF38_usize << 16) | 0xFFCE;
        assert_eq!(
            decode_tray_callback(wparam, (1_isize << 16) | 0x007B),
            TrayIntent::ShowMenu(Some((-50, -200)))
        );
    }

    #[test]
    fn decode_ignores_unrelated_events_in_both_layouts() {
        // Mouse move (hover) and balloon show/hide are shell noise,
        // a plain left click selects nothing, and 0 is no message.
        assert_eq!(decode_tray_callback(1, 0x0200), TrayIntent::Ignore); // WM_MOUSEMOVE, legacy
        assert_eq!(
            decode_tray_callback(0, (1_isize << 16) | 0x0200),
            TrayIntent::Ignore
        ); // WM_MOUSEMOVE, v4
        assert_eq!(decode_tray_callback(1, 0x0202), TrayIntent::Ignore); // WM_LBUTTONUP
        assert_eq!(decode_tray_callback(1, 0x0402), TrayIntent::Ignore); // NIN_BALLOONSHOW
        assert_eq!(decode_tray_callback(1, 0x0404), TrayIntent::Ignore); // NIN_BALLOONTIMEOUT
        assert_eq!(decode_tray_callback(0, 0), TrayIntent::Ignore);
    }
}