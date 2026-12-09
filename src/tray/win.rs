//! The Windows tray thread and its Win32 calls: the hidden
//! top-level window, the icon, the foreground hook, activation,
//! the foreground hand-off, and the hidden-exit wake. Decisions
//! live in logic.rs and foreground.rs; this file gathers facts
//! and carries the decisions out.

use std::sync::Arc;
use std::thread::JoinHandle;

use super::foreground::*;
use super::logic::*;
use super::{PendingHandoff, TrayChannel};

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
#[cfg(windows)]
pub(crate) fn request_foreground_handoff(channel: &TrayChannel) {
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
        return;
    }

    let pinned = channel.pinned_target.lock().map(|pin| *pin).unwrap_or(None);
    let history = channel
        .foreground_history
        .lock()
        .map(|history| history.snapshot())
        .unwrap_or_default();
    if let Ok(mut pending) = channel.pending_handoff.lock() {
        *pending = Some(PendingHandoff { pinned, history });
    }
    let tray = channel.tray_hwnd.load(std::sync::atomic::Ordering::SeqCst);
    if tray == 0 {
        // The hide decision required a live tray, so the handle
        // is published by now; if it is somehow not, the pending
        // snapshot stays in the channel and no hand-off runs.
        return;
    }
    unsafe { PostMessageW(tray as HWND, MSG_TRAY_HANDOFF, 0, 0) };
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
    // A tray spawned for a background phase has no context at all;
    // its Show/Exit only set the channel flags the background loop
    // polls. Behind a lock because the app clears it when a
    // background phase starts (MSG_TRAY_RELEASE_CTX): a retained
    // context would keep the first window's font atlas and widget
    // state allocated for the process's whole life.
    ctx: std::sync::Mutex<Option<eframe::egui::Context>>,
    channel: Arc<TrayChannel>,
    // Tray failures (a failed registration, a failed hook
    // install) are pushed here.
    logger: crate::logger::Logger,
    // The post-hand-off foreground guard (see HandoffGuard). Both
    // writers — the hook callback, which queues events, and the
    // window proc, which runs the reactions and the deadline —
    // reach it through here, and both run on the tray thread.
    guard: std::sync::Mutex<GuardShared>,
    // The foreground hook's handle (HWINEVENTHOOK as usize, 0
    // while none is installed), behind a lock because the
    // install can happen after the thread starts: a tray
    // spawned without a window context skips it at spawn and
    // installs it when the app reports a window
    // (MSG_TRAY_WINDOW_AVAILABLE). Only the tray thread touches
    // it — at spawn, in the window proc, and at teardown.
    fg_hook: std::sync::Mutex<usize>,
}

#[cfg(windows)]
impl TrayShared {
    fn request_repaint(&self) {
        if let Ok(guard) = self.ctx.lock() {
            if let Some(ctx) = &*guard {
                ctx.request_repaint();
            }
        }
    }

    fn has_ctx(&self) -> bool {
        self.ctx.lock().is_ok_and(|guard| guard.is_some())
    }

    fn release_ctx(&self) {
        if let Ok(mut guard) = self.ctx.lock() {
            *guard = None;
        }
    }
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
    started_tick: u32,
    reasserts: u32,
    last_foreground: usize,
}

#[cfg(windows)]
impl TrayIcon {
    pub fn spawn(
        ctx: Option<eframe::egui::Context>,
        channel: Arc<TrayChannel>,
        logger: crate::logger::Logger,
    ) -> Option<Self> {
        Self::spawn_inner(ctx, channel, logger)
    }

    fn spawn_inner(
        ctx: Option<eframe::egui::Context>,
        channel: Arc<TrayChannel>,
        logger: crate::logger::Logger,
    ) -> Option<Self> {
        use std::sync::mpsc;

        let (ready_tx, ready_rx) = mpsc::channel::<usize>();
        // A previous tray's registration report must not carry
        // into this spawn: the new thread sets the flag only when
        // its own registration actually lands, and until then the
        // tray reads as unavailable.
        channel
            .icon_registered
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let shared = Box::new(TrayShared {
            ctx: std::sync::Mutex::new(ctx),
            channel,
            logger,
            guard: std::sync::Mutex::new(GuardShared::default()),
            fg_hook: std::sync::Mutex::new(0),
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
            Shell_NotifyIconW, NIF_INFO, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW,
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

    /// Asks the tray thread to drop the window context it
    /// retained, because a background phase is starting and the
    /// context's allocations should go with the window. Posted,
    /// not called through: the TrayShared lives on the tray
    /// thread. Losing the message costs nothing but the release
    /// itself — the Win32 wake carries Show/Exit either way.
    pub fn release_ctx(&self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

        unsafe {
            PostMessageW(
                self.hwnd as windows_sys::Win32::Foundation::HWND,
                MSG_TRAY_RELEASE_CTX,
                0,
                0,
            )
        };
    }

    /// Tells the tray thread that a window now exists, for a
    /// tray spawned without one (a --headless start): the tray
    /// installs the foreground hook it skipped at spawn. Posted,
    /// not called through, for the same reason as release_ctx;
    /// losing the message costs the hook, and with it the focus
    /// hand-off after a hide — the Win32 wake is unaffected.
    pub fn notify_window_available(&self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

        unsafe {
            PostMessageW(
                self.hwnd as windows_sys::Win32::Foundation::HWND,
                MSG_TRAY_WINDOW_AVAILABLE,
                0,
                0,
            )
        };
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
/// and destroys it when it ends. At teardown the thread clears the
/// static only while it still names its own icon (a restarted tray
/// may already have published its own — see the teardown in
/// tray_thread).
#[cfg(windows)]
static TRAY_ICON_HANDLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The shared state the foreground event hook's callback reads,
/// as a raw pointer (the same Box the tray window's GWLP_USERDATA
/// holds). The callback is a plain function with no context of
/// its own, so the tray thread publishes the pointer here before
/// installing the hook and clears it after removing the hook —
/// only while the value is still its own pointer, so a restarted
/// tray's registration is never cleared by its predecessor's
/// teardown; the Box outlives both (it is dropped after the
/// message loop ends, which is after the unhook).
#[cfg(windows)]
static FOREGROUND_HOOK_SHARED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// A foreground window gathered for judgment: the window
/// normalized to its root owner (an owned dialog or popup is
/// judged — and recorded — as the window that owns it, per the
/// reviewers), and the facts judge_foreground decides on.
#[cfg(windows)]
struct GatheredForeground {
    root: usize,
    facts: ForegroundFacts,
}

/// The window's class name, exactly as GetClassNameW reports it.
#[cfg(windows)]
fn window_class_name(hwnd: windows_sys::Win32::Foundation::HWND) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;

    let mut class_buf = vec![0u16; 256];
    let class_len = unsafe { GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32) };
    if class_len > 0 {
        String::from_utf16_lossy(&class_buf[..class_len as usize])
    } else {
        String::new()
    }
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
    let root = if root_hwnd.is_null() { raw } else { root_hwnd };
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
    let facts = ForegroundFacts {
        pid_is_ours: pid != 0 && pid == unsafe { GetCurrentProcessId() },
        class_name: window_class_name(root),
        visible: unsafe { IsWindowVisible(root) } != 0,
        cloaked: cloaked != 0,
        has_owner: unsafe { GetWindow(root, GW_OWNER) } != std::ptr::null_mut(),
        ex_style: unsafe { GetWindowLongW(root, GWL_EXSTYLE) } as u32,
    };
    GatheredForeground {
        root: root as usize,
        facts,
    }
}

/// The foreground window captured in main(), before the app
/// window existed: the window the user was on when the process
/// started. 0 = nothing captured (no foreground window, or it
/// belonged to this process — impossible before the window
/// exists, but the check costs nothing).
#[cfg(windows)]
static STARTUP_FOREGROUND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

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
/// spawns.
#[cfg(windows)]
pub(crate) fn seed_startup_foreground(channel: &TrayChannel) {
    let fg = STARTUP_FOREGROUND.load(std::sync::atomic::Ordering::SeqCst);
    if fg == 0 {
        return;
    }
    let gathered = gather_foreground(fg);
    if judge_foreground(&gathered.facts).is_ok() {
        if let Ok(mut history) = channel.foreground_history.lock() {
            history.record(gathered.root);
        }
    }
}

/// Installs the foreground hook on the tray thread, unless one
/// is already installed, and keeps the handle on the shared
/// state for the teardown. Called at spawn for a tray that
/// starts with a window, and from the window proc when the app
/// reports a window for a tray spawned without one
/// (MSG_TRAY_WINDOW_AVAILABLE): the hook callback itself never
/// reads the window context — the context's presence at spawn
/// was only the signal that a window exists to hand focus back
/// from — so installing it late gives a headless-started tray
/// the same hand-off history as a GUI-started one.
#[cfg(windows)]
fn install_foreground_hook(shared: &TrayShared, shared_ptr: usize) {
    let Ok(mut slot) = shared.fg_hook.lock() else {
        return;
    };
    if *slot != 0 {
        return;
    }
    FOREGROUND_HOOK_SHARED.store(shared_ptr, std::sync::atomic::Ordering::SeqCst);
    let hook = unsafe {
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
    if hook.is_null() {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        shared.logger.push(crate::i18n::tf(
            "log.tray.hook_failed",
            &[("error", &err.to_string())],
        ));
        return;
    }
    *slot = hook as usize;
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
/// its root owner, judged by judge_foreground, and recorded
/// when admitted.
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
            let tray = channel.tray_hwnd.load(std::sync::atomic::Ordering::SeqCst);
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
    let main = channel.main_hwnd.load(std::sync::atomic::Ordering::SeqCst);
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
        return;
    }
    let gathered = gather_foreground(fg);
    if judge_foreground(&gathered.facts).is_ok() {
        if let Ok(mut history) = channel.foreground_history.lock() {
            history.record(gathered.root);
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
/// Posted by the app when a background phase starts: the tray
/// drops the window context it retained (see TrayShared.ctx).
/// The Win32 wake carries Show/Exit delivery from then on, as
/// it does for a tray spawned without a context.
#[cfg(windows)]
const MSG_TRAY_RELEASE_CTX: u32 = 0x8000 + 5; // WM_APP + 5
/// Posted by the app when a window is attached for a tray that
/// was spawned without one (a --headless start): the tray
/// installs the foreground hook it skipped at spawn, so a later
/// hide gets its focus hand-off like a GUI-started tray's.
#[cfg(windows)]
const MSG_TRAY_WINDOW_AVAILABLE: u32 = 0x8000 + 6; // WM_APP + 6
/// The tray window's timer while a hand-off guard runs: it
/// enforces the guard's deadline and polls for changes the
/// hook missed (see guard_on_timer).
#[cfg(windows)]
const GUARD_TIMER_ID: usize = 1;
/// The tray window's one-shot timer for the single retry of a
/// failed TaskbarCreated re-registration (see tray_wnd_proc).
#[cfg(windows)]
const TRAY_REREGISTER_TIMER_ID: usize = 2;
/// How long after a failed re-registration the one retry runs:
/// long enough for a restarting Explorer to be ready to accept
/// icons again, short enough that an icon that stays missing is
/// reported to the app promptly.
#[cfg(windows)]
const TRAY_REREGISTER_DELAY_MS: u32 = 500;
#[cfg(windows)]
const GUARD_TIMER_MS: u32 = 100;
#[cfg(windows)]
const TRAY_UID: u32 = 1;
#[allow(dead_code)] // Used by the Windows menu code; tests cover them everywhere.
#[allow(dead_code)] // Used by the Windows menu code; tests cover them everywhere.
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
    // window exists, so no early broadcast is missed. The registered
    // id is the same for the same name process-wide, so a restarted
    // tray thread stores the identical value again — this static
    // needs no ownership care (unlike the two below).
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;

        let name = crate::platform::wide("TaskbarCreated");
        let id = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        TASKBAR_CREATED_MSG.store(id, std::sync::atomic::Ordering::SeqCst);
    }

    let class_name = crate::platform::wide("VRCIgnitionTrayWindow");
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
        shared.logger.push(crate::i18n::tf(
            "log.tray.window_failed",
            &[("error", &err.to_string())],
        ));
        let _ = ready.send(0);
        // Reclaim the shared state.
        unsafe { drop(Box::from_raw(shared_ptr as *mut TrayShared)) };
        return;
    }

    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
    unsafe {
        SetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */, shared_ptr as isize)
    };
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
    if !add_tray_icon(
        hwnd,
        icon,
        Some(&shared_ref.logger),
        crate::i18n::t("log.tray.context_startup"),
    ) {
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
    // Report the registration to the app before the ready signal:
    // once spawn returns, the availability check may already run.
    shared_ref
        .channel
        .icon_registered
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // Only GUI mode needs foreground history to hand focus back when
    // it hides its window. A tray spawned headless has no app window
    // and skips the hook here — the decision is revisited when the
    // app reports a window (MSG_TRAY_WINDOW_AVAILABLE), so the hook
    // is in place before any hide of that window. A context released
    // later for a background phase does not uninstall it, so a
    // window recreated afterwards still gets its hand-off history.
    if shared_ref.has_ctx() {
        install_foreground_hook(shared_ref, shared_ptr);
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
    let fg_hook = shared_ref.fg_hook.lock().map(|slot| *slot).unwrap_or(0);
    if fg_hook != 0 {
        unsafe {
            windows_sys::Win32::UI::Accessibility::UnhookWinEvent(
                fg_hook as windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK,
            )
        };
    }
    // Clear the process-wide statics only while they still name
    // THIS thread's values. Shutdown does not join this thread
    // (it may sit in the menu's modal loop), so a toggle that
    // restarts the tray can have the next thread's registration
    // published before this thread reaches its teardown; an
    // unconditional clear here would zero the new registration
    // and leave the new tray's hook reading no shared state.
    let _ = FOREGROUND_HOOK_SHARED.compare_exchange(
        shared_ptr,
        0,
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
    );
    let _ = TRAY_ICON_HANDLE.compare_exchange(
        icon as usize,
        0,
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
    );
    remove_tray_icon(hwnd);
    shared_ref
        .channel
        .icon_registered
        .store(false, std::sync::atomic::Ordering::SeqCst);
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

    let shared_ptr = unsafe {
        GetWindowLongPtrW(hwnd, -21 /* GWLP_USERDATA */)
    } as *mut TrayShared;

    // When Explorer restarts, the notification area loses the icon and
    // the shell broadcasts TaskbarCreated to every window. Re-register
    // with the same icon handle the thread created at startup.
    let taskbar_created = TASKBAR_CREATED_MSG.load(std::sync::atomic::Ordering::SeqCst);
    if taskbar_created != 0 && msg == taskbar_created {
        let icon = TRAY_ICON_HANDLE.load(std::sync::atomic::Ordering::SeqCst)
            as windows_sys::Win32::UI::WindowsAndMessaging::HICON;
        if !icon.is_null() {
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                if add_tray_icon(
                    hwnd,
                    icon,
                    Some(&shared.logger),
                    crate::i18n::t("log.tray.context_taskbar"),
                ) {
                    shared
                        .channel
                        .icon_registered
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    // A retry armed by an earlier failed broadcast
                    // is moot now that the icon is back.
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(
                            hwnd,
                            TRAY_REREGISTER_TIMER_ID,
                        )
                    };
                } else {
                    // A shell that is still coming up can refuse
                    // the add: arm the one retry (the timer arm
                    // below). The registration flag keeps its value
                    // until the retry decides — clearing it here
                    // would make the app declare the tray lost and
                    // shut this thread down before the retry runs.
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(
                            hwnd,
                            TRAY_REREGISTER_TIMER_ID,
                            TRAY_REREGISTER_DELAY_MS,
                            None,
                        )
                    };
                }
            }
        }
        return 0;
    }

    match msg {
        m if m == TRAY_CALLBACK => {
            // Decoded by the shared helper, which accepts both the
            // version 4 layout pinned in add_tray_icon and the
            // legacy layout, so a pin that did not take effect on
            // this machine cannot silently swallow every callback.
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                // The foreground history needs no help from here:
                // the WinEvent hook records every switch as it
                // happens, including the one that brought the user
                // to this icon.
                match decode_tray_callback(wparam, lparam) {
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
                                request_show(shared);
                            }
                            Some(TrayMenuAction::Exit) => {
                                request_exit(shared);
                            }
                            None => {}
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
        m if m == MSG_TRAY_RELEASE_CTX => {
            // A background phase started: drop the retained window
            // context so its allocations go with the window (see
            // TrayShared.ctx). Nothing else changes: the icon, the
            // menu and the Win32 wake all keep working.
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                shared.release_ctx();
            }
            0
        }
        m if m == MSG_TRAY_WINDOW_AVAILABLE => {
            // A window was attached for a tray spawned without
            // one: install the foreground hook the spawn skipped,
            // so a hide of this window hands focus back like a
            // GUI-started tray's does. A no-op when the hook is
            // already installed.
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                install_foreground_hook(shared, shared_ptr as usize);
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
        m if m == WM_TIMER && wparam == TRAY_REREGISTER_TIMER_ID => {
            // The one retry of a failed TaskbarCreated
            // re-registration. One-shot: the timer is killed
            // first, and a successful registration from a later
            // broadcast kills it before it can fire, so reaching
            // here means no registration has landed since the
            // failure. The outcome is final for this restart:
            // success re-marks the icon registered; failure
            // clears the mark, and the app's availability check
            // then treats the tray as lost (re-showing a hidden
            // window instead of leaving it unreachable).
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(
                    hwnd,
                    TRAY_REREGISTER_TIMER_ID,
                )
            };
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                let icon = TRAY_ICON_HANDLE.load(std::sync::atomic::Ordering::SeqCst)
                    as windows_sys::Win32::UI::WindowsAndMessaging::HICON;
                if !icon.is_null() {
                    let registered = add_tray_icon(
                        hwnd,
                        icon,
                        Some(&shared.logger),
                        crate::i18n::t("log.tray.context_taskbar"),
                    );
                    shared
                        .channel
                        .icon_registered
                        .store(registered, std::sync::atomic::Ordering::SeqCst);
                }
            }
            0
        }
        m if m == MSG_TRAY_SHUTDOWN => {
            remove_tray_icon(hwnd);
            if let Some(shared) = unsafe { shared_ptr.as_ref() } {
                shared
                    .channel
                    .icon_registered
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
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
    // With no window (a background phase) activate_main_window
    // reports NoWindow and the flag below stays set: the
    // background loop polls it and recreates the window.
    let outcome = activate_main_window(shared);
    shared.channel.show_activation.store(
        activation_code(outcome),
        std::sync::atomic::Ordering::SeqCst,
    );
    shared
        .channel
        .show_requested
        .store(true, std::sync::atomic::Ordering::SeqCst);
    shared.request_repaint();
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

/// The tray Exit sequence for a caller that is not the tray
/// thread: Setup's exit request (see instance.rs). It runs the
/// same request_exit the tray menu uses — the flag, the wake
/// chosen by the window's state, the latch verification — on a
/// throwaway TrayShared: the context, channel and logger are the
/// app's own, and the hand-off guard is a fresh, always idle one.
/// The guard is the one part not shared with a running tray
/// thread: that thread's guard cannot be ended from here, and a
/// guard left over from a hide aims at the same remembered
/// window the exit activates, so the two do not fight over the
/// foreground in practice.
#[cfg(windows)]
pub(crate) fn request_exit_installer(
    channel: &Arc<TrayChannel>,
    ctx: Option<eframe::egui::Context>,
    logger: &crate::logger::Logger,
) {
    let shared = TrayShared {
        ctx: std::sync::Mutex::new(ctx),
        channel: Arc::clone(channel),
        logger: logger.clone(),
        guard: std::sync::Mutex::new(GuardShared::default()),
        fg_hook: std::sync::Mutex::new(0),
    };
    request_exit(&shared);
}

/// A tray Exit picked while the window is hidden into the tray:
/// the whole exit foreground sequence, run here in the menu
/// pick's dispatch, with no round trip to the app. Splitting
/// the sequence across the two threads would deadlock: the
/// wake's cross-thread calls need the app thread to keep
/// pumping messages, while an app-side wait for a tray-thread
/// confirmation would pump none. Here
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
///    plain show instead.
#[cfg(windows)]
fn exit_from_hidden(shared: &TrayShared, main: usize) {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::HWND;

    let logger = &shared.logger;
    let channel = &shared.channel;
    // Step 1: end a running guard: its re-asserts are aimed
    // at the hide's landing and would fight this activation.
    let guard_running = shared
        .guard
        .lock()
        .map(|guard| guard.active.is_some())
        .unwrap_or(false);
    if guard_running {
        end_guard(
            shared,
            channel.tray_hwnd.load(std::sync::atomic::Ordering::SeqCst) as HWND,
        );
    }
    // Step 2: snapshot the candidates from the channel. The
    // pin is consumed (cleared) as the hide hand-off consumes
    // it, so it is used exactly once. Both locks are released
    // before anything below runs — in particular before the
    // verification wait in step 5.
    let pinned = channel
        .pinned_target
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    let history = channel
        .foreground_history
        .lock()
        .map(|history| history.snapshot())
        .unwrap_or_default();
    // Step 3: activate the first live, still-eligible
    // candidate. With no candidates, or none still usable, the
    // exit proceeds without a named successor and the OS
    // default applies — but the no-flash wake below still
    // runs, so the window does not flash either way.
    let candidates = handoff_candidates(pinned, &history);
    if let Some(target) = pick_live_target(&candidates) {
        raise_foreground(target as HWND);
    }
    // Step 4: the no-flash wake. It returns the window's
    // original position so the fallback can restore it.
    let origin = wake_main_window_offscreen(shared, main);
    // Step 5: verify the app latched the exit. The poll holds
    // no lock: the body only loads the flag and sleeps, so
    // neither side blocks the other — the wake above is
    // asynchronous and this wait holds nothing.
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
        return;
    }
    // The one step of this sequence that is logged: the wake
    // did not land, and the exit falls back to the plain show.
    logger.push(crate::i18n::tf(
        "log.tray.exit_fallback",
        &[("ms", &EXIT_LATCH_WAIT_MS.to_string())],
    ));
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
/// the owning thread and returns at once: this thread must not
/// make a call on the exit path whose completion waits on the
/// app thread. The move is the one synchronous call left, and
/// it runs while the app thread is in its ordinary event loop,
/// before any exit processing begins — the same conditions
/// under which this thread's other cross-thread calls (a
/// Show's activation) complete. No window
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
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            -32000,
            -32000,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
    shared.request_repaint();
    origin
}

/// Unhides the main window and brings it to the foreground, in the
/// tray thread, at the moment of the user's interaction — the only
/// moment this process can hold the input-derived foreground
/// right. A bare ShowWindow plus one unchecked
/// SetForegroundWindow is not enough: ShowWindow alone never activates a window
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
/// detaches. The returned outcome is what the app reads through
/// the channel.
#[cfg(windows)]
fn activate_main_window(shared: &TrayShared) -> ActivationOutcome {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, ShowWindow, SW_RESTORE, SW_SHOW};

    let raw = shared
        .channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    if raw == 0 {
        // The app publishes the handle on its first frame, so this
        // can only happen if the tray is used before that. The flag
        // stays set (request_show stores it after this returns) and
        // the app polls it whenever a frame does run.
        return ActivationOutcome::NoWindow;
    }
    let hwnd = raw as HWND;
    unsafe {
        let restored = IsIconic(hwnd) != 0;
        ShowWindow(hwnd, if restored { SW_RESTORE } else { SW_SHOW });
    }
    raise_foreground(hwnd)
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
fn raise_foreground(hwnd: windows_sys::Win32::Foundation::HWND) -> ActivationOutcome {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
    };

    unsafe {
        BringWindowToTop(hwnd);
        let set_result = SetForegroundWindow(hwnd) != 0;
        // A TRUE return is the documented success; the read-back
        // also counts the assignment landing just after the call.
        let direct = set_result || GetForegroundWindow() == hwnd;
        let mut attached_set = false;
        if activation_fallback_needed(direct) {
            let fg = GetForegroundWindow();
            if !fg.is_null() {
                let fg_thread = GetWindowThreadProcessId(fg, std::ptr::null_mut());
                let our_thread = GetCurrentThreadId();
                if fg_thread != 0
                    && fg_thread != our_thread
                    && AttachThreadInput(our_thread, fg_thread, 1) != 0
                {
                    BringWindowToTop(hwnd);
                    attached_set = SetForegroundWindow(hwnd) != 0;
                    AttachThreadInput(our_thread, fg_thread, 0);
                }
            }
        }
        activation_outcome(direct, attached_set)
    }
}

/// The candidate a hand-off activates: the first that still
/// exists AND still passes the eligibility test, preferring a
/// non-minimized window over a minimized one (see
/// preferred_handoff_candidate). A window recorded while it
/// was a valid work window may have closed, or been cloaked
/// by a desktop switch, in the meantime.
#[cfg(windows)]
fn pick_live_target(candidates: &[usize]) -> Option<usize> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow};

    let mut live: Vec<(usize, bool)> = Vec::new();
    for &candidate in candidates {
        if unsafe { IsWindow(candidate as HWND) } == 0 {
            continue;
        }
        let gathered = gather_foreground(candidate);
        if judge_foreground(&gathered.facts).is_ok() {
            let iconic = unsafe { IsIconic(candidate as HWND) } != 0;
            live.push((candidate, iconic));
        }
    }
    preferred_handoff_candidate(&live)
}

/// Runs a pending focus hand-off recorded by the app at a hide
/// decision (see request_foreground_handoff): waits until the
/// main window is actually hidden, then activates the snapshot's
/// first candidate — pinned target, then history — that still
/// exists and still passes the eligibility test, through
/// raise_foreground. Running after the hide is the point — an
/// activation issued before it is overwritten when the hide
/// lands and the OS runs its own foreground re-selection.
/// Taking the snapshot consumes the pin: the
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
/// after it goes through the guard's one reaction rule.
#[cfg(windows)]
fn perform_handoff(shared: &TrayShared, tray_hwnd: windows_sys::Win32::Foundation::HWND) {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsWindowVisible, SetTimer,
    };

    let channel = &shared.channel;
    let pending = channel
        .pending_handoff
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    let Some(pending) = pending else {
        return;
    };
    // The snapshot carried the pin out of the channel; clear the
    // channel's copy so it is used exactly once.
    if let Ok(mut pin) = channel.pinned_target.lock() {
        *pin = None;
    }
    let candidates = handoff_candidates(pending.pinned, &pending.history);
    if candidates.is_empty() {
        return;
    }
    let main = channel.main_hwnd.load(std::sync::atomic::Ordering::SeqCst);
    if main == 0 {
        return;
    }
    // The hide was decided in the app's frame and lands when that
    // frame drains; this message can be processed before that, so
    // wait for the window to actually become invisible first
    // (bounded, so a hide that never lands cannot wedge this
    // thread's loop).
    let mut hidden = false;
    for _ in 0..100 {
        if unsafe { IsWindowVisible(main as HWND) } == 0 {
            hidden = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !hidden {
        return;
    }
    // The first candidate that still exists AND still passes
    // the eligibility test is the target (see pick_live_target).
    let Some(target) = pick_live_target(&candidates) else {
        return;
    };
    raise_foreground(target as HWND);
    let mut now = unsafe { GetForegroundWindow() } as usize;
    // The settle re-assert, folded into the guard as its first
    // phase: if the initial attempt did not leave the target in
    // the foreground, assert it once more now, before the guard
    // starts. It counts as the
    // guard's first re-assert, and it is not run through the
    // reaction rule: there is no switch to judge yet, only a
    // landing that has not happened.
    let mut reasserts = 0;
    if now != target {
        raise_foreground(target as HWND);
        reasserts = 1;
        now = unsafe { GetForegroundWindow() } as usize;
    }
    // The guard starts here and runs from this thread's message
    // loop (hook events, plus the timer below for the deadline),
    // so this function returns and the loop pumps again. A guard
    // cannot still be running in practice — a new hide requires
    // the window to have been shown again, which ends a guard —
    // but a leftover is ended rather than overwritten silently:
    // its queued events belong to that landing.
    if let Ok(mut guard) = shared.guard.lock() {
        guard.active.take();
        guard.events.clear();
        guard.active = Some(HandoffGuard {
            target,
            started_tick: unsafe { GetTickCount() },
            reasserts,
            last_foreground: now,
        });
    }
    unsafe { SetTimer(tray_hwnd, GUARD_TIMER_ID, GUARD_TIMER_MS, None) };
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
fn process_guard_events(shared: &TrayShared, tray_hwnd: windows_sys::Win32::Foundation::HWND) {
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
/// window proc: kept, re-asserted against, or taken as the
/// guard's end. Switches from before the hand-off landed are
/// the world the initial attempt already answered — they queue
/// while perform_handoff is still running, because the hook's
/// delivery waits for this thread's loop — so they change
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

    let (target, started_tick, reasserts) = {
        let Ok(guard) = shared.guard.lock() else {
            return;
        };
        let Some(active) = guard.active.as_ref() else {
            return;
        };
        (active.target, active.started_tick, active.reasserts)
    };
    // A switch timestamped before the hand-off landed belongs
    // to the world the initial attempt already answered.
    if (event_tick.wrapping_sub(started_tick) as i32) < 0 {
        return;
    }
    let main = shared
        .channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    let root = root_owner(fg);
    let is_target = fg == target || root == target;
    let main_shown =
        main != 0 && (fg == main || root == main || unsafe { IsWindowVisible(main as HWND) } != 0);
    let delta = input_delta_ms(event_tick);
    let reaction = guard_reaction(is_target, main_shown, delta, reasserts);
    if let Ok(mut guard) = shared.guard.lock() {
        if let Some(active) = guard.active.as_mut() {
            active.last_foreground = fg;
        }
    }
    match reaction {
        GuardReaction::Keep => {}
        GuardReaction::Reassert => {
            {
                let Ok(mut guard) = shared.guard.lock() else {
                    return;
                };
                let Some(active) = guard.active.as_mut() else {
                    return;
                };
                active.reasserts += 1;
            }
            raise_foreground(target as HWND);
            let now = unsafe { GetForegroundWindow() } as usize;
            if let Ok(mut guard) = shared.guard.lock() {
                if let Some(active) = guard.active.as_mut() {
                    active.last_foreground = now;
                }
            }
        }
        GuardReaction::EndUser | GuardReaction::EndShown | GuardReaction::EndCap => {
            end_guard(shared, tray_hwnd);
        }
    }
}

/// The guard's clock (GUARD_TIMER_MS while a guard runs):
/// notices the main window coming back even when that produced
/// no foreground switch of its own, runs a foreground change
/// the hook has not delivered yet through the same reaction
/// path as a hook event, and enforces the deadline — at
/// GUARD_WINDOW_MS the guard ends, whether the target still
/// holds the foreground or not.
#[cfg(windows)]
fn guard_on_timer(shared: &TrayShared, tray_hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsWindowVisible, KillTimer,
    };

    let (started_tick, last_foreground) = {
        let Ok(guard) = shared.guard.lock() else {
            return;
        };
        let Some(active) = guard.active.as_ref() else {
            // No guard: a leftover tick (the guard ended between
            // ticks) — stop the timer and go.
            unsafe { KillTimer(tray_hwnd, GUARD_TIMER_ID) };
            return;
        };
        (active.started_tick, active.last_foreground)
    };
    let main = shared
        .channel
        .main_hwnd
        .load(std::sync::atomic::Ordering::SeqCst);
    if main != 0 && unsafe { IsWindowVisible(main as HWND) } != 0 {
        end_guard(shared, tray_hwnd);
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
        end_guard(shared, tray_hwnd);
    }
}

/// Ends the guard: takes the state out and stops the deadline
/// timer. Why it ended (the target held to the deadline, the
/// user took the foreground, the main window came back, the
/// re-assert cap was spent, or a hand-off or exit superseded
/// it) is the callers' business; the state does not record it.
#[cfg(windows)]
fn end_guard(shared: &TrayShared, tray_hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::KillTimer;

    if let Ok(mut guard) = shared.guard.lock() {
        guard.events.clear();
        guard.active.take();
    }
    unsafe { KillTimer(tray_hwnd, GUARD_TIMER_ID) };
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
/// the hidden exit's no-flash wake (see exit_from_hidden);
/// the hidden path itself shows the window asynchronously and
/// off-screen, because a synchronous show from the tray thread
/// can stall against the app thread's exit processing.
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
        shared.request_repaint();
        return;
    }
    let hwnd = hwnd as HWND;
    unsafe {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
        ShowWindow(hwnd, SW_SHOW);
    }
    shared.request_repaint();
}

/// Shows the tray context menu at the callback's anchor point and
/// returns the picked command id.
#[cfg(windows)]
fn show_tray_menu(hwnd: windows_sys::Win32::Foundation::HWND, x: i32, y: i32) -> Option<usize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, SetForegroundWindow, TrackPopupMenu, MF_STRING,
        TPM_RETURNCMD, TPM_RIGHTBUTTON,
    };

    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return None;
    }
    let show_text = crate::platform::wide(crate::i18n::t("tray.show"));
    let exit_text = crate::platform::wide(crate::i18n::t("tray.exit"));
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
            hwnd, 0, // WM_NULL
            0, 0,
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
    context: &str,
) -> bool {
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_SETVERSION,
        NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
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
    let tip = crate::platform::wide(crate::PRODUCT_NAME);
    let count = tip.len().min(data.szTip.len() - 1);
    data.szTip[..count].copy_from_slice(&tip[..count]);
    if unsafe { Shell_NotifyIconW(NIM_ADD, &mut data) } == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if let Some(logger) = logger {
            logger.push(crate::i18n::tf(
                "log.tray.add_failed",
                &[("context", context), ("error", &err.to_string())],
            ));
        }
        return false;
    }
    // Pin the behavior version so the callback layout is meant to be
    // the one tray_wnd_proc decodes, not whatever the shell default
    // is. A failed version call counts as a failed registration:
    // the decoder accepts the legacy layout too, but a pin that
    // silently did not take must not leave clicks depending on an
    // unknown layout.
    let mut version: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    version.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    version.hWnd = hwnd;
    version.uID = TRAY_UID;
    version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &mut version) } == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if let Some(logger) = logger {
            logger.push(crate::i18n::tf(
                "log.tray.setversion_failed",
                &[("context", context), ("error", &err.to_string())],
            ));
        }
        // The add already created the icon; remove it again, or
        // the shell keeps a ghost icon — no window and no icon
        // handle behind it — until the user hovers over it. The
        // callers' cleanup destroys the window and the icon
        // handle, neither of which reaches the shell's copy.
        remove_tray_icon(hwnd);
        return false;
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

/// The application icon (assets/icon.ico, embedded in the binary),
/// built at the size the shell uses for small icons, so the tray
/// shows the drawing made for that size. A failure at any step
/// returns a null handle, which the caller treats as a failed
/// registration, as before.
#[cfg(windows)]
fn create_app_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, GetSystemMetrics, ICONINFO, SM_CXSMICON,
    };

    let target = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
    let Some((rgba, width, height)) = crate::icon::tray_icon_pixels(target) else {
        return std::ptr::null_mut();
    };
    debug_assert_eq!(width, height);
    let size = width as i32;

    // CreateIconIndirect takes BGRA pixels and a 1-bpp AND mask
    // (a set bit is transparent). The alpha channel carries the
    // shape; the mask marks the fully transparent pixels.
    let mut bgra = rgba;
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    // Mask rows are padded to a 16-bit boundary.
    let row_bytes = width.div_ceil(16) * 2;
    let mut mask = vec![0u8; (row_bytes * height) as usize];
    for y in 0..height {
        for x in 0..width {
            if bgra[((y * width + x) * 4 + 3) as usize] == 0 {
                let idx = (y * row_bytes + x / 8) as usize;
                mask[idx] |= 0x80 >> (x % 8);
            }
        }
    }

    let color = unsafe { CreateBitmap(size, size, 1, 32, bgra.as_ptr().cast()) };
    if color.is_null() {
        return std::ptr::null_mut();
    }
    let mask_bitmap = unsafe { CreateBitmap(size, size, 1, 1, mask.as_ptr().cast()) };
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
