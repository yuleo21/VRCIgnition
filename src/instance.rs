#[cfg(windows)]
use std::sync::OnceLock;

#[cfg(windows)]
static MUTEX_HANDLE: OnceLock<usize> = OnceLock::new();

#[cfg(windows)]
pub fn check_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = "Local\\VRCIgnitionSingleInstance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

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
