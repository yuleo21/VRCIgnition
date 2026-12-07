//! Windows integration that does not fit elsewhere: the Run registry
//! value for start-on-login, and opening the config folder in Explorer.

use std::path::Path;

use crate::i18n;

#[cfg(windows)]
pub const RUN_VALUE_NAME: &str = crate::PRODUCT_NAME;

/// This process's memory footprint, read for the background
/// mode's log lines: how much of the window phase's memory the
/// process still carries once the window is gone. Byte counts;
/// the log formats them. A field is None when the platform does
/// not report it (the app ships on Windows, where all three are
/// read from the process memory counters).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessMemory {
    pub private_working_set: Option<u64>,
    pub working_set: Option<u64>,
    pub private_bytes: Option<u64>,
}

/// Reads the current process's memory counters. Windows:
/// PROCESS_MEMORY_COUNTERS_EX2 (private working set, working
/// set, private commit). Elsewhere only a resident figure is
/// available through sysinfo, reported as the working set.
#[cfg(windows)]
pub fn process_memory() -> Option<ProcessMemory> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters as *mut PROCESS_MEMORY_COUNTERS_EX2
                as *mut windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS,
            counters.cb,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(ProcessMemory {
        private_working_set: Some(counters.PrivateWorkingSetSize as u64),
        working_set: Some(counters.WorkingSetSize as u64),
        private_bytes: Some(counters.PrivateUsage as u64),
    })
}

/// Reads the current process's memory counters (non-Windows
/// development builds only; see the Windows version).
#[cfg(not(windows))]
pub fn process_memory() -> Option<ProcessMemory> {
    let mut sys = sysinfo::System::new();
    let pid = sysinfo::Pid::from_u32(std::process::id());
    sys.refresh_process(pid);
    let process = sys.process(pid)?;
    Some(ProcessMemory {
        private_working_set: None,
        working_set: Some(process.memory()),
        private_bytes: None,
    })
}

/// Hands memory the process no longer needs back to the OS, as
/// far as the OS lets it: the process heap compacts (free blocks
/// coalesce and unused committed pages decommit, lowering the
/// private commit), then the working set is emptied (resident
/// private pages are paged out, lowering the private working
/// set). Called when a background phase starts, after the
/// window's resources have been dropped: the window phase's peak
/// is otherwise kept for the process's whole life, because the
/// heap does not return freed pages on its own. The paged-out
/// pages cost faults if the window reopens and touches them
/// again; in the background nothing does.
#[cfg(windows)]
pub fn release_unused_memory() {
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact};
    use windows_sys::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    unsafe {
        let heap = GetProcessHeap();
        if !heap.is_null() {
            HeapCompact(heap, 0);
        }
        EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Hands unused memory back to the OS (non-Windows development
/// builds only; there is nothing equivalent to call, and the
/// resident figure there is not the shipped metric).
#[cfg(not(windows))]
pub fn release_unused_memory() {}

/// A NUL-terminated UTF-16 copy of `s`, the shape most Win32
/// wide-string parameters take. The one shared copy of this
/// conversion: the registry, shell and WinHTTP callers across
/// the crate all need exactly it.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Fetches an IP helper table through `call`, which follows the
/// GetExtendedTcpTable / GetExtendedUdpTable shape: called with a
/// null buffer first to learn the needed size, then with the
/// allocated buffer. Retries up to 4 times while the reported size
/// grows. On success returns the raw buffer, whose first u32 is the
/// row count; the caller casts it to its table type and reads the
/// rows. Returns None on any error, and when the successful call
/// left the buffer empty or shorter than the row-count header.
#[cfg(windows)]
pub(crate) fn read_ip_table(
    mut call: impl FnMut(*mut std::ffi::c_void, *mut u32) -> u32,
) -> Option<Vec<u32>> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};

    let mut size: u32 = 0;
    let mut buf: Vec<u32> = Vec::new();
    for _ in 0..4 {
        let ptr: *mut std::ffi::c_void = if buf.is_empty() {
            std::ptr::null_mut()
        } else {
            buf.as_mut_ptr().cast()
        };
        let ret = call(ptr, &mut size);
        if ret == NO_ERROR {
            if buf.is_empty() {
                return None;
            }
            return Some(buf);
        }
        if ret != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return None;
        }
        buf.resize((size as usize).div_ceil(std::mem::size_of::<u32>()), 0);
    }
    None
}

/// Attaches a GUI-subsystem process to the console that launched it.
/// The release executable is detached from parent consoles by default,
/// so a process that has to report an error on the terminal (a bad
/// argument, a failed start) must do this before printing.
#[cfg(windows)]
pub fn attach_parent_console() -> bool {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};

    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
}

#[cfg(not(windows))]
pub fn attach_parent_console() -> bool {
    true
}

/// The Run value data for the current start-on-login settings, or
/// None when start-on-login is off and the value must be removed.
/// The exe path is in double quotes, so a path containing spaces
/// still starts correctly at login; with `headless`, the
/// `--headless` argument follows the quoted path, so the login
/// start runs without a window.
// Only called on Windows; kept for the unit tests on other platforms.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn run_value_data(enabled: bool, headless: bool, exe_path: &Path) -> Option<String> {
    if !enabled {
        return None;
    }
    let quoted = format!("\"{}\"", exe_path.display());
    if headless {
        Some(format!("{quoted} --headless"))
    } else {
        Some(quoted)
    }
}

/// Writes or removes the Run value so it matches the settings, using
/// the current exe path. Returns an error message on failure.
#[cfg(windows)]
pub fn set_start_on_login(enabled: bool, headless: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    set_run_value(enabled, headless, &exe)
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn set_start_on_login(_enabled: bool, _headless: bool) -> Result<(), String> {
    Err(i18n::t("platform.login_windows_only").to_string())
}

/// If start-on-login is on but the Run value is missing or differs
/// from the command the settings call for (the exe was moved, or the
/// headless option changed outside the settings UI), rewrite it and
/// say so in the log. When the setting is off the registry is not
/// touched.
#[cfg(windows)]
pub fn reconcile_start_on_login(enabled: bool, headless: bool, logger: &crate::logger::Logger) {
    if !enabled {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let expected = run_value_data(true, headless, &exe);
    match get_run_value() {
        current if current == expected => {}
        _ => {
            if let Err(err) = set_run_value(true, headless, &exe) {
                logger.push(i18n::tf(
                    "log.platform.login_update_failed",
                    &[("error", &err)],
                ));
            } else {
                logger.push(i18n::t("log.platform.login_updated"));
            }
        }
    }
}

#[cfg(not(windows))]
pub fn reconcile_start_on_login(_enabled: bool, _headless: bool, _logger: &crate::logger::Logger) {}

/// Opens the folder containing `file` in Explorer.
#[cfg(windows)]
pub fn open_folder_of(file: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    let dir = file
        .parent()
        .ok_or_else(|| i18n::t("platform.no_parent").to_string())?;
    let dir_w: Vec<u16> = OsStr::new(dir)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let verb = wide("open");
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            dir_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    // ShellExecuteW returns a value above 32 on success.
    if (result as usize) > 32 {
        Ok(())
    } else {
        Err(i18n::tf(
            "platform.open_folder_failed",
            &[
                ("path", &dir.display().to_string()),
                ("code", &(result as usize).to_string()),
            ],
        ))
    }
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn open_folder_of(_file: &Path) -> Result<(), String> {
    Err(i18n::t("platform.open_windows_only").to_string())
}

#[cfg(windows)]
fn set_run_value(enabled: bool, headless: bool, exe_path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };

    let key_path = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let mut key: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key_path.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(i18n::tf(
            "platform.reg_create_failed",
            &[("code", &status.to_string())],
        ));
    }

    let value_name = wide(RUN_VALUE_NAME);
    let result = if let Some(text) = run_value_data(enabled, headless, exe_path) {
        let data = wide(&text);
        let status = unsafe {
            RegSetValueExW(
                key,
                value_name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(i18n::tf(
                "platform.reg_set_failed",
                &[("code", &status.to_string())],
            ))
        }
    } else {
        let status = unsafe { RegDeleteValueW(key, value_name.as_ptr()) };
        // ERROR_FILE_NOT_FOUND (2) means the value is already gone,
        // which is the state the user asked for.
        if status == ERROR_SUCCESS || status == 2 {
            Ok(())
        } else {
            Err(i18n::tf(
                "platform.reg_delete_failed",
                &[("code", &status.to_string())],
            ))
        }
    };
    unsafe { RegCloseKey(key) };
    result
}

#[cfg(windows)]
fn get_run_value() -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };

    let key_path = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let mut key: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            key_path.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let value_name = wide(RUN_VALUE_NAME);
    let mut size: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(
            key,
            value_name.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    let value = if status == ERROR_SUCCESS && size >= 2 {
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let status = unsafe {
            RegQueryValueExW(
                key,
                value_name.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status == ERROR_SUCCESS {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        } else {
            None
        }
    } else {
        None
    };
    unsafe { RegCloseKey(key) };
    value
}

/// The UI language the installer recorded for this install
/// (HKCU Software\<Product Name>, value "Language": "en" or
/// "ja"), or None when no installer wrote one (portable runs,
/// script installs, installs from before installer languages
/// existed). The app reads it only while the config has no
/// ui_language yet (SPEC 2.12).
#[cfg(windows)]
pub fn installer_language() -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };

    let key_path = wide(&format!("Software\\{}", crate::PRODUCT_NAME));
    let mut key: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            key_path.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let value_name = wide("Language");
    let mut size: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(
            key,
            value_name.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    let value = if status == ERROR_SUCCESS && size >= 2 {
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let status = unsafe {
            RegQueryValueExW(
                key,
                value_name.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status == ERROR_SUCCESS {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        } else {
            None
        }
    } else {
        None
    };
    unsafe { RegCloseKey(key) };
    value.filter(|v| v == "en" || v == "ja")
}

#[cfg(not(windows))]
pub fn installer_language() -> Option<String> {
    None
}

/// Whether the Windows UI language is Japanese, for the Auto
/// language choice (SPEC 2.12). Reads the user default UI
/// language; its primary language id (the low 10 bits of the
/// LANGID) is 0x11 for Japanese. Non-Windows builds have no
/// Windows UI language and report false, which resolves Auto to
/// the English fallback.
#[cfg(windows)]
pub fn os_is_japanese() -> bool {
    use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

    (unsafe { GetUserDefaultUILanguage() } & 0x3ff) == 0x11
}

#[cfg(not(windows))]
pub fn os_is_japanese() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_memory_reports_a_working_set() {
        // The background mode's log lines rest on this reading;
        // it must exist and be nonzero on any machine that runs
        // the tests (the shipped Windows build reads all three
        // counters; the development fallback reports the resident
        // figure as the working set).
        let memory = process_memory().expect("the process's own counters are readable");
        assert!(memory.working_set.is_some_and(|ws| ws > 0));
    }

    #[test]
    fn release_unused_memory_is_callable() {
        // A no-op in effect on a test process; the point is that
        // the call itself never fails the caller.
        release_unused_memory();
    }

    #[test]
    fn run_value_data_quotes_the_path() {
        assert_eq!(
            run_value_data(true, false, Path::new(r"C:\tools\VRC Ignition.exe")),
            Some("\"C:\\tools\\VRC Ignition.exe\"".to_string())
        );
        assert_eq!(
            run_value_data(true, false, Path::new(r"C:\tools\ignition.exe")),
            Some("\"C:\\tools\\ignition.exe\"".to_string())
        );
    }

    #[test]
    fn run_value_data_follows_the_login_and_headless_settings() {
        let exe = Path::new(r"C:\tools\VRC Ignition.exe");
        // Login off: no value is written at all, whatever the
        // headless option says.
        assert_eq!(run_value_data(false, false, exe), None);
        assert_eq!(run_value_data(false, true, exe), None);
        // Login on, headless off: the plain quoted path.
        assert_eq!(
            run_value_data(true, false, exe),
            Some("\"C:\\tools\\VRC Ignition.exe\"".to_string())
        );
        // Login on, headless on: the --headless argument follows
        // the quoted path.
        assert_eq!(
            run_value_data(true, true, exe),
            Some("\"C:\\tools\\VRC Ignition.exe\" --headless".to_string())
        );
    }
}
