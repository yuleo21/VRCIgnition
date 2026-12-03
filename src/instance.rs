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

/// The NUL-terminated UTF-16 form of a kernel object name, shared
/// by the single-instance mutex and the exit event.
#[cfg_attr(not(windows), allow(dead_code))]
fn wide_name(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn check_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = wide_name("Local\\VRCIgnitionSingleInstance");

    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return true;
    }
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // Keep the handle open for the lifetime of the process.
    let _ = MUTEX_HANDLE.set(handle as usize);
    !already_exists
}

#[cfg(not(windows))]
pub fn check_single_instance() -> bool {
    true
}

#[cfg(windows)]
pub fn notify_already_running() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONINFORMATION, MB_OK,
    };

    let text: Vec<u16> = crate::i18n::t("instance.already_running")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let caption: Vec<u16> = "VRC Ignition"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

#[cfg(not(windows))]
pub fn notify_already_running() {
    eprintln!("{}", crate::i18n::t("instance.already_running"));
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
    use windows_sys::Win32::System::Threading::CreateEventW;

    let name = wide_name(EXIT_EVENT_NAME);
    // Auto-reset, initially unset: one signal wakes the one
    // watcher, and a signal that lands before the thread starts
    // waiting stays latched in the event until it does.
    let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
    if handle.is_null() {
        return;
    }
    // Keep the handle open for the lifetime of the process. It
    // travels to the watcher thread as a usize: a raw HANDLE is
    // not Send, the integer form is.
    let handle = handle as usize;
    let _ = EXIT_EVENT_HANDLE.set(handle);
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

    loop {
        let result = unsafe { WaitForSingleObject(handle as HANDLE, INFINITE) };
        if result != WAIT_OBJECT_0 {
            return;
        }
        crate::tray::request_exit_installer(&channel, &ctx, &logger);
    }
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
    fn wide_name_is_nul_terminated_utf16() {
        let wide = wide_name(EXIT_EVENT_NAME);
        assert_eq!(wide.len(), EXIT_EVENT_NAME.encode_utf16().count() + 1);
        assert_eq!(*wide.last().unwrap(), 0);
        assert_eq!(
            String::from_utf16(&wide[..wide.len() - 1]).unwrap(),
            EXIT_EVENT_NAME
        );
    }
}
