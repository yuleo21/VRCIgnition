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

/// How long the tray thread guards a completed hand-off. The
/// theft this guards against landed after the old ~200 ms
/// settle watch had ended, seconds after the hide; three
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
/// no lock — it polls an atomic and sleeps — because a wait
/// that starves the other thread is how the fix36 design
/// deadlocked (see the module comment).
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
