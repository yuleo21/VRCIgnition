#[cfg(windows)]
use std::sync::OnceLock;

#[cfg(windows)]
static MUTEX_HANDLE: OnceLock<usize> = OnceLock::new();

#[cfg(windows)]
static EXIT_EVENT_HANDLE: OnceLock<usize> = OnceLock::new();

/// The named event Setup signals to ask the app for a proper exit
/// (see ENSURE_NOT_RUNNING in installer/VRCIgnition.nsi): the close
/// signal the installer used before only hides a tray-resident
/// app, so the watcher thread below waits on this event and, when
/// it fires, runs the tray Exit sequence — the app's normal exit
/// path, with its config save and stop-on-exit handling. The name
/// is a contract with the installer script, which opens the event
/// by the same name; an app from before the event existed simply
/// has nothing to open, and Setup falls back to its close signal.
#[cfg_attr(not(windows), allow(dead_code))]
pub const EXIT_EVENT_NAME: &str = "Local\\VRCIgnitionExitRequest";

/// A second launch while headless requests a return to the GUI. The
/// headless process creates this auto-reset event; a duplicate GUI
/// launch signals it and exits, and the service hands runtime state
/// back to a GUI process after releasing the single-instance lock.
#[cfg_attr(not(windows), allow(dead_code))]
pub const OPEN_GUI_EVENT_NAME: &str = "Local\\VRCIgnitionOpenGuiRequest";

/// The single-instance mutex name. Setup opens the mutex by this
/// name to tell whether the app is running (see ENSURE_NOT_RUNNING
/// in installer/VRCIgnition.nsi), so the name is a contract with
/// the installer script, like the exit event's name above.
#[cfg_attr(not(windows), allow(dead_code))]
pub const SINGLE_INSTANCE_MUTEX_NAME: &str = "Local\\VRCIgnitionSingleInstance";

/// Opens the process-wide Setup exit event early and keeps its handle
/// alive. Manual reset keeps a request latched until every handoff child
/// has opened the same event, even if the current watcher already woke.
#[cfg(windows)]
fn ensure_exit_request_event() -> Option<usize> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::CreateEventW;

    if let Some(handle) = EXIT_EVENT_HANDLE.get() {
        return Some(*handle);
    }
    let name = crate::platform::wide(EXIT_EVENT_NAME);
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
    if handle.is_null() {
        return None;
    }
    let handle = handle as usize;
    match EXIT_EVENT_HANDLE.set(handle) {
        Ok(()) => Some(handle),
        Err(unused_handle) => {
            unsafe { CloseHandle(unused_handle as HANDLE) };
            EXIT_EVENT_HANDLE.get().copied()
        }
    }
}

/// Creates/opens the Setup exit event before startup initialization.
/// Non-Windows builds have no Setup event integration.
pub fn prepare_exit_request_event() -> bool {
    #[cfg(windows)]
    {
        ensure_exit_request_event().is_some()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Checks the persistent Setup event without consuming its signal.
pub fn exit_request_is_signaled() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        let Some(handle) = ensure_exit_request_event() else {
            return false;
        };
        unsafe { WaitForSingleObject(handle as HANDLE, 0) == WAIT_OBJECT_0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The outcome of taking the single-instance mutex. A creation
/// failure is distinct from "already running": proceeding without
/// the mutex would let two processes share the config and the
/// relay, so the callers treat it as a startup error instead of
/// as a successful take.
pub enum SingleInstance {
    Acquired,
    AlreadyRunning,
    Failed(String),
}

#[cfg(windows)]
pub fn check_single_instance() -> SingleInstance {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = crate::platform::wide(SINGLE_INSTANCE_MUTEX_NAME);

    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        return SingleInstance::Failed(crate::i18n::tf(
            "log.instance.mutex_failed",
            &[("error", &error.to_string())],
        ));
    }
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // Keep the handle open for the lifetime of the process.
    let _ = MUTEX_HANDLE.set(handle as usize);
    if already_exists {
        SingleInstance::AlreadyRunning
    } else {
        SingleInstance::Acquired
    }
}

#[cfg(not(windows))]
pub fn check_single_instance() -> SingleInstance {
    SingleInstance::Acquired
}

/// Shows a small native notice when a duplicate GUI launch cannot be
/// routed to an existing headless instance.
pub fn notify_already_running() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND,
        };
        let message: Vec<u16> = crate::platform::wide(&crate::i18n::t("instance.already_running"));
        let title: Vec<u16> = crate::platform::wide(crate::PRODUCT_NAME);
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
            );
        }
    }
}

/// Waits for the previous process in a GUI/headless handoff to exit.
/// The handoff child does not take the single-instance mutex until
/// this returns, preventing both processes from reading/writing the
/// shared config or owning the relay at once.
#[cfg(windows)]
pub fn wait_for_process_exit(pid: u32) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, HANDLE,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    const SYNCHRONIZE: u32 = 0x0010_0000;

    let process = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        let error = unsafe { GetLastError() };
        if error == ERROR_INVALID_PARAMETER {
            // OpenProcess reports an invalid PID when the parent already
            // exited before this child reached its first instruction.
            return Ok(());
        }
        return Err(std::io::Error::from_raw_os_error(error as i32).to_string());
    }
    let waited = unsafe { WaitForSingleObject(process, u32::MAX) };
    unsafe { CloseHandle(process as HANDLE) };
    if waited == windows_sys::Win32::Foundation::WAIT_OBJECT_0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(not(windows))]
pub fn wait_for_process_exit(_pid: u32) -> Result<(), String> {
    Err("process handoff is only supported on Windows".to_string())
}

/// Starts the other runtime mode, configured to wait for this process
/// to exit and then take over its single-instance lock. This function
/// is called only for graceful GUI/headless transitions, never for a
/// normal app start.
pub fn spawn_after_current_exit(
    start_headless: bool,
    handoff: &crate::handoff::RuntimeHandoff,
) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let mut command = Command::new(exe);
    if start_headless {
        command.arg("--headless");
    }
    command
        .arg("--wait-for-parent")
        .arg(std::process::id().to_string())
        .arg("--handoff-state")
        .arg(handoff.encode())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    return Err("process handoff is only supported on Windows".to_string());
    #[cfg(windows)]
    command.spawn().map(|_| ()).map_err(|err| err.to_string())
}

/// A handle to the headless process's open-GUI request event.
pub struct OpenGuiRequestEvent {
    #[cfg(windows)]
    handle: usize,
}

impl OpenGuiRequestEvent {
    pub fn poll(&self) -> bool {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            unsafe { WaitForSingleObject(self.handle as HANDLE, 0) == WAIT_OBJECT_0 }
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

#[cfg(windows)]
impl Drop for OpenGuiRequestEvent {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        unsafe { CloseHandle(self.handle as HANDLE) };
    }
}

/// Creates the auto-reset event polled by headless mode. Non-Windows
/// platforms have no Windows launch/reopen integration.
pub fn create_open_gui_request_event() -> Option<OpenGuiRequestEvent> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::CreateEventW;
        let name = crate::platform::wide(OPEN_GUI_EVENT_NAME);
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        (!handle.is_null()).then_some(OpenGuiRequestEvent {
            handle: handle as usize,
        })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Signals an already-running headless process to switch back to the
/// GUI. Returns false when no headless event is registered.
pub fn request_open_gui() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
        let name = crate::platform::wide(OPEN_GUI_EVENT_NAME);
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if event.is_null() {
            return false;
        }
        let signaled = unsafe { SetEvent(event) } != 0;
        unsafe { CloseHandle(event as HANDLE) };
        signaled
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Creates the exit-request event and starts the thread that
/// waits on it. Called once from the app's constructor, in every
/// configuration — tray or no tray — because Setup can ask any
/// running install to exit. When the event cannot be created the
/// watcher simply does not run: Setup then falls back to its
/// close-signal flow, exactly as it does for an older app without
/// the event.
#[cfg(windows)]
pub fn spawn_exit_request_watcher(
    channel: std::sync::Arc<crate::tray::TrayChannel>,
    ctx: eframe::egui::Context,
    logger: crate::logger::Logger,
) {
    let Some(handle) = ensure_exit_request_event() else {
        logger.push(crate::i18n::t("log.instance.exit_event_failed"));
        return;
    };
    std::thread::spawn(move || exit_request_loop(handle, channel, ctx, logger));
}

#[cfg(windows)]
fn exit_request_loop(
    handle: usize,
    channel: std::sync::Arc<crate::tray::TrayChannel>,
    ctx: eframe::egui::Context,
    logger: crate::logger::Logger,
) {
    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};

    let result = unsafe { WaitForSingleObject(handle as HANDLE, INFINITE) };
    if result != WAIT_OBJECT_0 {
        return;
    }
    crate::tray::request_exit_installer(&channel, &ctx, &logger);
    // The event is manual-reset and remains signaled; this watcher
    // only needs to dispatch the app's normal exit sequence once.
}

/// Creates the same named event for a headless runtime. Unlike the GUI
/// handler, a headless process has no eframe window to wake: Setup's
/// request sets its service stop flag so normal shutdown can stop
/// launched apps, the tray, the relay, and the process watcher.
#[cfg(windows)]
pub fn spawn_headless_exit_request_watcher(
    stop_requested: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> bool {
    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};

    let Some(handle) = ensure_exit_request_event() else {
        return false;
    };
    std::thread::spawn(move || {
        if unsafe { WaitForSingleObject(handle as HANDLE, INFINITE) } == WAIT_OBJECT_0 {
            stop_requested.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    true
}

#[cfg(not(windows))]
pub fn spawn_headless_exit_request_watcher(
    _stop_requested: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> bool {
    true
}

#[cfg(not(windows))]
pub fn spawn_exit_request_watcher(
    _channel: std::sync::Arc<crate::tray::TrayChannel>,
    _ctx: eframe::egui::Context,
    _logger: crate::logger::Logger,
) {
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_event_name_matches_the_installer_contract() {
        assert_eq!(EXIT_EVENT_NAME, "Local\\VRCIgnitionExitRequest");
    }

    #[test]
    fn single_instance_mutex_name_matches_the_installer_contract() {
        assert_eq!(
            SINGLE_INSTANCE_MUTEX_NAME,
            "Local\\VRCIgnitionSingleInstance"
        );
    }

    #[test]
    fn open_gui_event_name_is_stable() {
        assert_eq!(OPEN_GUI_EVENT_NAME, "Local\\VRCIgnitionOpenGuiRequest");
    }

    #[test]
    fn shared_wide_is_nul_terminated_utf16() {
        let wide = crate::platform::wide(EXIT_EVENT_NAME);
        assert_eq!(wide.len(), EXIT_EVENT_NAME.encode_utf16().count() + 1);
        assert_eq!(*wide.last().unwrap(), 0);
        assert_eq!(
            String::from_utf16(&wide[..wide.len() - 1]).unwrap(),
            EXIT_EVENT_NAME
        );
    }
}
