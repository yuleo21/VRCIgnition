//! Windows integration that does not fit elsewhere: the scheduled
//! logon task for start-on-login (and the Run registry value it
//! replaced), and opening the config folder in Explorer.

use std::path::Path;

use crate::i18n;

#[cfg(windows)]
pub const RUN_VALUE_NAME: &str = crate::PRODUCT_NAME;

/// The name of the per-user scheduled task that starts the app on
/// login. The uninstallers delete a task of this name (when its
/// action points at their install), so the name is part of the
/// install contract, like the Run value name was.
#[cfg(windows)]
pub const LOGIN_TASK_NAME: &str = crate::PRODUCT_NAME;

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
    pub page_fault_count: Option<u64>,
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
        page_fault_count: Some(counters.PageFaultCount as u64),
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
        page_fault_count: None,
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

/// The cursor position in the given window's client coordinates,
/// in physical pixels. Read directly from Win32 because an OLE
/// file drag reports no pointer position to egui (the source
/// application owns the drag), which is exactly when the drop
/// overlay needs to know where the cursor is. None when the
/// handle is unset or either call fails.
#[cfg(windows)]
pub fn cursor_client_position(hwnd: usize) -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    if hwnd == 0 {
        return None;
    }
    let mut point = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return None;
    }
    if unsafe { ScreenToClient(hwnd as HWND, &mut point) } == 0 {
        return None;
    }
    Some((point.x, point.y))
}

/// The cursor position in client coordinates (non-Windows
/// development builds only; egui reports the position during a
/// drag there, so there is nothing to read).
#[cfg(not(windows))]
pub fn cursor_client_position(_hwnd: usize) -> Option<(i32, i32)> {
    None
}

/// Live bytes handed out by the Rust allocator, counted by
/// CountingAllocator. The diagnostic memory line reports it
/// beside the private commit: the difference is what the
/// driver, system DLLs and heap fragmentation hold, which no
/// Rust-side change can reach.
static LIVE_ALLOCATED_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn live_allocated_bytes() -> u64 {
    LIVE_ALLOCATED_BYTES.load(std::sync::atomic::Ordering::Relaxed)
}

/// The system allocator with a live-byte counter. Installed as
/// the global allocator in main.rs (except the mimalloc A/B
/// feature build); the counter update is one relaxed atomic
/// add per allocation, which the diagnostic log reads.
pub struct CountingAllocator;

unsafe impl std::alloc::GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let ptr = unsafe { std::alloc::System.alloc(layout) };
        if !ptr.is_null() {
            LIVE_ALLOCATED_BYTES
                .fetch_add(layout.size() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        LIVE_ALLOCATED_BYTES.fetch_sub(layout.size() as u64, std::sync::atomic::Ordering::Relaxed);
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { std::alloc::System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            LIVE_ALLOCATED_BYTES.fetch_add(new_size as u64, std::sync::atomic::Ordering::Relaxed);
            LIVE_ALLOCATED_BYTES
                .fetch_sub(layout.size() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        new_ptr
    }
}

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

/// The Run value data for the start-on-login settings, or None
/// when start-on-login is off and the value must be removed. The
/// exe path is in double quotes, so a path containing spaces
/// still starts correctly at login; with `headless`, the
/// `--headless` argument follows the quoted path, so the login
/// start runs without a window. Since the logon task replaced the
/// Run value as the start-on-login mechanism, this now describes
/// the legacy data: the format the uninstaller checks before
/// removing a leftover value, and what `set_run_value` writes if
/// asked to (the app itself only asks it to remove the value).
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

/// The argument the login task runs the exe with, or None for a
/// plain windowed start. The same switch the Run value's command
/// carried before the task replaced it.
// Only called on Windows; kept for the unit tests on other platforms.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn login_task_arguments(headless: bool) -> Option<&'static str> {
    if headless {
        Some("--headless")
    } else {
        None
    }
}

/// Escapes the five XML metacharacters for a text or attribute
/// value in the generated task XML.
// Only called on Windows; kept for the unit tests on other platforms.
#[cfg_attr(not(windows), allow(dead_code))]
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// The Task Scheduler XML (schema 1.2) for the start-on-login
/// task: a logon trigger for the current user only, firing at
/// logon with no delay, running the exe as that user with the
/// least privilege. An any-user trigger is not used: registering
/// one takes an administrator, and the install is per-user. The
/// execution time limit is zero (no limit); the schema default
/// would stop the app after three days of continuous running.
/// Pure function of the user's SID, the exe path and the headless
/// setting, so the shape is unit-tested off Windows.
// Only called on Windows; kept for the unit tests on other platforms.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn login_task_xml(user_id: &str, exe_path: &Path, headless: bool) -> String {
    let user = xml_escape(user_id);
    let exe = xml_escape(&exe_path.display().to_string());
    let arguments = match login_task_arguments(headless) {
        Some(arg) => format!("\n      <Arguments>{arg}</Arguments>"),
        None => String::new(),
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
         <Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
         \x20 <Triggers>\n\
         \x20   <LogonTrigger>\n\
         \x20     <Enabled>true</Enabled>\n\
         \x20     <UserId>{user}</UserId>\n\
         \x20   </LogonTrigger>\n\
         \x20 </Triggers>\n\
         \x20 <Principals>\n\
         \x20   <Principal id=\"Author\">\n\
         \x20     <UserId>{user}</UserId>\n\
         \x20     <LogonType>InteractiveToken</LogonType>\n\
         \x20     <RunLevel>LeastPrivilege</RunLevel>\n\
         \x20   </Principal>\n\
         \x20 </Principals>\n\
         \x20 <Settings>\n\
         \x20   <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
         \x20   <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
         \x20   <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
         \x20   <AllowHardTerminate>true</AllowHardTerminate>\n\
         \x20   <StartWhenAvailable>false</StartWhenAvailable>\n\
         \x20   <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\n\
         \x20   <AllowStartOnDemand>true</AllowStartOnDemand>\n\
         \x20   <Enabled>true</Enabled>\n\
         \x20   <Hidden>false</Hidden>\n\
         \x20   <RunOnlyIfIdle>false</RunOnlyIfIdle>\n\
         \x20   <WakeToRun>false</WakeToRun>\n\
         \x20   <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n\
         \x20   <Priority>7</Priority>\n\
         \x20 </Settings>\n\
         \x20 <Actions Context=\"Author\">\n\
         \x20   <Exec>\n\
         \x20     <Command>{exe}</Command>{arguments}\n\
         \x20   </Exec>\n\
         \x20 </Actions>\n\
         </Task>\n"
    )
}

/// Whether a task definition exported by schtasks (`/Query /XML`)
/// already runs this exe with the arguments the settings call
/// for, so the reconcile can leave a matching task alone. The
/// exported form carries the registered command XML-escaped, the
/// same escaping `login_task_xml` applies.
// Only called on Windows; kept for the unit tests on other platforms.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn login_task_matches(exported_xml: &str, exe_path: &Path, headless: bool) -> bool {
    let command = format!(
        "<Command>{}</Command>",
        xml_escape(&exe_path.display().to_string())
    );
    if !exported_xml.contains(&command) {
        return false;
    }
    let has_headless_arg = match login_task_arguments(true) {
        Some(arg) => exported_xml.contains(&format!("<Arguments>{arg}</Arguments>")),
        None => false,
    };
    has_headless_arg == headless
}

/// Registers or removes the login task so it matches the settings,
/// using the current exe path, and clears any Run value left by
/// the versions that used the registry, so the two mechanisms
/// never start the app twice. Returns an error message on failure.
#[cfg(windows)]
pub fn set_start_on_login(enabled: bool, headless: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    if enabled {
        set_run_value(false, false, &exe)?;
        register_login_task(headless, &exe)
    } else {
        delete_login_task()?;
        set_run_value(false, false, &exe)
    }
}

#[cfg(not(windows))]
#[allow(dead_code)]
pub fn set_start_on_login(_enabled: bool, _headless: bool) -> Result<(), String> {
    Err(i18n::t("platform.login_windows_only").to_string())
}

/// If start-on-login is on but the login task is missing or its
/// action differs from the command the settings call for (the exe
/// was moved, or the headless option changed outside the settings
/// UI), re-register it, clear any legacy Run value, and say so in
/// the log. When the setting is off neither the scheduler nor the
/// registry is touched.
#[cfg(windows)]
pub fn reconcile_start_on_login(enabled: bool, headless: bool, logger: &crate::logger::Logger) {
    if !enabled {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let legacy_value_present = get_run_value().is_some();
    let task_matches = query_login_task_xml()
        .map(|xml| login_task_matches(&xml, &exe, headless))
        .unwrap_or(false);
    if task_matches && !legacy_value_present {
        return;
    }
    let registered = register_login_task(headless, &exe);
    let cleaned = set_run_value(false, false, &exe);
    match (registered, cleaned) {
        (Ok(()), Ok(())) => {
            logger.push(i18n::t("log.platform.login_updated"));
        }
        (Err(err), _) | (_, Err(err)) => {
            logger.push(i18n::tf(
                "log.platform.login_update_failed",
                &[("error", &err)],
            ));
        }
    }
}

#[cfg(not(windows))]
pub fn reconcile_start_on_login(_enabled: bool, _headless: bool, _logger: &crate::logger::Logger) {}

/// The current user's SID as a string (S-1-5-21-...), the form
/// the task XML names the user by. A SID needs no resolution at
/// logon and does not depend on the account's display name.
#[cfg(windows)]
fn current_user_sid() -> Result<String, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, HANDLE, HLOCAL};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(i18n::tf(
                "platform.task_user_failed",
                &[("code", &GetLastError().to_string())],
            ));
        }
        let mut size: u32 = 0;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size);
        let mut buffer = vec![0_u8; size as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        );
        if ok == 0 {
            let code = GetLastError();
            CloseHandle(token);
            return Err(i18n::tf(
                "platform.task_user_failed",
                &[("code", &code.to_string())],
            ));
        }
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text: *mut u16 = std::ptr::null_mut();
        let converted = ConvertSidToStringSidW(user.User.Sid, &mut text);
        if converted == 0 {
            let code = GetLastError();
            CloseHandle(token);
            return Err(i18n::tf(
                "platform.task_user_failed",
                &[("code", &code.to_string())],
            ));
        }
        let mut len = 0_usize;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as HLOCAL);
        CloseHandle(token);
        Ok(sid)
    }
}

/// Runs schtasks with no console window and returns its combined
/// output on success, or the output as the error on failure.
/// schtasks prints its errors itself (localized by the OS), so the
/// output is the most specific error text available.
#[cfg(windows)]
fn run_schtasks(args: &[&str]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = Command::new("schtasks.exe")
        .args(args)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| err.to_string())?;
    let stdout = decode_console_text(&output.stdout);
    let stderr = decode_console_text(&output.stderr);
    if output.status.success() {
        Ok(stdout)
    } else {
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        if detail.is_empty() {
            Err(format!("schtasks {}", output.status))
        } else {
            Err(detail.to_string())
        }
    }
}

/// schtasks writes its XML export as UTF-16 when the output is a
/// pipe and plain messages in the console code page; decode the
/// UTF-16 form when the bytes look like it, and lossy UTF-8 (the
/// ASCII-compatible subset covers the messages read here) otherwise.
#[cfg(windows)]
fn decode_console_text(bytes: &[u8]) -> String {
    let body = if bytes.starts_with(&[0xFF, 0xFE]) {
        &bytes[2..]
    } else {
        bytes
    };
    let looks_utf16 = body.len() >= 2 && body[1] == 0;
    if looks_utf16 && body.len() % 2 == 0 {
        let units: Vec<u16> = body
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Writes the generated task XML to a temp file the way schtasks
/// reads it (UTF-16 with a byte order mark) and registers it,
/// replacing any task of the same name.
#[cfg(windows)]
fn register_login_task(headless: bool, exe_path: &Path) -> Result<(), String> {
    let sid = current_user_sid()?;
    let xml = login_task_xml(&sid, exe_path, headless);
    let mut bytes = vec![0xFF_u8, 0xFE];
    for unit in xml.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let file = std::env::temp_dir().join("VRCIgnition-login-task.xml");
    std::fs::write(&file, &bytes).map_err(|err| err.to_string())?;
    let file_arg = file.to_string_lossy().into_owned();
    let result = run_schtasks(&["/Create", "/TN", LOGIN_TASK_NAME, "/XML", &file_arg, "/F"]);
    let _ = std::fs::remove_file(&file);
    result.map(|_| ())
}

/// Deletes the login task. A task that is already gone is the
/// state the caller asked for, so a failed delete counts as
/// success when the follow-up query finds nothing.
#[cfg(windows)]
fn delete_login_task() -> Result<(), String> {
    match run_schtasks(&["/Delete", "/TN", LOGIN_TASK_NAME, "/F"]) {
        Ok(_) => Ok(()),
        Err(err) => {
            if query_login_task_xml().is_none() {
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

/// The registered task's definition XML, or None when no task of
/// the login task's name exists (or the query fails).
#[cfg(windows)]
fn query_login_task_xml() -> Option<String> {
    run_schtasks(&["/Query", "/TN", LOGIN_TASK_NAME, "/XML"]).ok()
}

/// Opens a path or URL with the shell's "open" verb. The error
/// carries the ShellExecuteW result as a number (success is a value
/// above 32); each caller words the failure for its own target.
#[cfg(windows)]
pub(crate) fn shell_open(target: &std::ffi::OsStr) -> Result<(), usize> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    let verb = wide("open");
    let target_w: Vec<u16> = target.encode_wide().chain(std::iter::once(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if (result as usize) > 32 {
        Ok(())
    } else {
        Err(result as usize)
    }
}

/// Reads one string value from HKCU through the two-pass
/// RegQueryValueExW pattern (ask for the size, then read the
/// bytes). The text is cut at the first NUL, as REG_SZ data is
/// NUL-terminated. Shared by the Run value, the installer
/// language, and the Steam path.
#[cfg(windows)]
pub(crate) fn read_hkcu_string(subkey: &str, value_name: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };

    let key_path = wide(subkey);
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
    let value_name = wide(value_name);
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

/// Opens the folder containing `file` in Explorer.
#[cfg(windows)]
pub fn open_folder_of(file: &Path) -> Result<(), String> {
    let dir = file
        .parent()
        .ok_or_else(|| i18n::t("platform.no_parent").to_string())?;
    shell_open(dir.as_os_str()).map_err(|code| {
        i18n::tf(
            "platform.open_folder_failed",
            &[
                ("path", &dir.display().to_string()),
                ("code", &code.to_string()),
            ],
        )
    })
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
    read_hkcu_string(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
        RUN_VALUE_NAME,
    )
}

/// The UI language the installer recorded for this install
/// (HKCU Software\<Product Name>, value "Language": "en" or
/// "ja"), or None when no installer wrote one (portable runs,
/// script installs, installs from before installer languages
/// existed). The app reads it only while the config has no
/// ui_language yet (SPEC 2.12).
#[cfg(windows)]
pub fn installer_language() -> Option<String> {
    read_hkcu_string(&format!("Software\\{}", crate::PRODUCT_NAME), "Language")
        .filter(|v| v == "en" || v == "ja")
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
    fn login_task_xml_names_the_user_and_the_exe() {
        let xml = login_task_xml(
            "S-1-5-21-100-200-300-1001",
            Path::new(r"C:\tools\VRC Ignition.exe"),
            false,
        );
        // The trigger and the principal both name the current
        // user only, by SID.
        assert_eq!(xml.matches("S-1-5-21-100-200-300-1001").count(), 2);
        assert!(xml.contains("<LogonTrigger>"));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(xml.contains("<Command>C:\\tools\\VRC Ignition.exe</Command>"));
        // No headless argument, and no logon delay anywhere: the
        // task fires at logon.
        assert!(!xml.contains("<Arguments>"));
        assert!(!xml.contains("Delay"));
        // The schema default would stop the app after three days.
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
    }

    #[test]
    fn login_task_xml_switches_the_headless_argument() {
        let exe = Path::new(r"C:\tools\VRCIgnition.exe");
        let plain = login_task_xml("S-1-5-21-1", exe, false);
        let headless = login_task_xml("S-1-5-21-1", exe, true);
        assert_eq!(login_task_arguments(false), None);
        assert_eq!(login_task_arguments(true), Some("--headless"));
        assert!(!plain.contains("--headless"));
        assert!(headless.contains("<Arguments>--headless</Arguments>"));
    }

    #[test]
    fn login_task_xml_escapes_the_user_id_and_the_path() {
        let xml = login_task_xml(
            "DOMAIN\\a&b<c>",
            Path::new(r"C:\a&b<c>\VRCIgnition.exe"),
            false,
        );
        assert!(xml.contains("DOMAIN\\a&amp;b&lt;c&gt;"));
        assert!(xml.contains("<Command>C:\\a&amp;b&lt;c&gt;\\VRCIgnition.exe</Command>"));
        assert!(!xml.contains("a&b<c>"));
    }

    #[test]
    fn login_task_matches_reads_an_exported_definition() {
        let exe = Path::new(r"C:\tools\VRC Ignition.exe");
        let plain = login_task_xml("S-1-5-21-1", exe, false);
        let headless = login_task_xml("S-1-5-21-1", exe, true);
        assert!(login_task_matches(&plain, exe, false));
        assert!(!login_task_matches(&plain, exe, true));
        assert!(login_task_matches(&headless, exe, true));
        assert!(!login_task_matches(&headless, exe, false));
        // A different exe (the app moved) does not match.
        let other = Path::new(r"D:\apps\VRCIgnition.exe");
        assert!(!login_task_matches(&plain, other, false));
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
