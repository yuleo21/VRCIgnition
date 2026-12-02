//! Notification-area (tray) icon, hand-rolled on windows-sys.
//!
//! A dedicated thread owns a hidden top-level window (never shown) and
//! blocks in GetMessageW. It never polls. A top-level window is used
//! instead of a message-only window so the window can become the
//! foreground window, which the tray menu needs for reliable dismissal.
//!
//! Show/Exit are NOT sent to the app as egui viewport commands. A
//! command queued into the context from this thread is only drained
//! when a frame runs, and a window hidden into the tray gets no
//! frames: every pass trigger eframe has for an idle app ends in
//! winit's request_redraw on the hidden window, which produces no
//! paint and no pass. On the owner's machine the menu decoded fine
//! yet neither Show nor Exit ever landed, while the in-window Quit
//! button (issued inside a running frame) worked — the commands sat
//! in the queue, undrained. So this thread only sets flags in the
//! shared TrayChannel and wakes the window with plain Win32: for
//! Show, ShowWindow on the main window (the unhide itself, no frame
//! needed); for Exit, a posted WM_CLOSE — the same message the title
//! bar's close button sends — plus a show as the wake, because a
//! visible window paints and runs frames again (when the window is
//! hidden, that show is an off-screen, no-activate one issued
//! asynchronously — see exit_from_hidden and the exit hand-off
//! paragraph below). The app polls the
//! flags at the top of update() and acts on them itself, in a
//! running frame, and its close handler consults the exit latch the
//! poll sets, so a tray Exit is not mistaken for a window close
//! (which would hide the window again instead of exiting).
//!
//! Showing also has to foreground the window, and that part cannot
//! wait for a frame either. On the owner's machine the fix30 build
//! showed the window but the foreground landed on a window that had
//! been active two activations earlier: a bare ShowWindow never
//! activates a window for a background process, the one
//! SetForegroundWindow the wake attempted was unchecked, and the
//! app's in-frame Focus — issued by the UI thread in a later frame,
//! after the click's foreground right was gone — could not repair
//! it. So the tray thread now activates the main window itself,
//! synchronously, at the moment of the user's pick or click, while
//! the input-derived right exists: ShowWindow, BringWindowToTop,
//! SetForegroundWindow, and when the direct call is denied, the
//! documented AttachThreadInput fallback that borrows the current
//! foreground thread's input queue for one more attempt. The
//! outcome is reported through the channel; the app's poll then
//! only syncs its hidden state and re-issues the in-frame Focus
//! solely when the tray thread reports the activation did not
//! land, so the two actors never fight over the foreground. Every
//! call's result is logged, so a machine where the focus still
//! lands elsewhere hands back which route ran and what it
//! returned.
//!
//! Hiding into the tray has the mirror-image problem: when the
//! foreground window is hidden and the app names no successor,
//! the OS falls back through the z-order, which on the owner's
//! machine landed on the window that had been active two
//! activations earlier instead of the one he was using right
//! before VRC Ignition. fix32 remembered the last foreign
//! foreground window by polling GetForegroundWindow (every frame
//! in update(), and at tray callbacks) and activated it from the
//! close handler, before the queued Visible(false) drained; the
//! real-machine log then showed a mechanically perfect hand-off
//! (SetForegroundWindow true, read-back matching) still landing
//! on the wrong window. An external review (Gemini) named the
//! two stacked causes, and the design now follows it. The
//! polling memory is stale by construction: an on-demand app
//! runs no frames while it sits in the background, so switches
//! that happen then are never observed, and the memory can hold
//! a window from several activations ago. And an activation
//! issued before the hide is undone when the window actually
//! hides and the OS runs its own foreground re-selection. So
//! the memory now comes from a WinEvent hook: this thread,
//! which already pumps messages for its hidden window, installs
//! an out-of-context EVENT_SYSTEM_FOREGROUND hook whose callback
//! only records the new foreign foreground window into a short
//! history in the channel (the hook is the single writer, so no
//! frame-time observation can overwrite a fresher event with a
//! stale one). And the activation moved after the hide: at the
//! hide decision the app only snapshots the history as a
//! pending hand-off and posts this thread a message; the tray
//! thread waits until the main window is actually hidden, then
//! activates the snapshot's newest live entry with the same
//! two-route routine as a Show, and guards the landing from
//! its message loop (the guard is described at the end of this
//! comment). Every step is logged like the rest of the tray
//! chain.
//!
//! The first real-machine run of that design still landed
//! wrong, and a second external review (two reviewers, agreeing)
//! named why: the history itself was polluted and the target
//! was read at the wrong moment. Clicking the tray icon
//! momentarily foregrounds a shell window (the taskbar, the
//! notification overflow), and the hook — which excluded only
//! our own two handles — recorded it as the newest foreign
//! window; the hand-off then succeeded, mechanically, to the
//! taskbar. And even a clean history is read at hide time, when
//! it names whatever happens to be newest then, not the window
//! the user came from. So the history now only admits windows
//! that pass the Alt-Tab eligibility test (see judge_foreground:
//! not our process, visible, not cloaked, no owner, not a bare
//! tool window, and not a denylisted shell class), normalized
//! to their root owner window; and the target is pinned at
//! activation: when the hook sees OUR main window become the
//! foreground, it copies the history's head — the window the
//! user came from — into a pinned target that the hide uses
//! first, falling back to the live history, and that is cleared
//! once a hand-off has consumed it. A startup capture in main()
//! seeds the history with the window the user was on before
//! this process created its own, so the first hide after a
//! launch has a candidate too. Recorded and rejected foreground
//! events are logged with the window's title, class and owning
//! process only while the config's hidden log_foreground_events
//! switch is on (default off: those lines name other apps'
//! windows, and the hand-off hunt they served is closed); a
//! hide decision also logs the top of the z-order below the
//! main window, as a cross-check only.
//!
//! The hand-off then landed — the log proved it, read-back and
//! all — and was stolen anyway: seconds later, with no user
//! input at all, another app (a browser in one run, a chat
//! client in another) was the foreground. The old settle watch
//! had ended by then; whether the thief is the OS re-selection
//! landing late or the app activating itself, it strikes after
//! the hand-off completes. So the settle watch is now the first
//! phase of a guard that runs for up to three seconds after the
//! hand-off: the tray thread watches every foreground switch
//! (the same WinEvent hook, plus a 100 ms timer that enforces
//! the deadline, catches anything the hook missed, and notices
//! the main window coming back) and runs each one through one
//! reaction rule. A switch to the target is fine; the main
//! window coming back ends the guard; a switch within ~150 ms
//! of the last user input is the user taking the foreground
//! himself, and the guard yields; anything else is a
//! programmatic theft, and the target is re-asserted through
//! the same two-route routine, at most five times. Every event
//! is logged with its time since the hand-off, the window's
//! identity, and the gap since the last input
//! (GetLastInputInfo), and the guard's end line names the
//! outcome — so the next failing machine, if any, says who
//! took the foreground, when, and whether input was involved.
//!
//! The hide was only half of the owner's flow, though: he
//! closes into the tray and later picks Exit, and the exit
//! itself undid the landing. When the process ends, its
//! window — shown again by the exit wake, and the foreground
//! — is destroyed, and Windows re-selects the foreground by
//! its own rules; the fix35 log proved the hide hand-off held
//! (the guard saw no theft; the only switch was the owner's
//! own tray click) and the foreground still ended on the
//! window from two activations ago once the app was gone.
//!
//! The first exit hand-off design (fix36) never ran at all,
//! and the log proved why: in every Exit session, the wake's
//! own log line — written after its ShowWindow returns — is
//! missing, while every app-side line is present and the
//! window's flash was seen. The tray thread was still inside
//! wake_main_window's cross-thread ShowWindow, in the tray
//! callback's dispatch, when the process died: a cross-thread
//! show's synchronous exchange needs the owning thread to keep
//! processing window messages, and the owning thread was
//! parked in on_exit's confirmation wait — a sleep poll that
//! processes none — waiting (bounded) for the tray thread to
//! confirm a hand-off whose request message sat undispatched
//! in this thread's queue. A circular wait, broken only by
//! the wait's bound, after the exit was already committed.
//! Two rules follow: this thread makes no synchronous window
//! call into the main window on the exit path, and the exit
//! sequence contains no app-to-tray round trip the app waits
//! on. So a tray Exit picked while the window is hidden now
//! runs entirely here, in the menu pick's own dispatch (see
//! exit_from_hidden): this thread ends any running guard,
//! snapshots the same candidates the hide hand-off uses (pin
//! first, then history) straight from the channel, activates
//! the first live, still-eligible entry with the same
//! two-route routine — while the menu interaction's foreground
//! right is fresh and before the main window is shown at all —
//! and only then wakes the app, in a form that can neither
//! block this thread, nor activate the window, nor present it
//! to the user: the window is moved off-screen and shown with
//! ShowWindowAsync and SW_SHOWNOACTIVATE, so it becomes
//! visible to the window manager (which is all the pass chain
//! needs — a pass runs only on RedrawRequested, and an
//! invisible window gets no WM_PAINT for request_redraw to
//! deliver) while staying outside every monitor and out of
//! the foreground. The app confirms by latching a channel
//! flag in its exit poll, which this thread polls without
//! holding any lock; if the latch never comes, the wake falls
//! back to the plain show, restored to the window's real
//! position, so delivery is never worse than before. Because
//! the exit wake never takes the foreground, the activation
//! stands: the window is destroyed while it is not the
//! foreground — the one case in which the OS runs no
//! re-selection. An exit with the window visible (the Quit
//! button, or Exit picked while the window is up) is out of
//! scope and keeps the standard OS behavior.
//!
//! The icon's behavior version is pinned to NOTIFYICON_VERSION_4 with
//! NIM_SETVERSION right after registration. Even so, callbacks are
//! decoded by a helper that accepts BOTH the version 4 layout (event
//! in the low word of lParam, anchor coordinates in wParam) and the
//! legacy layout (lParam is the mouse message itself, wParam is the
//! icon id): on a machine where the pin does not take effect, a
//! version-4-only decoder would silently drop or misplace every
//! callback, and two static audits cannot tell the layouts apart
//! from here. Registration results and the first occurrence of each
//! distinct callback are logged (app log + tray-debug.txt next to
//! the exe) so a misbehaving machine hands back evidence.

use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::Arc;
#[cfg(windows)]
use std::thread::JoinHandle;

/// The one channel between the app and the tray thread, created once
/// by the app and shared with every tray spawn, so a settings toggle
/// that restarts the tray can never split it. The tray thread sets
/// the request flags; the app polls them at the top of update() and
/// acts itself. `main_hwnd` goes the other way: the app publishes
/// its main window handle (as usize, 0 = not known yet) so the tray
/// thread can wake and show that window with plain Win32 calls.
/// `show_activation` also goes from the tray thread to the app: the
/// tray thread unhides and foregrounds the window itself (see
/// activate_main_window) and stores the outcome code here (see
/// activation_code) before setting `show_requested`, so the app's
/// poll knows whether its in-frame Focus is still needed.
/// `tray_hwnd` is published by the tray thread (its hidden window,
/// 0 = no tray yet). `foreground_history` is the short history of
/// recent foreign foreground windows (newest first), written only
/// by the tray thread's EVENT_SYSTEM_FOREGROUND hook callback and
/// read by the app when it snapshots a pending hand-off at a hide
/// decision. Only windows that pass the eligibility test in
/// judge_foreground are recorded. `pinned_target` is the window
/// the user came from, pinned by the same callback at the moment
/// the main window itself becomes the foreground (the history's
/// head at that instant); a hide prefers it over the live
/// history, and a completed hand-off clears it. `pending_handoff`
/// is the hide snapshot: the app stores the pin and the history
/// and posts the tray window a message; the tray thread takes it
/// and activates its first live, still-eligible entry once the
/// main window is actually hidden (see perform_handoff). None =
/// no hand-off pending. `log_foreground_events` is the app's
/// copy of the config's hidden diagnostic switch of the same
/// name: while it is off (the default), the hook records the
/// history silently — the per-event lines that name foreign
/// windows (recorded, rejected, pin) are diagnostics for a
/// hand-off hunt and stay out of the log; while it is on, the
/// hook logs them as it did while the hand-off was being built.
/// `exit_latched` goes the other way for a
/// tray Exit out of the hidden state: the tray thread activates
/// the hand-off target and wakes the app itself (see
/// exit_from_hidden), and the app sets this flag in the frame
/// that latches the exit, so the tray thread can verify the
/// no-flash wake landed — polling the flag while holding no
/// lock, and falling back to the plain show wake if it never
/// comes. Nothing waits on it in the app: the fix36 design had
/// on_exit wait for a tray-thread confirmation and deadlocked
/// against the tray thread's own wake (see the module comment).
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
    // Written only by the tray thread's hook callback on Windows;
    // the history type itself is platform-independent.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub foreground_history: std::sync::Mutex<ForegroundHistory>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub pinned_target: std::sync::Mutex<Option<usize>>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub pending_handoff: std::sync::Mutex<Option<PendingHandoff>>,
    // Set once by the app from the config at startup; read by
    // the tray thread's hook callback on Windows.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub log_foreground_events: AtomicBool,
}

impl TrayChannel {
    pub fn new() -> Self {
        Self {
            show_requested: AtomicBool::new(false),
            exit_requested: AtomicBool::new(false),
            show_activation: AtomicUsize::new(ACTIVATION_NONE),
            main_hwnd: AtomicUsize::new(0),
            tray_hwnd: AtomicUsize::new(0),
            foreground_history: std::sync::Mutex::new(ForegroundHistory::new()),
            pinned_target: std::sync::Mutex::new(None),
            pending_handoff: std::sync::Mutex::new(None),
            exit_latched: AtomicBool::new(false),
            log_foreground_events: AtomicBool::new(false),
        }
    }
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
pub(crate) struct PendingHandoff {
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
        _channel: Arc<TrayChannel>,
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
#[allow(dead_code)] // Only the Windows callback logger reads it.
const WM_MOUSEMOVE: u32 = 0x0200;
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

/// Whether a foreground window handle is a window that is not one
/// of ours: not null, not the main window, not the hidden tray
/// window. A handle that equals an unknown one of ours (still 0)
/// cannot be told apart from a real foreign window, but 0 itself
/// is never a window, so the null check is the one that matters.
/// The history's admission test is judge_foreground (the process
/// id is the own-window rule there); this remains for the startup
/// seed's quick check and its test.
#[allow(dead_code)] // Used by the foreground tracking; tests cover it everywhere.
pub(crate) fn is_foreign_foreground(fg: usize, main_hwnd: usize, tray_hwnd: usize) -> bool {
    fg != 0 && fg != main_hwnd && fg != tray_hwnd
}

/// The facts the history's admission test judges, gathered from
/// one foreground window (already normalized to its root owner
/// window) by the thin Win32 layer. Kept as plain data so the
/// decision itself is a pure function with a test table.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // Gathered on Windows; tests cover it everywhere.
pub(crate) struct ForegroundFacts {
    /// The window's owning process is this process. Any window
    /// of ours — main, tray, or a helper — is never a hand-off
    /// target, whatever its other facts say.
    pub pid_is_ours: bool,
    /// The window class name, exactly as GetClassNameW reports it.
    pub class_name: String,
    /// IsWindowVisible.
    pub visible: bool,
    /// DWMWA_CLOAKED is nonzero (another virtual desktop, or
    /// suspended by the shell): the window is not really here.
    pub cloaked: bool,
    /// GetWindow(GW_OWNER) is non-null: a dialog or popup owned
    /// by another window, not the window itself.
    pub has_owner: bool,
    /// The extended window style (GWL_EXSTYLE), judged for the
    /// tool-window bits by the pure function.
    pub ex_style: u32,
}

/// WS_EX_TOOLWINDOW: a floating tool palette, not a task window.
#[allow(dead_code)] // Read by judge_foreground; tests cover it everywhere.
pub(crate) const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
/// WS_EX_APPWINDOW: the window forces itself onto the taskbar —
/// a tool window carrying it is a real task window after all.
#[allow(dead_code)] // Read by judge_foreground; tests cover it everywhere.
pub(crate) const WS_EX_APPWINDOW: u32 = 0x0004_0000;

/// Why a foreground window was not admitted to the history (or,
/// at hand-off time, no longer counts). The string form is what
/// the diagnostics log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Produced on Windows; tests cover it everywhere.
pub(crate) enum ForegroundReject {
    OurProcess,
    DenylistedClass,
    NotVisible,
    Cloaked,
    HasOwner,
    ToolwindowWithoutAppWindow,
}

impl ForegroundReject {
    #[allow(dead_code)] // Used by the Windows diagnostics; tests cover it everywhere.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            ForegroundReject::OurProcess => "our-process",
            ForegroundReject::DenylistedClass => "denylisted-class",
            ForegroundReject::NotVisible => "not-visible",
            ForegroundReject::Cloaked => "cloaked",
            ForegroundReject::HasOwner => "has-owner",
            ForegroundReject::ToolwindowWithoutAppWindow => "toolwindow-without-appwindow",
        }
    }
}

/// Shell and system window classes that are never a window the
/// user was working in, kept as insurance behind the structural
/// checks: clicking the tray icon momentarily foregrounds the
/// taskbar or the notification overflow, and the Alt-Tab switcher
/// itself flashes through the foreground — the fix33 history
/// recorded exactly those, and the hand-off then succeeded to
/// the taskbar. Exact matches only.
#[allow(dead_code)] // Read by judge_foreground; tests cover it everywhere.
pub(crate) const FOREGROUND_CLASS_DENYLIST: &[&str] = &[
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "Progman",
    "WorkerW",
    "MultitaskingViewFrame",
    "XamlExplorerHostIslandWindow",
    "ForegroundStaging",
    "Windows.UI.Core.CoreWindow",
    "IME",
    "MSCTFIME UI",
];

/// The history's admission test: the Alt-Tab eligibility
/// criteria, so the history holds only windows the user could
/// have been working in. The checks run in the reviewers' order:
/// our own process first, then the class denylist (it names the
/// failure the log otherwise cannot explain), then visible, not
/// cloaked, no owner, and not a bare tool window. An empty title
/// is deliberately NOT a rejection (a window between titles is
/// still a work window), and neither is an owner by itself in
/// the gathering — the gathering normalizes to the root owner
/// window first, so an owned dialog arrives here as its owner.
#[allow(dead_code)] // Used by the Windows hook callback; tests cover it everywhere.
pub(crate) fn judge_foreground(facts: &ForegroundFacts) -> Result<(), ForegroundReject> {
    if facts.pid_is_ours {
        return Err(ForegroundReject::OurProcess);
    }
    if FOREGROUND_CLASS_DENYLIST.contains(&facts.class_name.as_str()) {
        return Err(ForegroundReject::DenylistedClass);
    }
    if !facts.visible {
        return Err(ForegroundReject::NotVisible);
    }
    if facts.cloaked {
        return Err(ForegroundReject::Cloaked);
    }
    if facts.has_owner {
        return Err(ForegroundReject::HasOwner);
    }
    if facts.ex_style & WS_EX_TOOLWINDOW != 0 && facts.ex_style & WS_EX_APPWINDOW == 0 {
        return Err(ForegroundReject::ToolwindowWithoutAppWindow);
    }
    Ok(())
}

/// How many recent foreign foreground windows the history
/// keeps. A hand-off only ever needs the newest live one; the
/// few behind it are the fallback for entries that closed in the
/// meantime.
#[allow(dead_code)] // Written by the Windows hook callback; tests cover it everywhere.
pub(crate) const FOREGROUND_HISTORY_CAP: usize = 4;

/// A short history of recent foreign foreground windows, newest
/// first. Written only by the tray thread's EVENT_SYSTEM_FOREGROUND
/// hook callback (through the channel's mutex), so the order is
/// the order the OS reported the switches in — never the order a
/// frame happened to observe them.
#[derive(Debug, Default)]
#[allow(dead_code)] // Written by the Windows hook callback; tests cover it everywhere.
pub(crate) struct ForegroundHistory {
    entries: Vec<usize>,
}

#[allow(dead_code)] // Written by the Windows hook callback; tests cover it everywhere.
impl ForegroundHistory {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Records a foreground window as the most recent one. A
    /// window already in the history moves to the front instead
    /// of appearing twice; the oldest entries fall off the cap.
    /// Null is never a window and is never recorded (the hook
    /// callback filters with is_foreign_foreground first, so this
    /// is a second line of defense).
    pub fn record(&mut self, hwnd: usize) {
        if hwnd == 0 {
            return;
        }
        self.entries.retain(|&entry| entry != hwnd);
        self.entries.insert(0, hwnd);
        self.entries.truncate(FOREGROUND_HISTORY_CAP);
    }

    /// The remembered windows, newest first.
    pub fn entries(&self) -> &[usize] {
        &self.entries
    }

    /// A copy of the history, for the pending hand-off snapshot:
    /// the hand-off must work from the history as it stood at the
    /// hide decision, because the hide itself fires a foreground
    /// event (to whatever window the OS picks) that would
    /// otherwise become the newest entry and name the wrong
    /// target.
    pub fn snapshot(&self) -> Vec<usize> {
        self.entries.clone()
    }
}

/// The hand-off's candidate windows, in the order they are
/// tried: the pinned target first (the window the user came
/// from when the main window last became the foreground), then
/// the history, newest first. Duplicates (the pin is usually
/// also the history's head) and null appear once / not at all.
#[allow(dead_code)] // Used by the Windows hand-off; tests cover it everywhere.
pub(crate) fn handoff_candidates(pinned: Option<usize>, history: &[usize]) -> Vec<usize> {
    let mut candidates: Vec<usize> = Vec::new();
    if let Some(pin) = pinned {
        if pin != 0 {
            candidates.push(pin);
        }
    }
    for &hwnd in history {
        if hwnd != 0 && !candidates.contains(&hwnd) {
            candidates.push(hwnd);
        }
    }
    candidates
}

/// The window a hand-off activates: the first candidate (see
/// handoff_candidates) that still counts as a target. The
/// caller validates each candidate — IsWindow plus a fresh
/// eligibility judgment — and passes the check in as the
/// predicate, so a pinned window that closed (or became
/// ineligible) since the pin falls back to the history, and
/// nothing valid means no hand-off and the OS keeps its
/// default.
#[allow(dead_code)] // Used by the Windows hand-off; tests cover it everywhere.
pub(crate) fn select_handoff_target(
    pinned: Option<usize>,
    history: &[usize],
    is_valid: impl Fn(usize) -> bool,
) -> Option<usize> {
    handoff_candidates(pinned, history)
        .into_iter()
        .find(|&hwnd| is_valid(hwnd))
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
/// hidden (see perform_handoff), because
/// an activation issued before the hide is overwritten when the
/// hide lands and the OS runs its own foreground re-selection —
/// the fix32 design did it here and the real-machine log showed
/// a perfect-looking hand-off landing on the wrong window. The
/// snapshot (not the live values) is what the tray thread works
/// from: the hide itself fires a foreground event, to whatever
/// window the OS picks, and that event must not become the
/// target. The top of the z-order below the main window is
/// logged alongside, as a cross-check only: whether the OS
/// default (which follows the z-order) or the history names the
/// window the user expects is exactly what a failing machine
/// has to tell us; the hand-off itself does not use it.
/// Whether a hide may record a focus hand-off at all: the
/// window being hidden must be the one holding the foreground.
/// A close can also reach a background window — the taskbar
/// thumbnail's close button is the common case — and hiding a
/// window that is not the foreground moves nothing on screen,
/// so raising the remembered window would tear the foreground
/// away from the window the user is actually working in. The
/// fix32 hand-off had this precondition (and logged the skip);
/// the hook-based rebuild dropped it, and the revision 34
/// review put it back. The inputs are the current foreground
/// window normalized to its root owner, and the main window's
/// handle (0 while unpublished, which never holds the
/// foreground for this purpose).
#[allow(dead_code)] // Used by the Windows hide handler; tests cover it everywhere.
pub(crate) fn we_hold_foreground(foreground_root: usize, main_hwnd: usize) -> bool {
    main_hwnd != 0 && foreground_root == main_hwnd
}

#[cfg(windows)]
pub(crate) fn request_foreground_handoff(
    channel: &TrayChannel,
    logger: &crate::logger::Logger,
) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW};

    // Only a window that holds the foreground hands it back.
    // A background close (the taskbar thumbnail's ×, while the
    // user works in another window) hides a window whose loss
    // moves nothing; recording a hand-off here would raise the
    // remembered window over the one in use.
    let main = channel.main_hwnd.load(std::sync::atomic::Ordering::SeqCst);
    let foreground_root = root_owner(unsafe { GetForegroundWindow() } as usize);
    if !we_hold_foreground(foreground_root, main) {
        tray_debug(
            logger,
            "tray: handoff: skipped (main window is not the foreground); the OS default applies",
        );
        return;
    }

    let pinned = channel
        .pinned_target
        .lock()
        .map(|pin| *pin)
        .unwrap_or(None);
    let history = channel
        .foreground_history
        .lock()
        .map(|history| history.snapshot())
        .unwrap_or_default();
    if let Ok(mut pending) = channel.pending_handoff.lock() {
        *pending = Some(PendingHandoff {
            pinned,
            history: history.clone(),
        });
    }
    let pinned_text = match pinned {
        Some(pin) => format!("0x{pin:X}"),
        None => "none".to_string(),
    };
    let targets = history
        .iter()
        .map(|hwnd| format!("0x{hwnd:X}"))
        .collect::<Vec<_>>()
        .join(", ");
    tray_debug(
        logger,
        &format!("tray: handoff: pending recorded: pinned={pinned_text} targets=[{targets}]"),
    );
    log_zorder_cross_check(channel, logger);
    let tray = channel.tray_hwnd.load(std::sync::atomic::Ordering::SeqCst);
    if tray == 0 {
        // The hide decision required a live tray, so the handle
        // is published by now; if it is somehow not, the pending
        // snapshot stays in the channel and the skip is logged.
        tray_debug(
            logger,
            "tray: handoff: tray window unknown; the hand-off cannot run",
        );
        return;
    }
    unsafe { PostMessageW(tray as HWND, MSG_TRAY_HANDOFF, 0, 0) };
}

/// Logs the top five windows of the z-order below the main
/// window (title and class each), as the hand-off's cross-check:
/// the OS default landing follows this order, so a log from a
/// machine where the hand-off still lands wrong shows whether
/// the history or the z-order named the window the user meant.
#[cfg(windows)]
fn log_zorder_cross_check(channel: &TrayChannel, logger: &crate::logger::Logger) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindow, GW_HWNDNEXT};

    let main = channel.main_hwnd.load(std::sync::atomic::Ordering::SeqCst);
    if main == 0 {
        return;
    }
    let mut entries: Vec<String> = Vec::new();
    let mut current = main as HWND;
    for _ in 0..5 {
        let next = unsafe { GetWindow(current, GW_HWNDNEXT) };
        if next.is_null() {
            break;
        }
        current = next;
        let desc = describe_window(next as usize);
        entries.push(format!(
            "0x{:X} \"{}\" ({})",
            next as usize, desc.title, desc.class_name
        ));
    }
    tray_debug(
        logger,
        &format!("tray: z-order below main: [{}]", entries.join(", ")),
    );
}

/// One line of tray diagnostics, mirrored to the app log (through
/// the shared Logger) and to tray-debug.txt next to the exe. The
/// file is append-only and only ever receives startup results,
/// state changes and first-seen callbacks, so it stays small; it
/// exists so a machine where the tray misbehaves can hand back
/// evidence instead of another round of guessing.
#[cfg(windows)]
fn tray_debug(logger: &crate::logger::Logger, line: &str) {
    logger.push(line);
    append_tray_debug_file(line);
}

/// Mirrors one app-side line about the tray exit/show path to the
/// app log and (on Windows) tray-debug.txt, so the owner's one file
/// shows the whole chain: menu pick, wake, the app observing the
/// flag, the close decision, and on_exit.
pub(crate) fn debug_mirror(logger: &crate::logger::Logger, line: &str) {
    #[cfg(windows)]
    tray_debug(logger, line);
    #[cfg(not(windows))]
    logger.push(line);
}

#[cfg(windows)]
fn append_tray_debug_file(line: &str) {
    use std::io::Write;

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("tray-debug.txt"))
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Logs the first occurrence of each distinct tray callback (by
/// decoded event and layout) with its raw parameters and the decoded
/// intent. Mouse-move callbacks are never logged: they arrive
/// constantly while the cursor hovers over the icon. Everything else
/// is a user action or a shell notification, and the first-seen
/// dedupe keeps both the app log and tray-debug.txt small.
#[cfg(windows)]
fn log_callback_once(
    logger: &crate::logger::Logger,
    wparam: usize,
    lparam: isize,
    intent: TrayIntent,
) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    let packed = lparam as u32;
    let v4 = packed >> 16 != 0;
    let event = if v4 { packed & 0xFFFF } else { packed };
    if event == WM_MOUSEMOVE {
        return;
    }
    static SEEN: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let key = if v4 { event | 0x1_0000 } else { event };
    let first = seen
        .lock()
        .map(|mut set| set.insert(key))
        .unwrap_or(false);
    if first {
        let layout = if v4 { "v4" } else { "legacy" };
        tray_debug(
            logger,
            &format!(
                "tray: callback event=0x{event:04X} layout={layout} wParam=0x{wparam:X} lParam=0x{:X} -> {intent:?}",
                lparam as usize
            ),
        );
    }
}

#[cfg(windows)]
pub struct TrayIcon {
    hwnd: usize,
    handle: Option<JoinHandle<()>>,
}

#[cfg(windows)]
struct TrayShared {
    // Kept as a best-effort extra wake (request_repaint after a flag
    // is set). It is the app's real context, but a repaint request
    // alone cannot make a hidden window run a frame, so the Win32
    // wake in wake_main_window is the one the delivery relies on.
    ctx: eframe::egui::Context,
    channel: Arc<TrayChannel>,
    // Tray diagnostics (registration results, first-seen callbacks)
    // are pushed here and mirrored to tray-debug.txt.
    logger: crate::logger::Logger,
    // The post-hand-off foreground guard (see HandoffGuard). Both
    // writers — the hook callback, which queues events, and the
    // window proc, which runs the reactions and the deadline —
    // reach it through here, and both run on the tray thread.
    guard: std::sync::Mutex<GuardShared>,
}

/// The tray thread's post-hand-off guard state: the active
/// guard, if any, and the foreground switches the hook callback
/// has queued for the window proc since the guard started. The
/// queue is the hand-off between the callback (which never calls
/// focus APIs) and the proc (which owns the reactions).
#[cfg(windows)]
#[derive(Default)]
struct GuardShared {
    active: Option<HandoffGuard>,
    events: std::collections::VecDeque<(usize, u32)>,
}

/// One running guard over a completed hand-off: the window the
/// foreground was handed to, and what the guard needs to watch
/// it — when it started (a GetTickCount reading, the same clock
/// the hook's event times and GetLastInputInfo use), how many
/// re-asserts it has spent, and the last foreground it knows
/// of (so the guard timer only reports real changes).
#[cfg(windows)]
struct HandoffGuard {
    target: usize,
    target_title: String,
    target_class: String,
    started_tick: u32,
    reasserts: u32,
    last_foreground: usize,
}

#[cfg(windows)]
impl TrayIcon {
    pub fn spawn(
        ctx: eframe::egui::Context,
        channel: Arc<TrayChannel>,
        logger: crate::logger::Logger,
    ) -> Option<Self> {
        use std::sync::mpsc;

        let (ready_tx, ready_rx) = mpsc::channel::<usize>();
        let shared = Box::new(TrayShared {
            ctx,
            channel,
            logger,
            guard: std::sync::Mutex::new(GuardShared::default()),
        });
        let shared_ptr = Box::into_raw(shared) as usize;
        let handle = std::thread::Builder::new()
            .name("tray-icon".to_string())
            .spawn(move || {
                tray_thread(shared_ptr, ready_tx);
            })
            .ok()?;
        let hwnd = ready_rx.recv().ok()?;
        if hwnd == 0 {
            let _ = handle.join();
            return None;
        }
        Some(Self {
            hwnd,
            handle: Some(handle),
        })
    }

    /// Whether the tray thread is still running its message loop.
    /// The app consults this before hiding the window into the tray:
    /// a thread that ended after a successful start took the icon
    /// with it, and hiding then would leave no way back.
    pub fn is_alive(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// Shows a balloon tip on the tray icon (used for the update
    /// notification, SPEC 2.11). Clicking the balloon raises the
    /// main window (NIN_BALLOONUSERCLICK in the window proc). The
    /// call is valid from this thread for the same reason as the
    /// delete in shutdown(): the icon is identified by window
    /// handle and id.
    pub fn show_balloon(&self, title: &str, text: &str) {
        use windows_sys::Win32::UI::Shell::{
            Shell_NotifyIconW, NIM_MODIFY, NIF_INFO, NIIF_INFO, NOTIFYICONDATAW,
        };

        fn copy_into<const N: usize>(dst: &mut [u16; N], text: &str) {
            let units: Vec<u16> = text.encode_utf16().collect();
            let count = units.len().min(N - 1);
            dst[..count].copy_from_slice(&units[..count]);
        }

        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.hwnd as windows_sys::Win32::Foundation::HWND;
        data.uID = TRAY_UID;
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        copy_into(&mut data.szInfoTitle, title);
        copy_into(&mut data.szInfo, text);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &mut data) };
    }

    /// Asks the tray thread to remove the icon and end. The icon is
    /// also deleted directly from here: Shell_NotifyIcon identifies
    /// the icon by window handle and id, so the call is valid from
    /// this thread, and doing it now means the icon is gone even when
    /// the process exits before the tray thread processes the
    /// shutdown message (the thread's own delete then finds nothing).
    /// The thread is not joined: it could be inside the menu's modal
    /// loop, and joining here would block the UI until the menu
    /// closes. The thread ends itself on the message; dropping the
    /// handle detaches it.
    pub fn shutdown(mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

        remove_tray_icon(self.hwnd as windows_sys::Win32::Foundation::HWND);
        unsafe {
            PostMessageW(
                self.hwnd as windows_sys::Win32::Foundation::HWND,
                MSG_TRAY_SHUTDOWN,
                0,
                0,
            );
        }
        let _ = self.handle.take();
    }
}

/// The registered "TaskbarCreated" message id, set by the tray thread
/// before its window exists. The shell broadcasts it to every window
/// when Explorer (re)starts, which is when the icon must be re-added.
#[cfg(windows)]
static TASKBAR_CREATED_MSG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The tray icon handle (HICON as usize), set by the tray thread once
/// the icon is created. The window proc needs it to re-register the
/// icon after an Explorer restart; the thread keeps owning the handle
/// and destroys it when it ends.
#[cfg(windows)]
static TRAY_ICON_HANDLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The shared state the foreground event hook's callback reads,
/// as a raw pointer (the same Box the tray window's GWLP_USERDATA
/// holds). The callback is a plain function with no context of
/// its own, so the tray thread publishes the pointer here before
/// installing the hook and clears it after removing the hook;
/// the Box outlives both (it is dropped after the message loop
/// ends, which is after the unhook).
#[cfg(windows)]
static FOREGROUND_HOOK_SHARED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// What the diagnostics call a window: its title, class and
/// owning process's image name. Text is sanitized for one-line
/// logging at gather time.
#[cfg(windows)]
struct WindowDescription {
    title: String,
    class_name: String,
    process_name: String,
}

/// One line of log text: quotes and control characters would
/// break the tray-debug.txt line format (and a title can hold
/// anything), so they are flattened.
#[cfg(windows)]
fn sanitize_log_text(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c == '"' || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Reads a window's title, class and owning process name for
/// the diagnostics. Works on any window handle; the facts
/// gathering below uses it for the windows it judges.
#[cfg(windows)]
fn describe_window(hwnd: usize) -> WindowDescription {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowTextW, GetWindowThreadProcessId,
    };

    let hwnd = hwnd as HWND;
    let mut title_buf = vec![0u16; 512];
    let title_len = unsafe { GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32) };
    let title = if title_len > 0 {
        String::from_utf16_lossy(&title_buf[..title_len as usize])
    } else {
        String::new()
    };
    let mut class_buf = vec![0u16; 256];
    let class_len = unsafe { GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32) };
    let class_name = if class_len > 0 {
        String::from_utf16_lossy(&class_buf[..class_len as usize])
    } else {
        String::new()
    };
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let mut process_name = String::new();
    if pid != 0 {
        let process: HANDLE = unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        };
        if !process.is_null() {
            let mut path_buf = vec![0u16; 1024];
            let mut size = path_buf.len() as u32;
            let ok = unsafe {
                QueryFullProcessImageNameW(
                    process,
                    0,
                    path_buf.as_mut_ptr(),
                    &mut size,
                )
            };
            if ok != 0 && size > 0 {
                let path = String::from_utf16_lossy(&path_buf[..size as usize]);
                process_name = path
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(&path)
                    .to_string();
            }
            unsafe { CloseHandle(process) };
        }
    }
    WindowDescription {
        title: sanitize_log_text(&title),
        class_name: sanitize_log_text(&class_name),
        process_name: sanitize_log_text(&process_name),
    }
}

/// A foreground window gathered for judgment: the window
/// normalized to its root owner (an owned dialog or popup is
/// judged — and recorded — as the window that owns it, per the
/// reviewers), the facts judge_foreground decides on, and the
/// description the diagnostics log.
#[cfg(windows)]
struct GatheredForeground {
    root: usize,
    facts: ForegroundFacts,
    description: WindowDescription,
}

#[cfg(windows)]
fn gather_foreground(hwnd: usize) -> GatheredForeground {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsWindowVisible,
        GA_ROOTOWNER, GWL_EXSTYLE, GW_OWNER,
    };

    let raw = hwnd as HWND;
    let root_hwnd = unsafe { GetAncestor(raw, GA_ROOTOWNER) };
    let root = if root_hwnd.is_null() {
        raw
    } else {
        root_hwnd
    };
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(root, &mut pid) };
    let mut cloaked: u32 = 0;
    // A failed attribute read leaves cloaked at 0: the window is
    // judged on the facts that could be read.
    unsafe {
        DwmGetWindowAttribute(
            root,
            DWMWA_CLOAKED as u32,
            &mut cloaked as *mut u32 as *mut std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
    let description = describe_window(root as usize);
    let facts = ForegroundFacts {
        pid_is_ours: pid != 0 && pid == unsafe { GetCurrentProcessId() },
        class_name: description.class_name.clone(),
        visible: unsafe { IsWindowVisible(root) } != 0,
        cloaked: cloaked != 0,
        has_owner: unsafe { GetWindow(root, GW_OWNER) } != std::ptr::null_mut(),
        ex_style: unsafe { GetWindowLongW(root, GWL_EXSTYLE) } as u32,
    };
    GatheredForeground {
        root: root as usize,
        facts,
        description,
    }
}

/// The foreground window captured in main(), before the app
/// window existed: the window the user was on when the process
/// started. 0 = nothing captured (no foreground window, or it
/// belonged to this process — impossible before the window
/// exists, but the check costs nothing).
#[cfg(windows)]
static STARTUP_FOREGROUND: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Captures the current foreground window as the seed for the
/// foreground history. Called from main() before the app window
/// is created: at tray-thread start the app's own window may
/// already be the foreground, which is why the capture happens
/// here and not there.
#[cfg(windows)]
pub fn capture_startup_foreground() {
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() {
        return;
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    if pid != 0 && pid != unsafe { GetCurrentProcessId() } {
        STARTUP_FOREGROUND.store(fg as usize, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Seeds the channel's foreground history with the startup
/// capture, judged by the same eligibility test as any hook
/// event, so the first hide after a launch already has a
/// candidate. Called from the app's new() before the tray
/// spawns. The outcome lines name the captured window, so they
/// are logged only while the channel's log_foreground_events
/// switch is on, like the hook's own per-event lines.
#[cfg(windows)]
pub(crate) fn seed_startup_foreground(
    channel: &TrayChannel,
    logger: &crate::logger::Logger,
) {
    let fg = STARTUP_FOREGROUND.load(std::sync::atomic::Ordering::SeqCst);
    if fg == 0 {
        return;
    }
    let gathered = gather_foreground(fg);
    // The seed lines name the captured window like the hook's
    // recorded/rejected lines do, so the same config switch
    // gates them; the seeding itself always runs.
    let log_events = channel
        .log_foreground_events
        .load(std::sync::atomic::Ordering::SeqCst);
    match judge_foreground(&gathered.facts) {
        Ok(()) => {
            if let Ok(mut history) = channel.foreground_history.lock() {
                history.record(gathered.root);
            }
            if log_events {
                tray_debug(
                    logger,
                    &format!(
                        "tray: startup: seeded foreground history: hwnd=0x{:X} title=\"{}\" class=\"{}\" process=\"{}\"",
                        gathered.root,
                        gathered.description.title,
                        gathered.description.class_name,
                        gathered.description.process_name
                    ),
                );
            }
        }
        Err(reason) => {
            if log_events {
                tray_debug(
                    logger,
                    &format!(
                        "tray: startup: foreground window not seeded ({}): hwnd=0x{:X} title=\"{}\" class=\"{}\"",
                        reason.as_str(),
                        gathered.root,
                        gathered.description.title,
                        gathered.description.class_name
                    ),
                );
            }
        }
    }
}

/// Logs the first occurrence of each distinct rejected
/// foreground event (by window and reason), with the window's
/// description. Every rejection the filter makes is a window
/// that passed through the foreground — on a machine where the
/// hand-off still lands wrong, the rejected lines are how the
/// shell windows that used to pollute the history show up.
#[cfg(windows)]
fn log_rejected_foreground_once(
    logger: &crate::logger::Logger,
    gathered: &GatheredForeground,
    reason: ForegroundReject,
) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    static SEEN: OnceLock<Mutex<HashSet<(usize, &'static str)>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let first = seen
        .lock()
        .map(|mut set| set.insert((gathered.root, reason.as_str())))
        .unwrap_or(false);
    if first {
        tray_debug(
            logger,
            &format!(
                "tray: foreground: rejected hwnd=0x{:X} title=\"{}\" class=\"{}\" process=\"{}\" reason={}",
                gathered.root,
                gathered.description.title,
                gathered.description.class_name,
                gathered.description.process_name,
                reason.as_str()
            ),
        );
    }
}

/// The EVENT_SYSTEM_FOREGROUND hook callback: the single writer
/// of the channel's foreground history, and of the pinned
/// target. Out-of-context hooks are delivered through the
/// installing thread's message loop, so this runs on the tray
/// thread, in order, whether or not the app is running frames.
/// It only validates and records — no UI work, no focus calls —
/// per the hook's rules; the IsWindow check happens later, at
/// hand-off time, on the recorded values.
///
/// Two kinds of event arrive. When OUR main window becomes the
/// foreground, the user has just come to this app from the
/// history's head: that head is copied into the pinned target,
/// which is what a later hide returns to (reading the live
/// history at hide time instead would name whatever became
/// newest in between — a shell window from the tray click, or
/// the OS's own landing after a previous hide). Every other
/// event is a candidate history entry: gathered, normalized to
/// its root owner, judged by judge_foreground, and recorded or
/// logged as rejected.
#[cfg(windows)]
unsafe extern "system" fn foreground_event_proc(
    _hook: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK,
    event: u32,
    hwnd: windows_sys::Win32::Foundation::HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    event_time: u32,
) {
    // OBJID_WINDOW with child 0: only the window-level event for
    // the window itself names the window the user is now on
    // (caret/selection events share the hook range but are not
    // foreground switches).
    const OBJID_WINDOW: i32 = 0;
    if event != windows_sys::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_FOREGROUND
        || id_object != OBJID_WINDOW
        || id_child != 0
        || hwnd.is_null()
    {
        return;
    }
    let ptr = FOREGROUND_HOOK_SHARED.load(std::sync::atomic::Ordering::SeqCst);
    if ptr == 0 {
        return;
    }
    let shared = unsafe { &*(ptr as *const TrayShared) };
    let channel = &shared.channel;
    let fg = hwnd as usize;
    // While a hand-off guard is running, every foreground switch
    // is also a guard event. The callback only queues it, with
    // the switch's own tick (the same clock GetLastInputInfo
    // reports on, so the window proc can measure the gap to the
    // last input); the reactions run in the window proc, which
    // owns every focus call this thread makes. This goes before
    // the pin branch below so a switch TO the main window — the
    // guard's "user came back" signal — is queued too.
    if let Ok(mut guard) = shared.guard.lock() {
        if guard.active.is_some() {
            guard.events.push_back((fg, event_time));
            drop(guard);
            let tray = channel
                .tray_hwnd
                .load(std::sync::atomic::Ordering::SeqCst);
            if tray != 0 {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                        tray as windows_sys::Win32::Foundation::HWND,
                        MSG_TRAY_GUARD_CHECK,
                        0,
                        0,
                    )
                };
            }
        }
    }
    let main = channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    if main != 0 && fg == main {
        // Our window just became the foreground: pin the window
        // the user came from — the filtered history's head at
        // this instant. Re-pinned on every activation, so coming
        // back to this window from a third window re-pins that
        // window.
        let head = channel
            .foreground_history
            .lock()
            .ok()
            .and_then(|history| history.entries().first().copied());
        if let Ok(mut pin) = channel.pinned_target.lock() {
            *pin = head;
        }
        // The pin line names a foreign window; it is one of the
        // per-event diagnostics the config switch gates (see the
        // channel's log_foreground_events).
        if channel
            .log_foreground_events
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            match head {
                Some(target) => {
                    let desc = describe_window(target);
                    tray_debug(
                        &shared.logger,
                        &format!(
                            "tray: pin: target=0x{target:X} title=\"{}\" class=\"{}\"",
                            desc.title, desc.class_name
                        ),
                    );
                }
                None => {
                    tray_debug(&shared.logger, "tray: pin: none (no foreign window remembered)");
                }
            }
        }
        return;
    }
    let gathered = gather_foreground(fg);
    match judge_foreground(&gathered.facts) {
        Ok(()) => {
            let previous_head = channel
                .foreground_history
                .lock()
                .ok()
                .and_then(|history| history.entries().first().copied());
            if let Ok(mut history) = channel.foreground_history.lock() {
                history.record(gathered.root);
            }
            // Only a new head is news; re-recording the window
            // already at the front would repeat the line on
            // every switch back to it. The line itself is one of
            // the per-event diagnostics the config switch gates:
            // it names another app's window, so with the switch
            // off the history records silently (and no repaint is
            // requested for a line nobody sees).
            if previous_head != Some(gathered.root)
                && channel
                    .log_foreground_events
                    .load(std::sync::atomic::Ordering::SeqCst)
            {
                tray_debug(
                    &shared.logger,
                    &format!(
                        "tray: foreground: recorded hwnd=0x{:X} title=\"{}\" class=\"{}\" process=\"{}\"",
                        gathered.root,
                        gathered.description.title,
                        gathered.description.class_name,
                        gathered.description.process_name
                    ),
                );
            }
        }
        Err(reason) => {
            if channel
                .log_foreground_events
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                log_rejected_foreground_once(&shared.logger, &gathered, reason);
            }
        }
    }
}

#[cfg(windows)]
const TRAY_CALLBACK: u32 = 0x8000 + 1; // WM_APP + 1
#[cfg(windows)]
const MSG_TRAY_SHUTDOWN: u32 = 0x8000 + 2; // WM_APP + 2
#[cfg(windows)]
const MSG_TRAY_HANDOFF: u32 = 0x8000 + 3; // WM_APP + 3
#[cfg(windows)]
const MSG_TRAY_GUARD_CHECK: u32 = 0x8000 + 4; // WM_APP + 4
/// The tray window's timer while a hand-off guard runs: it
/// enforces the guard's deadline and polls for changes the
/// hook missed (see guard_on_timer).
#[cfg(windows)]
const GUARD_TIMER_ID: usize = 1;
#[cfg(windows)]
const GUARD_TIMER_MS: u32 = 100;
#[cfg(windows)]
const TRAY_UID: u32 = 1;
#[allow(dead_code)] // Used by the Windows menu code; tests cover them everywhere.
const MENU_SHOW: usize = 1;
#[allow(dead_code)] // Used by the Windows menu code; tests cover them everywhere.
const MENU_EXIT: usize = 2;

#[cfg(windows)]
fn tray_thread(shared_ptr: usize, ready: std::sync::mpsc::Sender<usize>) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, RegisterClassExW, TranslateMessage, MSG,
        WNDCLASSEXW,
    };

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        tray_wnd_proc(hwnd, msg, wparam, lparam)
    }

    // Register the shell's TaskbarCreated broadcast once, before the
    // window exists, so no early broadcast is missed.
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;

        let name: Vec<u16> = "TaskbarCreated"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let id = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        TASKBAR_CREATED_MSG.store(id, std::sync::atomic::Ordering::SeqCst);
    }

    let class_name: Vec<u16> = "VRCIgnitionTrayWindow"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    // A repeated registration (class already exists) is fine.
    unsafe { RegisterClassExW(&class) };

    // No parent: a hidden top-level window that is never shown. It
    // stays out of the taskbar and Alt-Tab, but unlike a message-only
    // window it can be the foreground window for the tray menu.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        let shared = unsafe { &*(shared_ptr as *const TrayShared) };
        tray_debug(
            &shared.logger,
            &format!("tray: hidden window creation failed (error {err})"),
        );
        let _ = ready.send(0);
        // Reclaim the shared state.
        unsafe { drop(Box::from_raw(shared_ptr as *mut TrayShared)) };
        return;
    }

    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
    unsafe { SetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */, shared_ptr as isize) };
    let shared_ref = unsafe { &*(shared_ptr as *const TrayShared) };
    // Publish this window's handle so the foreground tracking can
    // tell it apart from a foreign window (it becomes the
    // foreground while its menu is open).
    shared_ref
        .channel
        .tray_hwnd
        .store(hwnd as usize, std::sync::atomic::Ordering::SeqCst);

    // The icon is created once, stays alive while it is registered
    // with the shell, and is destroyed when the thread ends.
    let icon = create_app_icon();
    TRAY_ICON_HANDLE.store(icon as usize, std::sync::atomic::Ordering::SeqCst);
    if !add_tray_icon(hwnd, icon, Some(&shared_ref.logger), "startup") {
        let _ = ready.send(0);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            if !icon.is_null() {
                windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
            }
            drop(Box::from_raw(shared_ptr as *mut TrayShared));
        }
        return;
    }
    // The foreground history's only writer: an out-of-context
    // WinEvent hook for foreground changes, installed on this
    // thread, whose message loop below is what delivers the
    // callbacks. It goes in before the loop starts, so no switch
    // is missed once the icon is up, and comes out when the loop
    // ends, before the shared state is dropped. A failed install
    // is logged and the tray carries on without a history (a
    // hand-off then finds nothing remembered and skips).
    FOREGROUND_HOOK_SHARED.store(shared_ptr, std::sync::atomic::Ordering::SeqCst);
    let fg_hook = unsafe {
        windows_sys::Win32::UI::Accessibility::SetWinEventHook(
            windows_sys::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_FOREGROUND,
            windows_sys::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_FOREGROUND,
            std::ptr::null_mut(),
            Some(foreground_event_proc),
            0,
            0,
            windows_sys::Win32::UI::WindowsAndMessaging::WINEVENT_OUTOFCONTEXT,
        )
    };
    if fg_hook.is_null() {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        tray_debug(
            &shared_ref.logger,
            &format!("tray: foreground hook install failed (error {err}); no foreground history"),
        );
    } else {
        tray_debug(&shared_ref.logger, "tray: foreground hook installed");
    }
    let _ = ready.send(hwnd as usize);

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if !fg_hook.is_null() {
        unsafe { windows_sys::Win32::UI::Accessibility::UnhookWinEvent(fg_hook) };
    }
    FOREGROUND_HOOK_SHARED.store(0, std::sync::atomic::Ordering::SeqCst);
    remove_tray_icon(hwnd);
    unsafe {
        if !icon.is_null() {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
        }
        drop(Box::from_raw(shared_ptr as *mut TrayShared));
    }
}

#[cfg(windows)]
fn tray_wnd_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, GetWindowLongPtrW, PostQuitMessage, SetWindowLongPtrW,
        WM_DESTROY, WM_NCDESTROY, WM_TIMER,
    };

    let shared_ptr =
        unsafe { GetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */) } as *mut TrayShared;

    // When Explorer restarts, the notification area loses the icon and
    // the shell broadcasts TaskbarCreated to every window. Re-register
    // with the same icon handle the thread created at startup.
    let taskbar_created = TASKBAR_CREATED_MSG.load(std::sync::atomic::Ordering::SeqCst);
    if taskbar_created != 0 && msg == taskbar_created {
        let icon = TRAY_ICON_HANDLE.load(std::sync::atomic::Ordering::SeqCst)
            as windows_sys::Win32::UI::WindowsAndMessaging::HICON;
        if !icon.is_null() {
            let logger = unsafe { shared_ptr.as_ref() }.map(|shared| &shared.logger);
            add_tray_icon(hwnd, icon, logger, "TaskbarCreated");
        }
        return 0;
    }

    match msg {
        m if m == TRAY_CALLBACK => {
            // Decoded by the shared helper, which accepts both the
            // version 4 layout pinned in add_tray_icon and the
            // legacy layout, so a pin that did not take effect on
            // this machine cannot silently swallow every callback.
            // Each distinct callback is logged once with its raw
            // parameters (see log_callback_once).
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                // The foreground history needs no help from here:
                // the WinEvent hook records every switch as it
                // happens, including the one that brought the user
                // to this icon.
                let intent = decode_tray_callback(wparam, lparam);
                log_callback_once(&shared.logger, wparam, lparam, intent);
                match intent {
                    TrayIntent::ShowWindow => {
                        request_show(shared);
                    }
                    TrayIntent::ShowMenu(anchor) => {
                        // The legacy layout carries no anchor; the
                        // cursor is where the click happened, so ask
                        // the OS where it is now.
                        let (x, y) = anchor.unwrap_or_else(cursor_position);
                        match show_tray_menu(hwnd, x, y).and_then(tray_menu_action) {
                            Some(TrayMenuAction::Show) => {
                                tray_debug(&shared.logger, "tray: menu -> Show");
                                request_show(shared);
                            }
                            Some(TrayMenuAction::Exit) => {
                                tray_debug(&shared.logger, "tray: menu -> Exit");
                                request_exit(shared);
                            }
                            None => {
                                tray_debug(&shared.logger, "tray: menu dismissed");
                            }
                        }
                    }
                    TrayIntent::Ignore => {}
                }
            }
            0
        }
        m if m == MSG_TRAY_HANDOFF => {
            // Posted by the app at a hide decision, with the
            // history snapshot already stored in the channel. The
            // activation runs here, on this thread, after the
            // window has actually hidden (see perform_handoff).
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                perform_handoff(shared, hwnd);
            }
            0
        }
        m if m == MSG_TRAY_GUARD_CHECK => {
            // Posted by the hook callback for every foreground
            // switch it queued while a hand-off guard runs. The
            // reactions run here (see process_guard_events).
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                process_guard_events(shared, hwnd);
            }
            0
        }
        m if m == WM_TIMER && wparam == GUARD_TIMER_ID => {
            // The guard's clock: deadline enforcement and the
            // poll for changes the hook missed (see
            // guard_on_timer).
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                guard_on_timer(shared, hwnd);
            }
            0
        }
        m if m == MSG_TRAY_SHUTDOWN => {
            remove_tray_icon(hwnd);
            // Stop handing out the shared pointer before the window
            // goes away: destroying the window can still run this proc
            // (and a menu modal loop can re-enter it), and those calls
            // must see no shared state. The Box itself is dropped by
            // the thread after its message loop ends.
            unsafe {
                SetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */, 0);
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_NCDESTROY => {
            // Last message for this window: clear the pointer, then
            // let the default handling run.
            unsafe {
                SetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */, 0);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The current cursor position, for callbacks whose layout carries
/// no anchor (the legacy layout): the callback was caused by the
/// click, so the cursor is still at the icon.
#[cfg(windows)]
fn cursor_position() -> (i32, i32) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut point = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } != 0 {
        (point.x, point.y)
    } else {
        (0, 0)
    }
}

/// Handles a Show request from the tray (menu pick, icon
/// double-click, select, balloon click — every entry point funnels
/// here). The unhide and the foreground activation happen in this
/// thread, now, while the interaction's foreground right exists
/// (see activate_main_window); the outcome is stored in the
/// channel before the flag, so the app's poll — which only syncs
/// its hidden state and adds its in-frame Focus if the activation
/// was denied — reads a complete picture. The repaint request is
/// the wake that makes a frame run for that poll.
#[cfg(windows)]
fn request_show(shared: &TrayShared) {
    let outcome = activate_main_window(shared);
    shared.channel.show_activation.store(
        activation_code(outcome),
        std::sync::atomic::Ordering::SeqCst,
    );
    shared
        .channel
        .show_requested
        .store(true, std::sync::atomic::Ordering::SeqCst);
    shared.ctx.request_repaint();
}

/// Records an Exit request from the tray menu and wakes the main
/// window. The app observes the flag at the top of its next frame,
/// latches its exit flag, and closes from within the frame — the
/// path the in-window Quit button proved works. Which wake runs
/// depends on the window's state (see exit_wake): with the window
/// up, the plain wake and the standard OS exit behavior; with the
/// window hidden into the tray, the exit hand-off and the
/// no-flash wake (see exit_from_hidden).
#[cfg(windows)]
fn request_exit(shared: &TrayShared) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;

    shared
        .channel
        .exit_requested
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let main = shared
        .channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    let visible = main != 0 && unsafe { IsWindowVisible(main as HWND) } != 0;
    match exit_wake(main != 0, visible) {
        ExitWake::Plain => wake_main_window(shared),
        ExitWake::HiddenExit => exit_from_hidden(shared, main),
    }
}

/// A tray Exit picked while the window is hidden into the tray:
/// the whole exit foreground sequence, run here in the menu
/// pick's dispatch, with no round trip to the app. The fix36
/// design split this across the two threads — the app
/// snapshotted the candidates when it latched the exit, posted
/// this thread a message, and waited in on_exit for the
/// confirmation — and never ran: this thread was still inside
/// the wake's cross-thread ShowWindow (whose synchronous
/// exchange needs the app thread to keep pumping messages)
/// while the app sat in that wait pumping none, so the request
/// message was never dispatched (see the module comment). Here
/// the order is chosen so nothing can starve:
///
/// 1. A guard still running from the hide hand-off is ended
///    (superseded-by-exit), so it cannot re-assert its target
///    over this activation.
/// 2. The candidates — the pinned target, then the history —
///    are snapshotted from the channel, and the pin is
///    consumed, exactly as the hide hand-off takes them.
/// 3. The first live, still-eligible candidate is activated
///    with raise_foreground, now, while the menu pick's
///    foreground right is fresh and before the main window is
///    shown at all — so nothing the exit does afterwards can
///    take the foreground away from it.
/// 4. The app is woken with the no-flash wake (see
///    wake_main_window_offscreen): the window becomes visible
///    to the window manager off-screen and without activation,
///    so the pass that latches the exit runs, but the user
///    never sees the window and it never becomes the
///    foreground — it is destroyed, later, as a non-foreground
///    window, and the OS runs no re-selection over step 3.
/// 5. The wake is verified, not trusted: the app sets the
///    channel's exit_latched flag in the frame that latches
///    the exit, and this thread polls it — holding no lock,
///    only loading an atomic between sleeps — for up to
///    EXIT_LATCH_WAIT_MS. If the latch never comes, the window
///    is moved back to its real position and woken with the
///    plain show, the delivery every earlier version used.
#[cfg(windows)]
fn exit_from_hidden(shared: &TrayShared, main: usize) {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    let logger = &shared.logger;
    let channel = &shared.channel;
    // Step 1: end a running guard, as the old exit hand-off
    // did — its re-asserts are aimed at the hide's landing and
    // would fight this activation.
    let guard_running = shared
        .guard
        .lock()
        .map(|guard| guard.active.is_some())
        .unwrap_or(false);
    if guard_running {
        let now = unsafe { GetForegroundWindow() } as usize;
        end_guard(
            shared,
            channel.tray_hwnd.load(std::sync::atomic::Ordering::SeqCst) as HWND,
            "superseded-by-exit",
            now,
        );
    }
    // Step 2: snapshot the candidates from the channel. The
    // pin is consumed (cleared) as the hide hand-off consumes
    // it, so it is used exactly once. Both locks are released
    // before anything below runs — in particular before the
    // verification wait in step 5.
    let pinned = {
        let pin = channel
            .pinned_target
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        pin
    };
    let history = channel
        .foreground_history
        .lock()
        .map(|history| history.snapshot())
        .unwrap_or_default();
    let pinned_text = match pinned {
        Some(pin) => format!("0x{pin:X}"),
        None => "none".to_string(),
    };
    let targets = history
        .iter()
        .map(|hwnd| format!("0x{hwnd:X}"))
        .collect::<Vec<_>>()
        .join(", ");
    tray_debug(
        logger,
        &format!("tray: exit: pending recorded: pinned={pinned_text} targets=[{targets}]"),
    );
    // Step 3: activate the first live, still-eligible
    // candidate. With no candidates, or none still usable, the
    // exit proceeds without a named successor and the OS
    // default applies — but the no-flash wake below still
    // runs, so the window does not flash either way.
    let candidates = handoff_candidates(pinned, &history);
    if candidates.is_empty() {
        tray_debug(
            logger,
            "tray: exit: skipped (no foreign window remembered); the OS default applies",
        );
    } else if let Some((target, target_desc)) = pick_live_target(&candidates, logger, "exit") {
        let attempt = raise_foreground(target as HWND);
        let now = unsafe { GetForegroundWindow() } as usize;
        tray_debug(
            logger,
            &format!(
                "tray: exit: attempt: target=0x{target:X} title=\"{}\" class=\"{}\" topped={} set={} route={} attached_set={} foreground_now=0x{now:X}",
                target_desc.title,
                target_desc.class_name,
                attempt.topped,
                attempt.set_result,
                attempt.route,
                attempt.attached_set
            ),
        );
        // The last foreground reading this process takes: what
        // the exit leaves behind. If a future machine still
        // lands elsewhere, this line separates "we never held
        // it at the end" from "something after us moved it".
        let final_desc = describe_window(now);
        tray_debug(
            logger,
            &format!(
                "tray: exit: final foreground this process leaves: 0x{now:X} title=\"{}\" class=\"{}\" process=\"{}\"",
                final_desc.title, final_desc.class_name, final_desc.process_name
            ),
        );
    } else {
        tray_debug(logger, "tray: exit: outcome=no-live-target; the OS default applies");
    }
    // Step 4: the no-flash wake. It returns the window's
    // original position so the fallback can restore it.
    let origin = wake_main_window_offscreen(shared, main);
    // Step 5: verify the app latched the exit. The poll holds
    // no lock: the body only loads the flag and sleeps, so the
    // app thread is never starved by this wait (the fix36
    // deadlock was a wait on one side meeting a blocked call
    // on the other; here neither side blocks the other — the
    // wake above is asynchronous and this wait holds nothing).
    let started = Instant::now();
    let latched = loop {
        if channel
            .exit_latched
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            break true;
        }
        if started.elapsed() >= Duration::from_millis(EXIT_LATCH_WAIT_MS as u64) {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if latched {
        tray_debug(
            logger,
            &format!(
                "tray: exit: app latched the exit after {} ms",
                started.elapsed().as_millis()
            ),
        );
        return;
    }
    tray_debug(
        logger,
        &format!(
            "tray: exit: app did not latch the exit within {EXIT_LATCH_WAIT_MS} ms; restoring the window's position and falling back to the plain show wake"
        ),
    );
    if let Some((x, y)) = origin {
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPos(
                main as HWND,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                    | windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                    | windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
            );
        }
    }
    wake_main_window(shared);
}

/// The no-flash exit wake: makes the hidden main window
/// visible to the window manager without presenting it to the
/// user and without activating it, then posts the WM_CLOSE the
/// exit rides on. Returns the window's original position, so
/// the caller can restore it if the wake has to fall back to
/// the plain show.
///
/// Why this form: the pass that latches the exit runs only on
/// RedrawRequested (eframe's run loop runs the UI on that
/// event alone), a repaint request ends in winit's
/// request_redraw — RedrawWindow with RDW_INTERNALPAINT — and
/// that produces a WM_PAINT only on a visible window (winit's
/// own event-loop code notes the window "has to be visible to
/// receive WM_PAINT messages"). So the window must become
/// visible; nothing in that chain reads its position or its
/// activation state. The window is therefore moved off-screen
/// first — to (-32000, -32000), the coordinates Windows itself
/// parks minimized windows at, outside every realistic monitor
/// layout — and shown with SW_SHOWNOACTIVATE, which displays
/// it without activation, so it also never takes the
/// foreground the exit hand-off just placed. (The iconic form,
/// SW_SHOWMINNOACTIVE, was not chosen: nothing in the vendored
/// sources establishes that an iconic window is painted on
/// request — egui-winit treats a minimized window as zero-sized
/// — while a normally visible window at an off-screen position
/// takes the same paint path as every ordinary frame.) The
/// show itself is ShowWindowAsync, which posts the request to
/// the owning thread and returns at once: the synchronous
/// ShowWindow is the call the fix36 exit died inside, and this
/// thread must not make a call whose completion waits on the
/// app thread again. The move is the one synchronous call
/// left, and it runs while the app thread is in its ordinary
/// event loop, before any exit processing begins — the same
/// conditions under which this thread's other cross-thread
/// calls (a Show's activation) have always completed; the
/// fix36 stall needed the app parked mid-exit, which cannot
/// happen before the exit has even been delivered. No window
/// geometry is persisted anywhere (the app keeps no position
/// in its config and eframe persistence is not enabled), so
/// the move cannot leak into the next launch.
#[cfg(windows)]
fn wake_main_window_offscreen(shared: &TrayShared, main: usize) -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, PostMessageW, SetWindowPos, ShowWindowAsync, SWP_NOACTIVATE, SWP_NOSIZE,
        SWP_NOZORDER, SW_SHOWNOACTIVATE, WM_CLOSE,
    };

    let hwnd = main as HWND;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let origin = if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
        Some((rect.left, rect.top))
    } else {
        None
    };
    let moved = unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            -32000,
            -32000,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    } != 0;
    let shown = unsafe { ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE) } != 0;
    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    let origin_text = match origin {
        Some((x, y)) => format!("{x},{y}"),
        None => "unknown".to_string(),
    };
    tray_debug(
        &shared.logger,
        &format!(
            "tray: exit: wake: off-screen move (from {origin_text}, moved={moved}) + ShowWindowAsync(SW_SHOWNOACTIVATE)={shown} + WM_CLOSE posted: main window 0x{main:X}"
        ),
    );
    shared.ctx.request_repaint();
    origin
}

/// Unhides the main window and brings it to the foreground, in the
/// tray thread, at the moment of the user's interaction — the only
/// moment this process can hold the input-derived foreground
/// right. The fix30 wake did a bare ShowWindow plus one unchecked
/// SetForegroundWindow: ShowWindow alone never activates a window
/// for a background process, and for the shell-delivered clicks
/// (double-click, select, balloon) the input went to Explorer, so
/// this process holds no right of its own and the direct call is
/// denied; for a menu pick, the right was first spent making the
/// hidden tray window the foreground window (which the menu needs
/// to dismiss correctly), and the restore when the menu closes
/// races any activation attempted after it. The route here:
/// ShowWindow (SW_RESTORE when minimized), BringWindowToTop for
/// the z-order, SetForegroundWindow; when that does not leave the
/// main window in the foreground, the documented AttachThreadInput
/// fallback attaches this thread's input queue to the current
/// foreground window's thread, retries under its right, and
/// detaches. Every call's result is logged, and the returned
/// outcome is what the app reads through the channel.
#[cfg(windows)]
fn activate_main_window(shared: &TrayShared) -> ActivationOutcome {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, ShowWindow, SW_RESTORE, SW_SHOW,
    };

    let raw = shared
        .channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    if raw == 0 {
        // The app publishes the handle on its first frame, so this
        // can only happen if the tray is used before that. The flag
        // stays set (request_show stores it after this returns) and
        // the app polls it whenever a frame does run.
        tray_debug(
            &shared.logger,
            "tray: activate: main window handle unknown; flag only",
        );
        return ActivationOutcome::NoWindow;
    }
    let hwnd = raw as HWND;
    let (restored, was_visible) = unsafe {
        let restored = IsIconic(hwnd) != 0;
        let was_visible = ShowWindow(hwnd, if restored { SW_RESTORE } else { SW_SHOW }) != 0;
        (restored, was_visible)
    };
    let attempt = raise_foreground(hwnd);
    let foreground_now = unsafe { GetForegroundWindow() } == hwnd;
    tray_debug(
        &shared.logger,
        &format!(
            "tray: activate: ShowWindow(restored={restored}, was_visible={was_visible}) BringWindowToTop={} SetForegroundWindow={} route={} attached_set={} foreground_now={foreground_now} outcome={:?}",
            attempt.topped, attempt.set_result, attempt.route, attempt.attached_set, attempt.outcome
        ),
    );
    attempt.outcome
}

/// The pieces of one foreground attempt, so the caller can log
/// exactly what ran (both call sites do).
#[cfg(windows)]
struct ForegroundAttempt {
    topped: bool,
    set_result: bool,
    route: &'static str,
    attached_set: bool,
    outcome: ActivationOutcome,
}

/// Puts a window in the foreground with the two routes a tray
/// Show uses: BringWindowToTop and SetForegroundWindow directly,
/// and when that does not leave the window in the foreground,
/// the documented AttachThreadInput fallback — attach this
/// thread's input queue to the current foreground window's
/// thread, retry under its right, detach. Shared by
/// activate_main_window (raising our own window for a Show) and
/// perform_handoff (handing the foreground to the remembered
/// window after a hide), which face the same permission rules.
#[cfg(windows)]
fn raise_foreground(hwnd: windows_sys::Win32::Foundation::HWND) -> ForegroundAttempt {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
    };

    unsafe {
        let topped = BringWindowToTop(hwnd) != 0;
        let set_result = SetForegroundWindow(hwnd) != 0;
        // A TRUE return is the documented success; the read-back
        // also counts the assignment landing just after the call.
        let direct = set_result || GetForegroundWindow() == hwnd;
        let mut route = "direct";
        let mut attached_set = false;
        if activation_fallback_needed(direct) {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                route = "denied-no-foreground-window";
            } else {
                let fg_thread = GetWindowThreadProcessId(fg, std::ptr::null_mut());
                let our_thread = GetCurrentThreadId();
                if fg_thread == 0 || fg_thread == our_thread {
                    route = "denied-attach-unavailable";
                } else if AttachThreadInput(our_thread, fg_thread, 1) != 0 {
                    BringWindowToTop(hwnd);
                    attached_set = SetForegroundWindow(hwnd) != 0;
                    AttachThreadInput(our_thread, fg_thread, 0);
                    route = "attach-thread-input";
                } else {
                    route = "denied-attach-failed";
                }
            }
        }
        ForegroundAttempt {
            topped,
            set_result,
            route,
            attached_set,
            outcome: activation_outcome(direct, attached_set),
        }
    }
}

/// Chooses among a hand-off's live, eligible candidates, given
/// in preference order as (window, is-minimized) pairs: the
/// first non-minimized one, else the first minimized one, else
/// none. SetForegroundWindow does not restore a minimized
/// window, so handing the foreground to one leaves it on a
/// window the user cannot see (and the guard then reports the
/// landing as held); a minimized candidate is therefore only
/// ever the fallback when nothing visible is on offer. The
/// chosen window's show state is never changed here — restoring
/// a window the user minimized is not this app's call.
#[allow(dead_code)] // Used by the Windows hand-offs; tests cover it everywhere.
pub(crate) fn preferred_handoff_candidate(candidates: &[(usize, bool)]) -> Option<usize> {
    candidates
        .iter()
        .find(|&&(_, iconic)| !iconic)
        .or_else(|| candidates.first())
        .map(|&(hwnd, _)| hwnd)
}

/// The candidate a hand-off activates, with its description:
/// the first that still exists AND still passes the eligibility
/// test, preferring a non-minimized window over a minimized one
/// (see preferred_handoff_candidate). A window recorded while
/// it was a valid work window may have closed, or been cloaked
/// by a desktop switch, in the meantime. Skips are logged with
/// their reason under the caller's label ("handoff" for the
/// hide hand-off, "exit" for the exit hand-off), so a
/// fall-through to an older entry says why, and choosing a
/// minimized target is logged too.
#[cfg(windows)]
fn pick_live_target(
    candidates: &[usize],
    logger: &crate::logger::Logger,
    label: &str,
) -> Option<(usize, WindowDescription)> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow};

    let mut live: Vec<(usize, WindowDescription, bool)> = Vec::new();
    for &candidate in candidates {
        if unsafe { IsWindow(candidate as HWND) } == 0 {
            tray_debug(
                logger,
                &format!("tray: {label}: candidate 0x{candidate:X} is gone; trying the next"),
            );
            continue;
        }
        let gathered = gather_foreground(candidate);
        match judge_foreground(&gathered.facts) {
            Ok(()) => {
                let iconic = unsafe { IsIconic(candidate as HWND) } != 0;
                live.push((candidate, gathered.description, iconic));
            }
            Err(reason) => {
                tray_debug(
                    logger,
                    &format!(
                        "tray: {label}: candidate 0x{candidate:X} no longer eligible ({}); trying the next",
                        reason.as_str()
                    ),
                );
            }
        }
    }
    let order: Vec<(usize, bool)> = live
        .iter()
        .map(|&(hwnd, _, iconic)| (hwnd, iconic))
        .collect();
    let chosen = preferred_handoff_candidate(&order)?;
    let (target, description, iconic) = live
        .into_iter()
        .find(|&(hwnd, _, _)| hwnd == chosen)
        .expect("the chosen candidate came from the live list");
    if iconic {
        tray_debug(
            logger,
            &format!(
                "tray: {label}: target 0x{target:X} is minimized; using it because no non-minimized candidate exists"
            ),
        );
    }
    Some((target, description))
}

/// Runs a pending focus hand-off recorded by the app at a hide
/// decision (see request_foreground_handoff): waits until the
/// main window is actually hidden, then activates the snapshot's
/// first candidate — pinned target, then history — that still
/// exists and still passes the eligibility test, through
/// raise_foreground. Running after the hide is the point — an
/// activation issued before it (the fix32 design) is overwritten
/// when the hide lands and the OS runs its own foreground
/// re-selection. Taking the snapshot consumes the pin: the
/// channel's pinned target is cleared here whatever the outcome,
/// so a later hide without an intervening activation of the main
/// window falls back to the live history head instead of reusing
/// a stale pin.
///
/// The activation is not the end of the hand-off: it starts the
/// guard (see guard_on_event), which watches the landing for up
/// to GUARD_WINDOW_MS from this thread's message loop and
/// re-asserts the target when something takes the foreground
/// without the user's input behind it. The old design watched
/// the landing from inside this function for about 200 ms —
/// which also blocked this thread's loop — and the real-machine
/// log showed the foreground being taken seconds after that
/// watch ended, with no input at all. If the initial attempt
/// did not land, one settle re-assert runs here, before the
/// guard starts, exactly as that old watch did; everything
/// after it goes through the guard's one reaction rule. Every
/// step is logged (app log + tray-debug.txt, through
/// tray_debug).
#[cfg(windows)]
fn perform_handoff(
    shared: &TrayShared,
    tray_hwnd: windows_sys::Win32::Foundation::HWND,
) {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsWindowVisible, SetTimer,
    };

    let logger = &shared.logger;
    let channel = &shared.channel;
    let pending = channel
        .pending_handoff
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    let Some(pending) = pending else {
        tray_debug(logger, "tray: handoff: skipped (no pending hand-off recorded)");
        return;
    };
    // The snapshot carried the pin out of the channel; clear the
    // channel's copy so it is used exactly once.
    if let Ok(mut pin) = channel.pinned_target.lock() {
        *pin = None;
    }
    let candidates = handoff_candidates(pending.pinned, &pending.history);
    if candidates.is_empty() {
        tray_debug(
            logger,
            "tray: handoff: skipped (no foreign window remembered); the OS default applies",
        );
        return;
    }
    let main = channel.main_hwnd.load(std::sync::atomic::Ordering::SeqCst);
    if main == 0 {
        tray_debug(logger, "tray: handoff: skipped (main window handle unknown)");
        return;
    }
    // The hide was decided in the app's frame and lands when that
    // frame drains; this message can be processed before that, so
    // wait for the window to actually become invisible first.
    let started = Instant::now();
    let mut hidden = false;
    for _ in 0..100 {
        if unsafe { IsWindowVisible(main as HWND) } == 0 {
            hidden = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    tray_debug(
        logger,
        &format!(
            "tray: handoff: hide observed={hidden} after {} ms",
            started.elapsed().as_millis()
        ),
    );
    if !hidden {
        tray_debug(logger, "tray: handoff: outcome=window-still-visible");
        return;
    }
    // The first candidate that still exists AND still passes
    // the eligibility test is the target (see pick_live_target).
    let Some((target, target_desc)) = pick_live_target(&candidates, logger, "handoff") else {
        tray_debug(logger, "tray: handoff: outcome=no-live-target");
        return;
    };
    let attempt = raise_foreground(target as HWND);
    let mut now = unsafe { GetForegroundWindow() } as usize;
    tray_debug(
        logger,
        &format!(
            "tray: handoff: attempt: target=0x{target:X} title=\"{}\" class=\"{}\" topped={} set={} route={} attached_set={} foreground_now=0x{now:X}",
            target_desc.title,
            target_desc.class_name,
            attempt.topped,
            attempt.set_result,
            attempt.route,
            attempt.attached_set
        ),
    );
    // The settle re-assert, folded into the guard as its first
    // phase: if the initial attempt did not leave the target in
    // the foreground, assert it once more now, before the guard
    // starts — the old in-line settle watch did exactly this
    // when it saw the foreground elsewhere. It counts as the
    // guard's first re-assert, and it is not run through the
    // reaction rule: there is no switch to judge yet, only a
    // landing that has not happened.
    let mut reasserts = 0;
    if now != target {
        let settle = raise_foreground(target as HWND);
        reasserts = 1;
        now = unsafe { GetForegroundWindow() } as usize;
        tray_debug(
            logger,
            &format!(
                "tray: guard: reassert 1 at +0 ms: target=0x{target:X} topped={} set={} route={} attached_set={} foreground_now=0x{now:X}",
                settle.topped, settle.set_result, settle.route, settle.attached_set
            ),
        );
    }
    // The guard starts here and runs from this thread's message
    // loop (hook events, plus the timer below for the deadline),
    // so this function returns and the loop pumps again. A guard
    // cannot still be running in practice — a new hide requires
    // the window to have been shown again, which ends a guard —
    // but a leftover is ended loudly rather than overwritten
    // silently.
    if let Ok(mut guard) = shared.guard.lock() {
        if let Some(old) = guard.active.take() {
            let elapsed = unsafe { GetTickCount() }.wrapping_sub(old.started_tick);
            tray_debug(
                logger,
                &format!(
                    "tray: guard: end: outcome=superseded-by-new-handoff target=0x{:X} foreground_now=0x{now:X} reasserts={} elapsed={elapsed} ms",
                    old.target, old.reasserts
                ),
            );
        }
        guard.events.clear();
        guard.active = Some(HandoffGuard {
            target,
            target_title: target_desc.title.clone(),
            target_class: target_desc.class_name.clone(),
            started_tick: unsafe { GetTickCount() },
            reasserts,
            last_foreground: now,
        });
    }
    let timer = unsafe { SetTimer(tray_hwnd, GUARD_TIMER_ID, GUARD_TIMER_MS, None) };
    tray_debug(
        logger,
        &format!(
            "tray: guard: started: target=0x{target:X} title=\"{}\" class=\"{}\" window={} ms",
            target_desc.title, target_desc.class_name, GUARD_WINDOW_MS
        ),
    );
    if timer == 0 {
        tray_debug(
            logger,
            "tray: guard: the deadline timer failed to start; the guard ends only on a foreground event",
        );
    }
}

/// The root owner window of a window, the same normalization
/// the foreground history applies: an owned dialog that takes
/// the foreground stands for the window that owns it, so the
/// guard compares root windows against the hand-off target.
#[cfg(windows)]
fn root_owner(hwnd: usize) -> usize {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOTOWNER};

    if hwnd == 0 {
        return 0;
    }
    let root = unsafe { GetAncestor(hwnd as HWND, GA_ROOTOWNER) };
    if root.is_null() {
        hwnd
    } else {
        root as usize
    }
}

/// The gap between a foreground switch and the last user input
/// before it, in milliseconds — the guard's test for "the user
/// did this himself". Both readings are tick counts: the hook's
/// event time and GetLastInputInfo's dwTime. Input that came
/// after the switch (the gap would be negative) reads as no
/// gap: the user is active now, and the guard yields to him the
/// same way. A failed read counts as no recent input at all;
/// the call only fails on a wrong struct size, which the
/// constant size here rules out in practice.
#[cfg(windows)]
fn input_delta_ms(event_tick: u32) -> u32 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return u32::MAX;
    }
    let delta = event_tick.wrapping_sub(info.dwTime) as i32;
    if delta < 0 {
        0
    } else {
        delta as u32
    }
}

/// Runs the guard reactions for the foreground switches the
/// hook callback queued (see MSG_TRAY_GUARD_CHECK). Events are
/// taken one at a time, in the order the OS reported them; a
/// reaction can end the guard, after which the rest of the
/// queue is moot and dropped.
#[cfg(windows)]
fn process_guard_events(
    shared: &TrayShared,
    tray_hwnd: windows_sys::Win32::Foundation::HWND,
) {
    loop {
        let event = {
            let Ok(mut guard) = shared.guard.lock() else {
                return;
            };
            if guard.active.is_none() {
                guard.events.clear();
                return;
            }
            guard.events.pop_front()
        };
        let Some((fg, event_tick)) = event else {
            return;
        };
        guard_on_event(shared, tray_hwnd, fg, event_tick);
    }
}

/// One foreground switch under the guard, judged by the one
/// reaction rule (guard_reaction) and acted on here, in the
/// window proc: logged with its time since the hand-off, the
/// window's identity and the input gap, then kept, re-asserted
/// against, or taken as the guard's end. Switches from before
/// the hand-off landed are the world the initial attempt
/// already answered — they queue while perform_handoff is
/// still running, because the hook's delivery waits for this
/// thread's loop — so they are logged as superseded and change
/// nothing.
#[cfg(windows)]
fn guard_on_event(
    shared: &TrayShared,
    tray_hwnd: windows_sys::Win32::Foundation::HWND,
    fg: usize,
    event_tick: u32,
) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindowVisible};

    let logger = &shared.logger;
    let (target, started_tick, reasserts) = {
        let Ok(guard) = shared.guard.lock() else {
            return;
        };
        let Some(active) = guard.active.as_ref() else {
            return;
        };
        (active.target, active.started_tick, active.reasserts)
    };
    let rel = event_tick.wrapping_sub(started_tick) as i32;
    let desc = describe_window(fg);
    if rel < 0 {
        tray_debug(
            logger,
            &format!(
                "tray: guard: event {rel} ms: foreground=0x{fg:X} title=\"{}\" class=\"{}\" process=\"{}\" decision=superseded-by-handoff",
                desc.title, desc.class_name, desc.process_name
            ),
        );
        return;
    }
    let rel = rel as u32;
    let main = shared
        .channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    let root = root_owner(fg);
    let is_target = fg == target || root == target;
    let main_shown = main != 0
        && (fg == main || root == main || unsafe { IsWindowVisible(main as HWND) } != 0);
    let delta = input_delta_ms(event_tick);
    let reaction = guard_reaction(is_target, main_shown, delta, reasserts);
    let decision = match reaction {
        GuardReaction::Keep => "keep",
        GuardReaction::Reassert => "reassert",
        GuardReaction::EndUser => "end-user",
        GuardReaction::EndShown => "end-shown",
        GuardReaction::EndCap => "end-cap",
    };
    tray_debug(
        logger,
        &format!(
            "tray: guard: event +{rel} ms: foreground=0x{fg:X} title=\"{}\" class=\"{}\" process=\"{}\" input_delta={delta} ms decision={decision}",
            desc.title, desc.class_name, desc.process_name
        ),
    );
    if let Ok(mut guard) = shared.guard.lock() {
        if let Some(active) = guard.active.as_mut() {
            active.last_foreground = fg;
        }
    }
    match reaction {
        GuardReaction::Keep => {}
        GuardReaction::Reassert => {
            let count = {
                let Ok(mut guard) = shared.guard.lock() else {
                    return;
                };
                let Some(active) = guard.active.as_mut() else {
                    return;
                };
                active.reasserts += 1;
                active.reasserts
            };
            let attempt = raise_foreground(target as HWND);
            let now = unsafe { GetForegroundWindow() } as usize;
            tray_debug(
                logger,
                &format!(
                    "tray: guard: reassert {count} at +{rel} ms: target=0x{target:X} topped={} set={} route={} attached_set={} foreground_now=0x{now:X}",
                    attempt.topped, attempt.set_result, attempt.route, attempt.attached_set
                ),
            );
            if let Ok(mut guard) = shared.guard.lock() {
                if let Some(active) = guard.active.as_mut() {
                    active.last_foreground = now;
                }
            }
        }
        GuardReaction::EndUser => {
            end_guard(shared, tray_hwnd, "user-took-over", fg);
        }
        GuardReaction::EndShown => {
            end_guard(shared, tray_hwnd, "aborted-window-shown", fg);
        }
        GuardReaction::EndCap => {
            let outcome = format!(
                "taken-by-0x{fg:X} title=\"{}\" class=\"{}\" process=\"{}\"",
                desc.title, desc.class_name, desc.process_name
            );
            end_guard(shared, tray_hwnd, &outcome, fg);
        }
    }
}

/// The guard's clock (GUARD_TIMER_MS while a guard runs):
/// notices the main window coming back even when that produced
/// no foreground switch of its own, runs a foreground change
/// the hook has not delivered yet through the same reaction
/// path as a hook event, and enforces the deadline — at
/// GUARD_WINDOW_MS the guard ends, held if the target still
/// has the foreground, taken-by whoever has it otherwise.
#[cfg(windows)]
fn guard_on_timer(
    shared: &TrayShared,
    tray_hwnd: windows_sys::Win32::Foundation::HWND,
) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsWindowVisible, KillTimer,
    };

    let (target, started_tick, last_foreground) = {
        let Ok(guard) = shared.guard.lock() else {
            return;
        };
        let Some(active) = guard.active.as_ref() else {
            // No guard: a leftover tick (the guard ended between
            // ticks) — stop the timer and go.
            unsafe { KillTimer(tray_hwnd, GUARD_TIMER_ID) };
            return;
        };
        (active.target, active.started_tick, active.last_foreground)
    };
    let main = shared
        .channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    if main != 0 && unsafe { IsWindowVisible(main as HWND) } != 0 {
        let now = unsafe { GetForegroundWindow() } as usize;
        end_guard(shared, tray_hwnd, "aborted-window-shown", now);
        return;
    }
    let now_tick = unsafe { GetTickCount() };
    let now_fg = unsafe { GetForegroundWindow() } as usize;
    if now_fg != last_foreground {
        guard_on_event(shared, tray_hwnd, now_fg, now_tick);
    }
    // The event may have ended the guard; the deadline applies
    // only to one still running.
    let still_active = shared
        .guard
        .lock()
        .map(|guard| guard.active.is_some())
        .unwrap_or(false);
    if still_active && now_tick.wrapping_sub(started_tick) >= GUARD_WINDOW_MS {
        let fg_now = unsafe { GetForegroundWindow() } as usize;
        if fg_now == target || root_owner(fg_now) == target {
            end_guard(shared, tray_hwnd, "held", fg_now);
        } else {
            let desc = describe_window(fg_now);
            let outcome = format!(
                "taken-by-0x{fg_now:X} title=\"{}\" class=\"{}\" process=\"{}\"",
                desc.title, desc.class_name, desc.process_name
            );
            end_guard(shared, tray_hwnd, &outcome, fg_now);
        }
    }
}

/// Ends the guard: takes the state out, stops the deadline
/// timer, and logs the final state — the outcome, the target,
/// the foreground at the end, how many re-asserts were spent,
/// and how long the guard ran. `outcome` carries the taker's
/// identity for taken-by-* (the caller formats it; it has the
/// window's description at hand).
#[cfg(windows)]
fn end_guard(
    shared: &TrayShared,
    tray_hwnd: windows_sys::Win32::Foundation::HWND,
    outcome: &str,
    foreground_now: usize,
) {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::WindowsAndMessaging::KillTimer;

    let taken = {
        let Ok(mut guard) = shared.guard.lock() else {
            return;
        };
        guard.events.clear();
        guard.active.take()
    };
    unsafe { KillTimer(tray_hwnd, GUARD_TIMER_ID) };
    let Some(active) = taken else {
        return;
    };
    let elapsed = unsafe { GetTickCount() }.wrapping_sub(active.started_tick);
    tray_debug(
        &shared.logger,
        &format!(
            "tray: guard: end: outcome={outcome} target=0x{:X} title=\"{}\" class=\"{}\" foreground_now=0x{foreground_now:X} reasserts={} elapsed={elapsed} ms",
            active.target, active.target_title, active.target_class, active.reasserts
        ),
    );
}

/// Wakes the main window for a tray Exit with plain Win32 calls,
/// which work whether or not the window is currently hidden —
/// unlike a repaint request, which a hidden window never turns
/// into a frame (see the module comment). WM_CLOSE is posted first
/// (the same message the title-bar close button sends, so eframe
/// queues its close event through the OS path), and ShowWindow is
/// the wake: once visible, the window paints, frames run, and the
/// app's poll latches the exit and lets the close through. The
/// brief appearance of the window before it closes is the cost of
/// that guarantee, and the show cannot be dropped to avoid it:
/// the CloseRequested a posted WM_CLOSE produces only schedules
/// a repaint (eframe's request_repaint_of ends in
/// window.request_redraw), and a repaint on an invisible window
/// paints nothing and runs no pass, so without the show the
/// exit would never be observed at all. This plain form is the
/// wake for an exit with the window up, and the fallback for
/// the hidden exit's no-flash wake (see exit_from_hidden); the
/// synchronous ShowWindow in it is exactly the call the fix36
/// exit died inside when the hidden path still used it as the
/// primary wake, which is why the hidden path now shows the
/// window asynchronously and off-screen instead.
#[cfg(windows)]
fn wake_main_window(shared: &TrayShared) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PostMessageW, ShowWindow, SW_SHOW, WM_CLOSE,
    };

    let hwnd = shared
        .channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    if hwnd == 0 {
        // The app publishes the handle on its first frame, so this
        // can only happen if the tray is used before that — leave
        // the flag set (the app polls it whenever a frame does run)
        // and fall back to the repaint request.
        tray_debug(
            &shared.logger,
            "tray: wake: main window handle unknown; repaint requested only",
        );
        shared.ctx.request_repaint();
        return;
    }
    let hwnd = hwnd as HWND;
    unsafe {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
        ShowWindow(hwnd, SW_SHOW);
    }
    tray_debug(
        &shared.logger,
        &format!("tray: wake: WM_CLOSE posted, window shown: main window 0x{:X}", hwnd as usize),
    );
    shared.ctx.request_repaint();
}

/// Shows the tray context menu at the callback's anchor point and
/// returns the picked command id.
#[cfg(windows)]
fn show_tray_menu(
    hwnd: windows_sys::Win32::Foundation::HWND,
    x: i32,
    y: i32,
) -> Option<usize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, SetForegroundWindow, TrackPopupMenu,
        MF_STRING, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return None;
    }
    let show_text = wide(crate::i18n::t("tray.show"));
    let exit_text = wide(crate::i18n::t("tray.exit"));
    unsafe {
        AppendMenuW(menu, MF_STRING, MENU_SHOW, show_text.as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_EXIT, exit_text.as_ptr());
        SetForegroundWindow(hwnd);
    }
    let picked = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            x,
            y,
            0,
            hwnd,
            std::ptr::null(),
        )
    };
    unsafe {
        // Recommended by the notification-icon guidance so the menu
        // dismisses correctly on the next click elsewhere.
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
            hwnd,
            0, // WM_NULL
            0,
            0,
        );
        DestroyMenu(menu);
    }
    if picked == 0 {
        None
    } else {
        Some(picked as usize)
    }
}

#[cfg(windows)]
fn add_tray_icon(
    hwnd: windows_sys::Win32::Foundation::HWND,
    icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON,
    logger: Option<&crate::logger::Logger>,
    what: &str,
) -> bool {
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIM_ADD, NIM_SETVERSION, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP,
        NIF_TIP, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
    };

    // The shell reads cbSize to know how much of the struct it may
    // read; it must stay the full current SDK size (976 bytes for the
    // wide struct with guidItem and hBalloonIcon).
    const _: () = assert!(std::mem::size_of::<NOTIFYICONDATAW>() == 976);

    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_UID;
    // NIF_SHOWTIP: under behavior version 4 the standard tooltip is
    // suppressed unless this flag asks for it.
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = TRAY_CALLBACK;
    data.hIcon = icon;
    let tip: Vec<u16> = "VRC Ignition".encode_utf16().collect();
    let count = tip.len().min(data.szTip.len() - 1);
    data.szTip[..count].copy_from_slice(&tip[..count]);
    if unsafe { Shell_NotifyIconW(NIM_ADD, &mut data) } == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if let Some(logger) = logger {
            tray_debug(logger, &format!("tray: {what}: NIM_ADD failed (error {err})"));
        }
        return false;
    }
    // Pin the behavior version so the callback layout is meant to be
    // the one tray_wnd_proc decodes, not whatever the shell default
    // is. A failed version call counts as a failed registration:
    // the decoder accepts the legacy layout too, but a pin that
    // silently did not take is exactly what the diagnostics exist
    // to surface, and clicks must not depend on an unknown layout.
    let mut version: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    version.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    version.hWnd = hwnd;
    version.uID = TRAY_UID;
    version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &mut version) } == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if let Some(logger) = logger {
            tray_debug(
                logger,
                &format!("tray: {what}: NIM_ADD ok, NIM_SETVERSION failed (error {err})"),
            );
        }
        // The add already created the icon; remove it again, or
        // the shell keeps a ghost icon — no window and no icon
        // handle behind it — until the user hovers over it. The
        // callers' cleanup destroys the window and the icon
        // handle, neither of which reaches the shell's copy.
        remove_tray_icon(hwnd);
        return false;
    }
    if let Some(logger) = logger {
        tray_debug(
            logger,
            &format!("tray: {what}: NIM_ADD ok, NIM_SETVERSION ok (version 4)"),
        );
    }
    true
}

#[cfg(windows)]
fn remove_tray_icon(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIM_DELETE, NOTIFYICONDATAW};

    // Deleting only needs the window handle and id; no icon is built.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_UID;
    unsafe { Shell_NotifyIconW(NIM_DELETE, &mut data) };
}

/// A small generated icon: a green square with six white dots, echoing
/// the grip handle in the app list. Built at runtime so the exe needs
/// no icon resource; a real icon can replace this later.
#[cfg(windows)]
fn create_app_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

    const SIZE: i32 = 32;
    // BGRA pixels. Transparent outside the rounded square.
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    // 1-bpp mask rows, padded to a 16-bit boundary (32 px = 4 bytes).
    let mut mask = vec![0u8; (SIZE * 4) as usize];
    let set_transparent = |mask: &mut Vec<u8>, x: i32, y: i32| {
        let idx = (y * 4 + x / 8) as usize;
        mask[idx] |= 0x80 >> (x % 8);
    };
    for y in 0..SIZE {
        for x in 0..SIZE {
            let in_square = (2..SIZE - 2).contains(&x) && (2..SIZE - 2).contains(&y);
            let corner_cut = (x < 5 && y < 5 && (5 - x) + (5 - y) > 6)
                || (x > SIZE - 6 && y < 5 && (x - (SIZE - 6)) + (5 - y) > 6)
                || (x < 5 && y > SIZE - 6 && (5 - x) + (y - (SIZE - 6)) > 6)
                || (x > SIZE - 6 && y > SIZE - 6 && (x - (SIZE - 6)) + (y - (SIZE - 6)) > 6);
            let i = ((y * SIZE + x) * 4) as usize;
            if !in_square || corner_cut {
                set_transparent(&mut mask, x, y);
                continue;
            }
            // Green background (BGRA).
            pixels[i] = 120;
            pixels[i + 1] = 200;
            pixels[i + 2] = 80;
            pixels[i + 3] = 255;
            // Six white dots in two columns and three rows.
            for cx in [11_i32, 20] {
                for cy in [9_i32, 15, 21] {
                    let dx = x - cx;
                    let dy = y - cy;
                    if dx * dx + dy * dy <= 4 {
                        pixels[i] = 255;
                        pixels[i + 1] = 255;
                        pixels[i + 2] = 255;
                    }
                }
            }
        }
    }

    let color = unsafe {
        CreateBitmap(
            SIZE,
            SIZE,
            1,
            32,
            pixels.as_ptr().cast(),
        )
    };
    if color.is_null() {
        return std::ptr::null_mut();
    }
    let mask_bitmap = unsafe { CreateBitmap(SIZE, SIZE, 1, 1, mask.as_ptr().cast()) };
    if mask_bitmap.is_null() {
        unsafe { DeleteObject(color) };
        return std::ptr::null_mut();
    }
    let mut info: ICONINFO = unsafe { std::mem::zeroed() };
    info.fIcon = 1;
    info.hbmMask = mask_bitmap;
    info.hbmColor = color;
    let icon = unsafe { CreateIconIndirect(&info) };
    unsafe {
        DeleteObject(color);
        DeleteObject(mask_bitmap);
    }
    icon
}

#[cfg(test)]
mod tests {
    use super::{
        activation_code, activation_fallback_needed, activation_from_code, activation_outcome,
        decode_tray_callback, exit_wake, guard_reaction, handoff_candidates,
        in_frame_focus_needed, is_foreign_foreground, judge_foreground, select_handoff_target,
        preferred_handoff_candidate, tray_anchor, tray_event, tray_menu_action,
        we_hold_foreground, ActivationOutcome, ExitWake, ForegroundFacts, ForegroundHistory,
        ForegroundReject, GuardReaction, PendingHandoff, TrayChannel, TrayIntent, TrayMenuAction,
        ACTIVATION_NONE, EXIT_LATCH_WAIT_MS, FOREGROUND_CLASS_DENYLIST, FOREGROUND_HISTORY_CAP,
        GUARD_FRESH_INPUT_MS, GUARD_MAX_REASSERTS, MENU_EXIT, MENU_SHOW, WS_EX_APPWINDOW,
        WS_EX_TOOLWINDOW,
    };
    use std::sync::atomic::Ordering;

    #[test]
    fn tray_channel_flags_latch_and_the_handle_publishes() {
        // The delivery design in one test: the tray side only ever
        // sets flags and reads the published handle; the app side
        // consumes them. Nothing here may start set.
        let channel = TrayChannel::new();
        assert!(!channel.show_requested.load(Ordering::SeqCst));
        assert!(!channel.exit_requested.load(Ordering::SeqCst));
        assert_eq!(
            channel.show_activation.load(Ordering::SeqCst),
            ACTIVATION_NONE
        );
        assert_eq!(channel.main_hwnd.load(Ordering::SeqCst), 0);
        assert_eq!(channel.tray_hwnd.load(Ordering::SeqCst), 0);
        assert!(channel
            .foreground_history
            .lock()
            .unwrap()
            .entries()
            .is_empty());
        assert!(channel.pinned_target.lock().unwrap().is_none());
        assert!(channel.pending_handoff.lock().unwrap().is_none());
        assert!(!channel.exit_latched.load(Ordering::SeqCst));
        // The foreground-event diagnostics start off: the lines
        // name other apps' windows, so the config's hidden switch
        // (copied here by the app at startup) is the only way in.
        assert!(!channel.log_foreground_events.load(Ordering::SeqCst));
        channel.log_foreground_events.store(true, Ordering::SeqCst);
        assert!(channel.log_foreground_events.load(Ordering::SeqCst));
        channel.show_requested.store(true, Ordering::SeqCst);
        channel.exit_requested.store(true, Ordering::SeqCst);
        channel.show_activation.store(
            activation_code(ActivationOutcome::Foreground),
            Ordering::SeqCst,
        );
        channel.main_hwnd.store(0x1234, Ordering::SeqCst);
        channel.tray_hwnd.store(0x5678, Ordering::SeqCst);
        channel
            .foreground_history
            .lock()
            .unwrap()
            .record(0x9ABC);
        *channel.pinned_target.lock().unwrap() = Some(0x9ABC);
        *channel.pending_handoff.lock().unwrap() = Some(PendingHandoff {
            pinned: Some(0x9ABC),
            history: vec![0x9ABC],
        });
        assert!(channel.show_requested.swap(false, Ordering::SeqCst));
        assert!(!channel.show_requested.load(Ordering::SeqCst));
        assert!(channel.exit_requested.load(Ordering::SeqCst));
        assert_eq!(
            activation_from_code(channel.show_activation.load(Ordering::SeqCst)),
            ActivationOutcome::Foreground
        );
        assert_eq!(channel.main_hwnd.load(Ordering::SeqCst), 0x1234);
        assert_eq!(channel.tray_hwnd.load(Ordering::SeqCst), 0x5678);
        assert_eq!(
            channel.foreground_history.lock().unwrap().snapshot(),
            vec![0x9ABC]
        );
        assert_eq!(
            *channel.pinned_target.lock().unwrap(),
            Some(0x9ABC)
        );
        // The tray thread takes the pending snapshot exactly once.
        assert_eq!(
            channel.pending_handoff.lock().unwrap().take(),
            Some(PendingHandoff {
                pinned: Some(0x9ABC),
                history: vec![0x9ABC],
            })
        );
        assert!(channel.pending_handoff.lock().unwrap().is_none());
        // The exit wake's verification flag: the app sets it in
        // the frame that latches a tray Exit; the tray thread
        // only ever reads it. Nothing in the app waits on it —
        // a one-way flag is the whole contract, after the fix36
        // round trip deadlocked.
        channel.exit_latched.store(true, Ordering::SeqCst);
        assert!(channel.exit_latched.load(Ordering::SeqCst));
        // The latch wait bound is part of the exit contract:
        // generous for one frame after the wake, short enough
        // that the fallback to the plain show is never far away.
        assert_eq!(EXIT_LATCH_WAIT_MS, 1_000);
    }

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
    fn foreign_foreground_excludes_null_and_both_of_ours() {
        // The tracking filter: only a real window that is neither
        // the main window nor the hidden tray window may be
        // remembered as the hand-off target.
        let (main, tray, other) = (0x100, 0x200, 0x300);
        assert!(is_foreign_foreground(other, main, tray));
        assert!(!is_foreign_foreground(0, main, tray));
        assert!(!is_foreign_foreground(main, main, tray));
        assert!(!is_foreign_foreground(tray, main, tray));
        // An unknown tray handle (0, not published yet) excludes
        // nothing beyond null itself.
        assert!(is_foreign_foreground(other, main, 0));
        assert!(is_foreign_foreground(tray, main, 0));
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
        assert_eq!(
            judge_foreground(&facts),
            Err(ForegroundReject::OurProcess)
        );
        // The process check outranks the rest of the table.
        facts.visible = false;
        facts.cloaked = true;
        assert_eq!(
            judge_foreground(&facts),
            Err(ForegroundReject::OurProcess)
        );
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
        assert_eq!(
            judge_foreground(&facts),
            Err(ForegroundReject::NotVisible)
        );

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
    fn select_handoff_target_prefers_the_pin_then_falls_back() {
        let history = [0x100, 0x200, 0x300];
        // A valid pin wins over the history head.
        assert_eq!(
            select_handoff_target(Some(0x50), &history, |_| true),
            Some(0x50)
        );
        // A pin that no longer validates (closed, or cloaked
        // since the pin) falls back to the newest valid history
        // entry.
        assert_eq!(
            select_handoff_target(Some(0x50), &history, |hwnd| hwnd != 0x50),
            Some(0x100)
        );
        assert_eq!(
            select_handoff_target(Some(0x50), &history, |hwnd| hwnd == 0x300),
            Some(0x300)
        );
        // No pin: the history alone decides.
        assert_eq!(select_handoff_target(None, &history, |_| true), Some(0x100));
        // Nothing valid, or nothing remembered: no hand-off.
        assert_eq!(select_handoff_target(Some(0x50), &history, |_| false), None);
        assert_eq!(select_handoff_target(None, &[], |_| true), None);
    }

    #[test]
    fn guard_keeps_watching_while_the_target_holds() {
        // The target in the foreground is the state the guard
        // exists to protect: nothing about it ends or spends
        // anything — not even a spent cap or a fresh-input
        // reading (the user clicking the target window itself
        // is not a theft).
        assert_eq!(
            guard_reaction(true, false, 10_000, 0),
            GuardReaction::Keep
        );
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
        assert_eq!(
            guard_reaction(false, true, 0, 0),
            GuardReaction::EndShown
        );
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
        assert_eq!(activation_outcome(true, false), ActivationOutcome::Foreground);
        assert_eq!(activation_outcome(false, true), ActivationOutcome::Foreground);
        assert_eq!(activation_outcome(true, true), ActivationOutcome::Foreground);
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
        assert_eq!(activation_from_code(ACTIVATION_NONE), ActivationOutcome::NoWindow);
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
