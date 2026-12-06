//! OS-independent tray decisions: callback decoding, menu and
//! activation outcomes, the exit-wake choice, and the hand-off
//! guard reaction. Pure functions over plain data; the Win32
//! layer in win.rs gathers the facts and carries out the results.

pub(crate) const MENU_SHOW: usize = 1;
pub(crate) const MENU_EXIT: usize = 2;

/// What a picked tray menu entry asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Used by the Windows window proc; tests cover it everywhere.
pub(crate) enum TrayMenuAction {
    Show,
    Exit,
}

/// Maps a TrackPopupMenu result to an action. 0 means the menu was
/// dismissed without a pick.
#[allow(dead_code)] // Used by the Windows window proc; tests cover it everywhere.
pub(crate) fn tray_menu_action(picked: usize) -> Option<TrayMenuAction> {
    match picked {
        MENU_SHOW => Some(TrayMenuAction::Show),
        MENU_EXIT => Some(TrayMenuAction::Exit),
        _ => None,
    }
}

/// The notification event of a tray callback, in the
/// NOTIFYICON_VERSION_4 layout this code pins with NIM_SETVERSION:
/// the event is the low word of lParam (the high word is the icon id).
#[allow(dead_code)] // Used by the Windows window proc; tests cover it everywhere.
pub(crate) fn tray_event(lparam: isize) -> u32 {
    (lparam as u32) & 0xFFFF
}

/// The anchor point of a tray callback, in the version 4 layout:
/// wParam packs the cursor position as two signed 16-bit halves
/// (GET_X_LPARAM / GET_Y_LPARAM).
#[allow(dead_code)] // Used by the Windows window proc; tests cover it everywhere.
pub(crate) fn tray_anchor(wparam: usize) -> (i32, i32) {
    let x = (wparam & 0xFFFF) as u16 as i16 as i32;
    let y = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

// Tray callback event values. The mouse messages are the plain
// Windows constants; the NIN_* values are WM_USER (0x0400) based.
const WM_CONTEXTMENU: u32 = 0x007B;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONUP: u32 = 0x0205;
const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

/// What a tray callback asks the app to do, decoded from either of
/// the two callback layouts the shell can use (see
/// decode_tray_callback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Used by the Windows window proc; tests cover it everywhere.
pub(crate) enum TrayIntent {
    /// Raise the main window.
    ShowWindow,
    /// Open the context menu. The anchor is the callback's cursor
    /// position when the layout carries one; None means the layout
    /// carried no position (the legacy layout) and the caller must
    /// ask the OS for the current cursor position at menu time.
    ShowMenu(Option<(i32, i32)>),
    /// Not an event this app acts on.
    Ignore,
}

/// Decodes one tray callback into an intent, accepting BOTH layouts:
///
/// - Version 4 (pinned with NIM_SETVERSION): the event is the low
///   word of lParam, the icon id is the high word, and wParam packs
///   the anchor coordinates.
/// - Legacy (behavior version unset): lParam IS the mouse message
///   and wParam is the icon id, so the callback carries no anchor.
///
/// The layouts are told apart by the high word of lParam: version 4
/// packs the icon id there (this app's id is 1, never 0), while every
/// legacy message value fits in the low word alone. When the high
/// word is 0 the event value reads the same under both layouts, so
/// the event decode is unambiguous; only the anchor differs, and the
/// legacy reading (no anchor) is the safe one.
///
/// wParam is NEVER compared against the icon id: under version 4 it
/// holds coordinates, so such a filter would silently drop every
/// real callback.
#[allow(dead_code)] // Used by the Windows window proc; tests cover it everywhere.
pub(crate) fn decode_tray_callback(wparam: usize, lparam: isize) -> TrayIntent {
    let packed = lparam as u32;
    let (event, anchor) = if packed >> 16 != 0 {
        (tray_event(lparam), Some(tray_anchor(wparam)))
    } else {
        (packed, None)
    };
    match event {
        WM_CONTEXTMENU | WM_RBUTTONUP => TrayIntent::ShowMenu(anchor),
        WM_LBUTTONDBLCLK | NIN_SELECT | NIN_KEYSELECT | NIN_BALLOONUSERCLICK => {
            TrayIntent::ShowWindow
        }
        _ => TrayIntent::Ignore,
    }
}

/// How the tray thread's attempt to bring the main window to the
/// foreground ended, reported to the app through
/// TrayChannel::show_activation so the app knows whether its own
/// in-frame Focus is still needed as a last resort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Produced on Windows; read by the app poll; tests cover it everywhere.
pub(crate) enum ActivationOutcome {
    /// The main window is the foreground window.
    Foreground,
    /// Both activation routes were denied: the window is visible
    /// but the foreground stayed elsewhere.
    Denied,
    /// Nothing was attempted (no main window handle was known), or
    /// no show has happened yet.
    NoWindow,
}

/// TrayChannel::show_activation value when no outcome is stored.
pub(crate) const ACTIVATION_NONE: usize = 0;
const ACTIVATION_FOREGROUND: usize = 1;
const ACTIVATION_DENIED: usize = 2;
const ACTIVATION_NO_WINDOW: usize = 3;

/// The channel code for an activation outcome.
#[allow(dead_code)] // Used by the Windows tray thread; tests cover it everywhere.
pub(crate) fn activation_code(outcome: ActivationOutcome) -> usize {
    match outcome {
        ActivationOutcome::Foreground => ACTIVATION_FOREGROUND,
        ActivationOutcome::Denied => ACTIVATION_DENIED,
        ActivationOutcome::NoWindow => ACTIVATION_NO_WINDOW,
    }
}

/// The activation outcome a channel code stands for. ACTIVATION_NONE
/// and unknown values read as NoWindow: nothing is known to have
/// landed, so the app treats its in-frame Focus as still needed.
#[allow(dead_code)] // Used by the app poll; tests cover it everywhere.
pub(crate) fn activation_from_code(code: usize) -> ActivationOutcome {
    match code {
        ACTIVATION_FOREGROUND => ActivationOutcome::Foreground,
        ACTIVATION_DENIED => ActivationOutcome::Denied,
        _ => ActivationOutcome::NoWindow,
    }
}

/// Whether the AttachThreadInput fallback should run after the
/// direct SetForegroundWindow attempt: exactly when the direct
/// attempt did not leave the main window in the foreground. A
/// denial is the case that route exists for — the click that
/// caused the show was delivered to the shell, not to this
/// process, so the process may hold no foreground right of its
/// own, while the current foreground thread's input queue can be
/// borrowed for one more attempt.
#[allow(dead_code)] // Used by the Windows activation; tests cover it everywhere.
pub(crate) fn activation_fallback_needed(direct_ok: bool) -> bool {
    !direct_ok
}

/// The outcome of the two activation routes combined: either one
/// landing the foreground is a success.
#[allow(dead_code)] // Used by the Windows activation; tests cover it everywhere.
pub(crate) fn activation_outcome(direct_ok: bool, attached_ok: bool) -> ActivationOutcome {
    if direct_ok || attached_ok {
        ActivationOutcome::Foreground
    } else {
        ActivationOutcome::Denied
    }
}

/// Whether update() should still issue its in-frame Focus for a
/// tray Show: only as a last resort, when the tray thread did not
/// already foreground the window. The in-frame command is issued
/// by the UI thread in a later frame, when the click's foreground
/// right is gone, and after a successful tray-side activation it
/// could only race the result (winit re-checks the foreground and
/// applies its own force-active path), so it is gated off then.
#[allow(dead_code)] // Used by the app poll; tests cover it everywhere.
pub(crate) fn in_frame_focus_needed(outcome: ActivationOutcome) -> bool {
    outcome != ActivationOutcome::Foreground
}

/// How long the tray thread guards a completed hand-off. A
/// foreground theft can land seconds after the hide; three
/// seconds covers the observed cases without holding the
/// foreground hostage for long.
#[allow(dead_code)] // Used by the Windows guard; tests cover it everywhere.
pub(crate) const GUARD_WINDOW_MS: u32 = 3_000;

/// A foreground switch this soon after the last user input is
/// read as the user's own doing: his click or keypress caused
/// the switch, and the guard must not fight him for the
/// foreground he just took.
#[allow(dead_code)] // Used by the Windows guard; tests cover it everywhere.
pub(crate) const GUARD_FRESH_INPUT_MS: u32 = 150;

/// How many times the guard re-asserts the hand-off target
/// before it concedes. Each re-assert is a real foreground
/// change the user can see; five is enough to outlast a thief
/// that fires once or twice, and few enough that a genuinely
/// competing app is not fought forever.
#[allow(dead_code)] // Used by the Windows guard; tests cover it everywhere.
pub(crate) const GUARD_MAX_REASSERTS: u32 = 5;

/// How long the tray thread waits, after the no-flash exit
/// wake, for the app to latch the exit (the channel's
/// exit_latched flag) before falling back to the plain show
/// wake. The latch is one frame after the wake lands, so a
/// second is generous; the bound exists so a wake that somehow
/// produced no pass degrades to the historical delivery
/// instead of leaving the app hidden forever. The wait holds
/// no lock — it polls an atomic and sleeps — so it can never
/// starve the app thread.
#[allow(dead_code)] // Used by the Windows exit wake; tests cover it everywhere.
pub(crate) const EXIT_LATCH_WAIT_MS: u32 = 1_000;

/// Which wake a tray Exit uses, decided from the main window's
/// state at the moment of the pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Produced by exit_wake on Windows; tests cover it everywhere.
pub(crate) enum ExitWake {
    /// The window is up (or its handle is not known yet): the
    /// historical wake — a posted WM_CLOSE and a plain show —
    /// and the standard OS exit behavior. No exit hand-off:
    /// with the window visible, its destruction is an ordinary
    /// close the user is looking at.
    Plain,
    /// The window is hidden into the tray: the exit runs the
    /// exit hand-off and the no-flash wake (see
    /// exit_from_hidden), so the foreground lands on the window
    /// the user came from and the window never appears.
    HiddenExit,
}

/// The exit wake decision, as a pure function of the two facts
/// the tray thread reads at the pick: whether the main window's
/// handle has been published, and whether the window is
/// currently visible. Only a known, hidden window takes the
/// hand-off path; an unknown handle falls back to the plain
/// wake, whose own unknown-handle branch is the repaint
/// request.
#[allow(dead_code)] // Called from request_exit on Windows; tests cover it everywhere.
pub(crate) fn exit_wake(main_known: bool, main_visible: bool) -> ExitWake {
    if main_known && !main_visible {
        ExitWake::HiddenExit
    } else {
        ExitWake::Plain
    }
}

/// What the post-hand-off guard does with one foreground
/// switch (see guard_reaction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Produced by guard_reaction on Windows; tests cover it everywhere.
pub(crate) enum GuardReaction {
    /// The target holds the foreground: keep guarding.
    Keep,
    /// A programmatic switch took the foreground: re-assert
    /// the target.
    Reassert,
    /// The user took the foreground himself: end the guard
    /// and leave his choice alone.
    EndUser,
    /// The main window is back: the user's intent changed, end
    /// the guard.
    EndShown,
    /// The re-assert cap is spent and the foreground is still
    /// being taken: end the guard, conceding to the taker.
    EndCap,
}

/// The guard's one reaction rule, applied to every foreground
/// switch seen while a hand-off is guarded (hook events and
/// the guard timer's polls alike — one code path). The inputs
/// are the facts of the switch: whether the new foreground is
/// the hand-off target, whether the main window is shown again
/// (as the new foreground, or visible at all), how long before
/// the switch the last user input was, and how many re-asserts
/// the guard has already spent. The order is the priority: the
/// target holding is always fine; the main window coming back
/// outranks the input reading (coming back to this app is the
/// user's intent whatever the gap says); fresh input outranks
/// the cap (the user outranks the guard's bookkeeping); and a
/// switch with no fresh input behind it is a programmatic
/// theft, re-asserted until the cap is spent.
#[allow(dead_code)] // Used by the Windows guard; tests cover it everywhere.
pub(crate) fn guard_reaction(
    is_target: bool,
    main_shown: bool,
    input_delta_ms: u32,
    reasserts: u32,
) -> GuardReaction {
    if is_target {
        return GuardReaction::Keep;
    }
    if main_shown {
        return GuardReaction::EndShown;
    }
    if input_delta_ms <= GUARD_FRESH_INPUT_MS {
        return GuardReaction::EndUser;
    }
    if reasserts >= GUARD_MAX_REASSERTS {
        return GuardReaction::EndCap;
    }
    GuardReaction::Reassert
}

/// Whether a hide may record a focus hand-off at all: the
/// window being hidden must be the one holding the foreground.
/// A close can also reach a background window — the taskbar
/// thumbnail's close button is the common case — and hiding a
/// window that is not the foreground moves nothing on screen,
/// so raising the remembered window would tear the foreground
/// away from the window the user is actually working in. The
/// inputs are the current foreground window normalized to its
/// root owner, and the main window's handle (0 while
/// unpublished, which never holds the foreground for this
/// purpose).
#[allow(dead_code)] // Used by the Windows hide handler; tests cover it everywhere.
pub(crate) fn we_hold_foreground(foreground_root: usize, main_hwnd: usize) -> bool {
    main_hwnd != 0 && foreground_root == main_hwnd
}

#[cfg(test)]
mod tests {
    use super::{
        activation_code, activation_fallback_needed, activation_from_code, activation_outcome,
        decode_tray_callback, exit_wake, guard_reaction, in_frame_focus_needed, tray_anchor,
        tray_event, tray_menu_action, we_hold_foreground, ActivationOutcome, ExitWake,
        GuardReaction, TrayIntent, TrayMenuAction, ACTIVATION_NONE, GUARD_FRESH_INPUT_MS,
        GUARD_MAX_REASSERTS, MENU_EXIT, MENU_SHOW,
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
