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

/// A second launch while the app is in its background phase asks
/// for the window. The background loop creates this auto-reset
/// event; a duplicate launch signals it and exits, and the
/// background loop recreates the window in the same process.
#[cfg_attr(not(windows), allow(dead_code))]
pub const OPEN_GUI_EVENT_NAME: &str = "Local\\VRCIgnitionOpenGuiRequest";

/// The single-instance mutex name. Setup opens the mutex by this
/// name to tell whether the app is running (see ENSURE_NOT_RUNNING
/// in installer/VRCIgnition.nsi), so the name is a contract with
/// the installer script, like the exit event's name above.
#[cfg_attr(not(windows), allow(dead_code))]
pub const SINGLE_INSTANCE_MUTEX_NAME: &str = "Local\\VRCIgnitionSingleInstance";

/// Opens the process-wide Setup exit event early and keeps its handle
/// alive. Manual reset keeps a request latched until the running
/// process has observed it, even if the request arrived before the
/// current watcher started waiting.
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

/// Shows a small native notice when a duplicate launch cannot be
/// routed to the running process's background phase.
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

/// A handle to the background phase's open-GUI request event.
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

/// Creates the auto-reset event polled by the background loop.
/// Non-Windows platforms have no Windows launch/reopen integration.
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

/// Signals a process in its background phase to recreate its
/// window. Returns false when no background phase has the event
/// registered.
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

/// The window context the exit watcher may wake, held in a
/// slot the app fills at each window attach and clears at each
/// background transition: the watcher thread outlives every
/// window, and a context it captured outright would keep the
/// first window's allocations alive for the process's life.
/// While backgrounded the slot is empty and the exit runs
/// through the channel flag the background loop polls — the
/// context is only the windowed wake's best-effort extra.
pub type ExitWatcherCtxSlot = std::sync::Arc<std::sync::Mutex<Option<eframe::egui::Context>>>;

/// Creates the exit-request event and starts the thread that
/// waits on it. Called once, at the app's first window attach,
/// in every configuration — tray or no tray — because Setup can
/// ask any running install to exit. When the event cannot be
/// created the watcher simply does not run: Setup then falls
/// back to its close-signal flow, exactly as it does for an
/// older app without the event.
#[cfg(windows)]
pub fn spawn_exit_request_watcher(
    channel: std::sync::Arc<crate::tray::TrayChannel>,
    ctx_slot: ExitWatcherCtxSlot,
    logger: crate::logger::Logger,
) {
    let Some(handle) = ensure_exit_request_event() else {
        logger.push(crate::i18n::t("log.instance.exit_event_failed"));
        return;
    };
    std::thread::spawn(move || exit_request_loop(handle, channel, ctx_slot, logger));
}

#[cfg(windows)]
fn exit_request_loop(
    handle: usize,
    channel: std::sync::Arc<crate::tray::TrayChannel>,
    ctx_slot: ExitWatcherCtxSlot,
    logger: crate::logger::Logger,
) {
    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};

    loop {
        let result = unsafe { WaitForSingleObject(handle as HANDLE, INFINITE) };
        if result != WAIT_OBJECT_0 {
            return;
        }
        let ctx = ctx_slot.lock().ok().and_then(|guard| guard.clone());
        crate::tray::request_exit_installer(&channel, ctx, &logger);
        // The event is manual-reset and remains signaled; this watcher
        // only needs to dispatch the app's normal exit sequence once.
        return;
    }
}

#[cfg(not(windows))]
pub fn spawn_exit_request_watcher(
    _channel: std::sync::Arc<crate::tray::TrayChannel>,
    _ctx_slot: ExitWatcherCtxSlot,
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
