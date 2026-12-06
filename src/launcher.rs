use std::collections::HashMap;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::config::DestinationConfig;
use crate::i18n;
use crate::logger::Logger;

/// True for files that can be spawned directly. Anything else is opened
/// through the shell association on Windows.
// Only called on Windows; kept for the unit tests on other platforms.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_direct_executable(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com")
}

/// Quotes one argument for a Windows command-line parameter string.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    // Standard quoting: backslashes are doubled only before a quote or at
    // the end, embedded quotes are escaped with a backslash.
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0_usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes * 2 + 1 {
                    out.push('\\');
                }
                backslashes = 0;
                out.push('"');
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(c);
            }
        }
    }
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Joins arguments into one parameter string for ShellExecuteExW.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn join_params(args: &[String]) -> String {
    args.iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

enum ProcessBackend {
    Child(Child),
    #[cfg(windows)]
    Shell(ShellProcess),
}

#[cfg(windows)]
struct ShellProcess {
    // HANDLE stored as usize so the value can move between calls.
    handle: usize,
    pid: u32,
}

struct ManagedProcess {
    name: String,
    exe_path: String,
    backend: ProcessBackend,
    // Windows job object handle (as usize) holding this process, so
    // Stop can terminate the whole tree, including programs a .bat or
    // .py launch started under the tracked process. The job has no
    // kill-on-close limit: closing the handle (app exit, or the entry
    // being dropped after a natural exit) never kills the process.
    // Always None on other platforms.
    #[cfg_attr(not(windows), allow(dead_code))]
    job: Option<usize>,
    /// Named job object for reopening ownership in the next runtime.
    #[cfg(windows)]
    job_name: Option<String>,
    // True only for a process started through the error-740 retry,
    // which runs with administrator rights. This launcher cannot
    // terminate such a process; the stop log says so instead of
    // reporting a plain failure. Always false on other platforms.
    #[cfg_attr(not(windows), allow(dead_code))]
    elevated: bool,
}

/// The log line for a process that exited, from its poll result:
/// the exit line carrying its status, or the bare error text.
fn exit_log_message(name: &str, result: Result<String, String>) -> String {
    match result {
        Ok(status) => i18n::tf(
            "log.launcher.exited",
            &[("name", name), ("status", &status)],
        ),
        Err(err) => format!("[{name}] {err}"),
    }
}

/// The localized exit-status text both process backends report:
/// the code in the locale's words, or the unknown word when the
/// code could not be read (the process has still exited; naming
/// no number is better than inventing one).
fn exit_status_text(code: Option<String>) -> String {
    match code {
        Some(code) => i18n::tf("log.launcher.exit_status", &[("code", &code)]),
        None => i18n::tf("log.launcher.exit_status", &[("code", i18n::t("common.unknown"))]),
    }
}

impl ManagedProcess {
    fn pid(&self) -> u32 {
        match &self.backend {
            ProcessBackend::Child(child) => child.id(),
            #[cfg(windows)]
            ProcessBackend::Shell(shell) => shell.pid,
        }
    }

    /// Some(status text) once the process has exited, None while running.
    fn poll_exit(&mut self) -> Option<Result<String, String>> {
        match &mut self.backend {
            ProcessBackend::Child(child) => match child.try_wait() {
                // The exit code in the locale's words, the same
                // form the shell backend reports, instead of the
                // standard library's English "exit code: N". On
                // Windows the code is always present; the raw
                // Display form remains only for a Unix signal
                // death, which has no code to name.
                Ok(Some(status)) => Some(Ok(match status.code() {
                    Some(code) => exit_status_text(Some(code.to_string())),
                    None => status.to_string(),
                })),
                Ok(None) => None,
                Err(err) => Some(Err(i18n::tf(
                    "log.launcher.status_check_failed",
                    &[("error", &err.to_string())],
                ))),
            },
            #[cfg(windows)]
            ProcessBackend::Shell(shell) => shell.poll_exit(),
        }
    }

    /// Status text when the process already exited on its own.
    fn exited_status(&mut self) -> Option<String> {
        match self.poll_exit() {
            Some(Ok(status)) => Some(status),
            _ => None,
        }
    }

    fn kill(&mut self) -> Result<(), String> {
        #[cfg(windows)]
        if let Some(job) = self.job {
            use windows_sys::Win32::Foundation::HANDLE;
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;

            if unsafe { TerminateJobObject(job as HANDLE, 1) } != 0 {
                // The whole tree is terminated; reap the main process.
                let result = self.reap_main();
                self.close_job();
                return result;
            }
            // Fall through to the per-process kill. The job handle
            // is closed below either way, so a stopped entry never
            // keeps a stale job handle.
        }
        let result = match &mut self.backend {
            ProcessBackend::Child(child) => {
                child.kill().map_err(|err| err.to_string())?;
                let _ = child.wait();
                Ok(())
            }
            #[cfg(windows)]
            ProcessBackend::Shell(shell) => shell.kill(),
        };
        #[cfg(windows)]
        self.close_job();
        result
    }

    /// Closes the job handle, if any, and forgets it. The job has no
    /// kill-on-close limit, so closing the handle never kills the
    /// processes in it.
    #[cfg(windows)]
    fn close_job(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

        if let Some(job) = self.job.take() {
            unsafe { CloseHandle(job as HANDLE) };
        }
    }

    /// Waits for the main process after its whole job was terminated.
    #[cfg(windows)]
    fn reap_main(&mut self) -> Result<(), String> {
        match &mut self.backend {
            ProcessBackend::Child(child) => {
                let _ = child.wait();
                Ok(())
            }
            #[cfg(windows)]
            ProcessBackend::Shell(shell) => {
                shell.reap();
                Ok(())
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ManagedProcess {
    fn drop(&mut self) {
        // No kill-on-close limit was set on the job, so closing
        // the handle leaves the processes running.
        self.close_job();
    }
}

/// Creates a job object and assigns the process to it. Returns the
/// job handle, or None when either step fails (the process then gets
/// the plain per-process stop, as before). Assignment can fail for
/// elevated processes and processes already in a restrictive job.
#[cfg(windows)]
fn job_for_process(
    process: windows_sys::Win32::Foundation::HANDLE,
    app_id: u64,
    pid: u32,
) -> Option<(usize, String)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};

    static JOB_COUNTER: AtomicU64 = AtomicU64::new(1);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let counter = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
    let job_name = format!("Local\\VRCIgnitionJob_{app_id}_{pid}_{nonce}_{counter}");
    let wide_name: Vec<u16> = crate::platform::wide(&job_name);
    let job = unsafe { CreateJobObjectW(std::ptr::null(), wide_name.as_ptr()) };
    if job.is_null() {
        return None;
    }
    if unsafe { AssignProcessToJobObject(job, process) } == 0 {
        unsafe { CloseHandle(job) };
        return None;
    }
    Some((job as usize, job_name))
}

#[cfg(windows)]
fn open_job_object(name: &str) -> Option<usize> {
    use windows_sys::Win32::System::JobObjects::OpenJobObjectW;
    const JOB_OBJECT_TERMINATE: u32 = 0x0008;

    let wide_name: Vec<u16> = crate::platform::wide(name);
    let job = unsafe { OpenJobObjectW(JOB_OBJECT_TERMINATE, 0, wide_name.as_ptr()) };
    (!job.is_null()).then_some(job as usize)
}

#[cfg(windows)]
impl ShellProcess {
    fn handle(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.handle as windows_sys::Win32::Foundation::HANDLE
    }

    fn poll_exit(&mut self) -> Option<Result<String, String>> {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_FAILED, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

        let waited = unsafe { WaitForSingleObject(self.handle(), 0) };
        if waited == WAIT_FAILED {
            return Some(Err(
                i18n::t("log.launcher.status_check_failed_plain").to_string()
            ));
        }
        if waited != WAIT_OBJECT_0 {
            return None;
        }
        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(self.handle(), &mut code) };
        unsafe { CloseHandle(self.handle()) };
        self.handle = 0;
        if ok == 0 {
            Some(Ok(exit_status_text(None)))
        } else {
            Some(Ok(exit_status_text(Some(code.to_string()))))
        }
    }

    fn kill(&mut self) -> Result<(), String> {
        use windows_sys::Win32::System::Threading::TerminateProcess;

        if self.handle == 0 {
            return Ok(());
        }
        let result = unsafe { TerminateProcess(self.handle(), 1) };
        if result == 0 {
            // The handle stays open: the process is still running
            // (an elevated process cannot be terminated from here),
            // and exit polling still needs the handle.
            return Err(std::io::Error::last_os_error().to_string());
        }
        self.reap();
        Ok(())
    }

    /// Waits for the process to end and closes its handle, without
    /// terminating it (used after a job-wide termination).
    fn reap(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        if self.handle == 0 {
            return;
        }
        unsafe {
            WaitForSingleObject(self.handle(), 5000);
            CloseHandle(self.handle());
        }
        self.handle = 0;
    }
}

#[cfg(windows)]
impl Drop for ShellProcess {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;

        if self.handle != 0 {
            unsafe { CloseHandle(self.handle()) };
            self.handle = 0;
        }
    }
}

/// How long a VRChat launch waits for its game process after the
/// bootstrapper exits. EAC normally hands off within seconds; the
/// window only has to cover a slow anti-cheat start.
const VRCHAT_ADOPTION_WINDOW: Duration = Duration::from_secs(60);

/// Whether a launch target is the EAC bootstrapper: a file named
/// launch.exe. Only the VRChat start path produces one (the detected
/// install's bootstrapper, see vrchat.rs); any other file is used as
/// given and tracked directly. The name is split off as text, on
/// either separator, so the answer does not depend on the platform
/// this code is compiled for.
fn is_bootstrapper_path(exe: &str) -> bool {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    name.eq_ignore_ascii_case("launch.exe")
}

/// The game exe a bootstrapper hands off to: VRChat.exe in the same
/// folder, keeping the bootstrapper path's own separator. A
/// bootstrapper path without a folder keeps the bare name.
fn vrchat_game_exe_path(bootstrapper_exe: &str) -> String {
    match bootstrapper_exe.rfind(['\\', '/']) {
        Some(idx) => format!("{}VRChat.exe", &bootstrapper_exe[..=idx]),
        None => "VRChat.exe".to_string(),
    }
}

/// What one adoption poll does, decided from the deadline, the time
/// and the game process the watcher currently reports. A reported
/// game process wins over the deadline: a game that is there when
/// the poll runs is adopted even if the window has just closed.
#[derive(Debug, PartialEq, Eq)]
enum AdoptionDecision {
    Adopt(u32),
    Expire,
    Wait,
}

fn adoption_decision(
    deadline: Instant,
    now: Instant,
    game_pid: Option<u32>,
) -> AdoptionDecision {
    match game_pid {
        Some(pid) => AdoptionDecision::Adopt(pid),
        None if now >= deadline => AdoptionDecision::Expire,
        None => AdoptionDecision::Wait,
    }
}

/// A VRChat launch whose bootstrapper has exited while the game
/// process has not been adopted yet. The bootstrapper exiting is
/// its normal hand-off to VRChat.exe, not the end of the launch, so
/// the entry keeps counting as running until the game process is
/// adopted under the same id or the deadline passes.
struct VrchatAdoption {
    id: u64,
    /// The bootstrapper's exit line, logged only when no game
    /// process appears before the deadline: the launch then failed.
    exit_message: String,
    /// The game exe next to the bootstrapper, named by the adopted
    /// entry and its stop log.
    game_exe: String,
    deadline: Instant,
}

/// How long Stop waits for VRChat to exit on its own after its
/// window was asked to close, before the hard stop takes over.
/// VRChat's own shutdown (world unload, log flush, SteamVR
/// teardown) takes seconds, not tens of seconds.
const VRCHAT_GRACEFUL_STOP_WAIT: Duration = Duration::from_secs(10);

/// The facts the main-window choice judges, gathered from one of
/// a process's top-level windows by the thin Win32 layer. Kept as
/// plain data so the choice itself is a pure function with tests.
#[cfg_attr(not(windows), allow(dead_code))]
struct WindowCandidate {
    /// The window handle, as usize like the other handle stores.
    hwnd: usize,
    /// IsWindowVisible.
    visible: bool,
    /// GetWindow(GW_OWNER) is non-null: a dialog or popup owned by
    /// another window. Closing one of those does not end the app.
    owned: bool,
}

/// Chooses the window a graceful close is posted to: the first
/// visible unowned window, else the first unowned window, else
/// none. A process with no unowned top-level window cannot be
/// asked to close and is stopped the hard way at once.
#[cfg_attr(not(windows), allow(dead_code))]
fn pick_main_window(candidates: &[WindowCandidate]) -> Option<usize> {
    candidates
        .iter()
        .find(|w| w.visible && !w.owned)
        .or_else(|| candidates.iter().find(|w| !w.owned))
        .map(|w| w.hwnd)
}

/// What one graceful-stop poll does, decided from the deadline,
/// the time, and whether the process is still tracked. An exit
/// wins over the deadline: a process that is gone when the poll
/// runs is finished, even if the wait has just run out.
#[derive(Debug, PartialEq, Eq)]
enum GracefulStopDecision {
    Finish,
    ForceStop,
    Wait,
}

fn graceful_stop_decision(
    deadline: Instant,
    now: Instant,
    still_tracked: bool,
) -> GracefulStopDecision {
    match (still_tracked, now >= deadline) {
        (false, _) => GracefulStopDecision::Finish,
        (true, true) => GracefulStopDecision::ForceStop,
        (true, false) => GracefulStopDecision::Wait,
    }
}

/// How beginning a graceful stop went.
enum GracefulBegin {
    /// The process had already exited on its own; its line is
    /// logged and the entry is cleared, exactly as the hard stop
    /// reports that case.
    AlreadyExited,
    /// The close was posted; the wait runs to its deadline.
    Waiting,
    /// No window to ask, or the ask failed: stop the hard way.
    Unavailable,
}

/// A VRChat stop that asked the game window to close and is
/// waiting for the process to exit on its own. The process stays
/// tracked while the wait runs; the exit poll finishes the stop,
/// and the hard stop takes over at the deadline.
struct VrchatGracefulStop {
    id: u64,
    deadline: Instant,
}

/// Asks a process's main window to close (WM_CLOSE) and reports
/// whether the ask was posted. False when the process has no
/// window to ask: the caller then stops it the hard way.
#[cfg(windows)]
fn post_close_request(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, GW_OWNER,
        WM_CLOSE,
    };

    struct EnumState {
        pid: u32,
        windows: Vec<WindowCandidate>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam as *mut EnumState);
        let mut window_pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut window_pid) };
        if window_pid == state.pid {
            state.windows.push(WindowCandidate {
                hwnd: hwnd as usize,
                visible: unsafe { IsWindowVisible(hwnd) } != 0,
                owned: !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null(),
            });
        }
        1
    }

    let mut state = EnumState {
        pid,
        windows: Vec::new(),
    };
    unsafe {
        EnumWindows(
            Some(enum_proc),
            &mut state as *mut EnumState as LPARAM,
        )
    };
    let Some(hwnd) = pick_main_window(&state.windows) else {
        return false;
    };
    (unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) }) != 0
}

#[cfg(not(windows))]
fn post_close_request(_pid: u32) -> bool {
    false
}

#[derive(Default)]
pub struct Launcher {
    processes: HashMap<u64, ManagedProcess>,
    /// The entry whose tracked process is the VRChat bootstrapper:
    /// its exit opens the adoption window instead of ending the
    /// launch. Set by start_vrchat, cleared when the entry leaves
    /// tracking any other way.
    vrchat_bootstrapper: Option<u64>,
    /// A VRChat launch waiting for its game process (see
    /// VrchatAdoption). At most one launch can be in this state.
    vrchat_adoption: Option<VrchatAdoption>,
    /// The entry started as VRChat (through start_vrchat, or
    /// reattached after a handoff and marked): its stop is the
    /// graceful one. Cleared when the entry leaves tracking.
    vrchat_entry: Option<u64>,
    /// A graceful stop in progress for the VRChat entry (see
    /// VrchatGracefulStop). At most one stop can be in this state.
    vrchat_graceful_stop: Option<VrchatGracefulStop>,
}

impl Launcher {
    pub fn is_running(&self, id: u64) -> bool {
        self.processes.contains_key(&id)
            || self.vrchat_adoption.as_ref().is_some_and(|a| a.id == id)
    }

    /// Whether a graceful stop is in progress for the entry: its
    /// window was asked to close and its exit is still pending.
    pub fn is_stopping(&self, id: u64) -> bool {
        self.vrchat_graceful_stop
            .as_ref()
            .is_some_and(|s| s.id == id)
    }

    /// Marks a reattached entry as the VRChat entry, so its stop
    /// is the graceful one like a launch through start_vrchat.
    /// Called by the handoff restore paths for the process they
    /// adopted as VRChat.
    pub fn mark_vrchat_entry(&mut self, id: u64) {
        self.vrchat_entry = Some(id);
    }

    pub fn has_running(&self) -> bool {
        !self.processes.is_empty() || self.vrchat_adoption.is_some()
    }

    /// Polls tracked processes for exits and drives the VRChat
    /// bootstrapper adoption. `vrchat_game_pid` is the game process
    /// the watcher currently reports (its VRChat.exe detection), or
    /// None while no game process is present.
    pub fn poll_exits(&mut self, logger: &Logger, vrchat_game_pid: Option<u32>) {
        let mut finished = Vec::new();
        for (&id, proc) in &mut self.processes {
            if let Some(result) = proc.poll_exit() {
                finished.push((id, exit_log_message(&proc.name, result)));
            }
        }
        for (id, msg) in finished {
            let Some(proc) = self.processes.remove(&id) else {
                continue;
            };
            if self.vrchat_bootstrapper == Some(id) {
                self.vrchat_bootstrapper = None;
                self.vrchat_adoption = Some(VrchatAdoption {
                    id,
                    exit_message: msg,
                    game_exe: vrchat_game_exe_path(&proc.exe_path),
                    deadline: Instant::now() + VRCHAT_ADOPTION_WINDOW,
                });
                continue;
            }
            logger.push(msg);
            // The entry is gone: its VRChat markers go with it. A
            // graceful stop waiting on this exit is finished by it
            // — the line above is the process's own exit line,
            // with its real exit code, as the stop intended.
            if self.vrchat_entry == Some(id) {
                self.vrchat_entry = None;
            }
            if self.vrchat_graceful_stop.as_ref().is_some_and(|s| s.id == id) {
                self.vrchat_graceful_stop = None;
            }
        }

        if let Some(adoption) = self.vrchat_adoption.take() {
            match adoption_decision(adoption.deadline, Instant::now(), vrchat_game_pid) {
                AdoptionDecision::Adopt(pid) => {
                    match self.adopt_existing(
                        adoption.id,
                        pid,
                        "VRChat".to_string(),
                        adoption.game_exe.clone(),
                        None,
                    ) {
                        Ok(()) => logger.push(i18n::tf(
                            "log.launcher.vrchat_adopted",
                            &[("name", "VRChat"), ("pid", &pid.to_string())],
                        )),
                        // The reported process is already gone (or
                        // cannot be opened): keep waiting; the
                        // deadline still ends the window.
                        Err(_) => self.vrchat_adoption = Some(adoption),
                    }
                }
                AdoptionDecision::Expire => logger.push(adoption.exit_message),
                AdoptionDecision::Wait => self.vrchat_adoption = Some(adoption),
            }
        }

        if let Some(pending) = self.vrchat_graceful_stop.take() {
            let still_tracked = self.processes.contains_key(&pending.id);
            match graceful_stop_decision(pending.deadline, Instant::now(), still_tracked) {
                // The exit above already logged the process's own
                // exit line; the stop is done.
                GracefulStopDecision::Finish => {}
                // The wait ran out with the process still running:
                // the hard stop takes over, exactly as a stop
                // before the graceful path existed.
                GracefulStopDecision::ForceStop => {
                    let name = self.tracked_name(pending.id);
                    self.stop_hard(pending.id, &name, logger);
                }
                GracefulStopDecision::Wait => self.vrchat_graceful_stop = Some(pending),
            }
        }
    }

    /// The tracked name of an entry, for log lines written where
    /// the caller did not supply one. Only the VRChat entry can
    /// need this (the graceful stop's fallback), so an untracked
    /// id falls back to its name.
    fn tracked_name(&self, id: u64) -> String {
        self.processes
            .get(&id)
            .map(|proc| proc.name.clone())
            .unwrap_or_else(|| "VRChat".to_string())
    }

    pub fn start(&mut self, id: u64, cfg: &DestinationConfig, listen_port: u16, logger: &Logger) {
        if self.processes.contains_key(&id) {
            logger.push(i18n::tf(
                "log.launcher.already_running",
                &[("name", &cfg.name)],
            ));
            return;
        }

        let exe = cfg.exe_path.trim();
        if exe.is_empty() {
            logger.push(i18n::tf("log.launcher.empty_path", &[("name", &cfg.name)]));
            return;
        }

        let args = build_args(&cfg.args_template, cfg.host.trim(), cfg.port, listen_port);
        // With no working directory set, the app starts in the folder
        // its file is in, not in whatever folder this launcher was
        // started from (a login start has no meaningful one).
        let explicit_wd = cfg
            .working_dir
            .as_deref()
            .map(str::trim)
            .filter(|wd| !wd.is_empty());
        let default_wd;
        let working_dir: Option<&str> = match explicit_wd {
            Some(wd) => Some(wd),
            None => {
                default_wd = default_working_dir(exe);
                default_wd.as_deref()
            }
        };

        #[cfg(windows)]
        if !is_direct_executable(exe) {
            match shell_start(exe, &args, working_dir) {
                Ok(shell) => {
                    let (job, job_name) = job_for_process(shell.handle(), id, shell.pid)
                        .map(|(handle, name)| (Some(handle), Some(name)))
                        .unwrap_or((None, None));
                    self.register_started(
                        id,
                        ManagedProcess {
                            name: cfg.name.clone(),
                            exe_path: exe.to_string(),
                            backend: ProcessBackend::Shell(shell),
                            job,
                            job_name,
                            elevated: false,
                        },
                        logger,
                    );
                }
                Err(err) => {
                    logger.push(i18n::tf(
                        "log.launcher.start_failed",
                        &[
                            ("name", &cfg.name),
                            ("exe", exe),
                            ("error", &err.to_string()),
                        ],
                    ));
                }
            }
            return;
        }

        self.spawn_direct(id, &cfg.name.clone(), exe, &args, working_dir, logger);
    }

    /// Registers a started process and logs the start. The one
    /// place the three start paths converge — shell association,
    /// direct spawn, and the error-740 retry — so the tracking
    /// and the start line cannot drift apart. A process from the
    /// 740 retry is elevated, and its start line is the admin
    /// form, which warns that Stop cannot terminate it.
    fn register_started(&mut self, id: u64, proc: ManagedProcess, logger: &Logger) {
        let pid = proc.pid();
        let name = proc.name.clone();
        let exe = proc.exe_path.clone();
        let elevated = proc.elevated;
        self.processes.insert(id, proc);
        if elevated {
            logger.push(i18n::tf(
                "log.launcher.started_admin",
                &[("name", &name), ("pid", &pid.to_string()), ("exe", &exe)],
            ));
        } else {
            logger.push(i18n::tf(
                "log.launcher.started",
                &[("name", &name), ("pid", &pid.to_string()), ("exe", &exe)],
            ));
        }
    }

    /// Starts VRChat.exe directly with a prebuilt argument list. The
    /// process is tracked under `id` like any launched app, and the
    /// entry is marked as the VRChat entry: its Stop is the graceful
    /// one (see stop). When the target is the EAC bootstrapper
    /// (launch.exe), the entry is also marked as the bootstrapper:
    /// the bootstrapper exits as soon as it has started the game, and
    /// that exit opens the adoption window (see poll_exits) instead
    /// of ending the launch.
    pub fn start_vrchat(&mut self, id: u64, exe: &str, args: &[String], logger: &Logger) {
        if self.is_running(id) {
            logger.push(i18n::tf(
                "log.launcher.already_running",
                &[("name", "VRChat")],
            ));
            return;
        }
        let working_dir = default_working_dir(exe);
        self.spawn_direct(id, "VRChat", exe, args, working_dir.as_deref(), logger);
        if self.processes.contains_key(&id) {
            self.vrchat_entry = Some(id);
            if is_bootstrapper_path(exe) {
                self.vrchat_bootstrapper = Some(id);
            }
        }
    }

    /// Spawns an exe directly (no shell association) and tracks it.
    /// Shared by app starts and the VRChat start.
    fn spawn_direct(
        &mut self,
        id: u64,
        name: &str,
        exe: &str,
        args: &[String],
        working_dir: Option<&str>,
        logger: &Logger,
    ) {
        let mut cmd = Command::new(exe);
        cmd.args(args);
        if let Some(wd) = working_dir {
            cmd.current_dir(wd);
        }

        match cmd.spawn() {
            Ok(child) => {
                #[cfg(windows)]
                let (job, job_name) = {
                    use std::os::windows::io::AsRawHandle;
                    job_for_process(
                        child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                        id,
                        child.id(),
                    )
                    .map(|(handle, name)| (Some(handle), Some(name)))
                    .unwrap_or((None, None))
                };
                #[cfg(not(windows))]
                let job = None;
                self.register_started(
                    id,
                    ManagedProcess {
                        name: name.to_string(),
                        exe_path: exe.to_string(),
                        backend: ProcessBackend::Child(child),
                        job,
                        #[cfg(windows)]
                        job_name,
                        elevated: false,
                    },
                    logger,
                );
            }
            Err(err) => {
                // ERROR_ELEVATION_REQUIRED: the file's manifest asks
                // for administrator rights, which CreateProcess cannot
                // grant. ShellExecuteEx shows the UAC prompt instead.
                // The elevated process runs outside this launcher's
                // control: it is tracked for exit, but Stop cannot
                // terminate it.
                #[cfg(windows)]
                if err.raw_os_error() == Some(740) {
                    match shell_start(exe, args, working_dir) {
                        Ok(shell) => {
                            let (job, job_name) = job_for_process(shell.handle(), id, shell.pid)
                                .map(|(handle, name)| (Some(handle), Some(name)))
                                .unwrap_or((None, None));
                            self.register_started(
                                id,
                                ManagedProcess {
                                    name: name.to_string(),
                                    exe_path: exe.to_string(),
                                    backend: ProcessBackend::Shell(shell),
                                    job,
                                    job_name,
                                    elevated: true,
                                },
                                logger,
                            );
                        }
                        Err(shell_err) => {
                            logger.push(i18n::tf(
                                "log.launcher.start_failed",
                                &[("name", name), ("exe", exe), ("error", &shell_err)],
                            ));
                        }
                    }
                    return;
                }
                logger.push(i18n::tf(
                    "log.launcher.start_failed",
                    &[("name", name), ("exe", exe), ("error", &err.to_string())],
                ));
            }
        }
    }

    /// Ids of all processes this launcher started and still tracks.
    /// A VRChat launch waiting for its game process is included, so
    /// a stop-all also cancels the pending adoption.
    pub fn running_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.processes.keys().copied().collect();
        if let Some(adoption) = &self.vrchat_adoption {
            ids.push(adoption.id);
        }
        ids
    }

    /// The tracked app IDs and process IDs, used only during a
    /// same-user handoff to another VRC Ignition process.
    pub fn running_processes(&self) -> Vec<(u64, u32, Option<String>)> {
        self.processes
            .iter()
            .map(|(&id, proc)| {
                #[cfg(windows)]
                let job_name = proc.job_name.clone();
                #[cfg(not(windows))]
                let job_name = None;
                (id, proc.pid(), job_name)
            })
            .collect()
    }

    /// Reattaches management to an already-running process after a
    /// GUI/headless transition. The process itself is not restarted.
    pub fn adopt_existing(
        &mut self,
        id: u64,
        pid: u32,
        name: String,
        exe_path: String,
        job_name: Option<String>,
    ) -> Result<(), String> {
        if self.processes.contains_key(&id) {
            return Ok(());
        }
        // The adopted process is tracked directly; a bootstrapper
        // marker for the same id must not outlive it.
        if self.vrchat_bootstrapper == Some(id) {
            self.vrchat_bootstrapper = None;
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
            };
            const SYNCHRONIZE: u32 = 0x0010_0000;

            let access = SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
            let handle = unsafe { OpenProcess(access, 0, pid) };
            if handle.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let job = job_name.as_deref().and_then(open_job_object);
            let job_name = if job.is_some() { job_name } else { None };
            self.processes.insert(
                id,
                ManagedProcess {
                    name,
                    exe_path,
                    backend: ProcessBackend::Shell(ShellProcess {
                        handle: handle as usize,
                        pid,
                    }),
                    // Reopen the named job when it survived the handoff;
                    // a missing job falls back to per-process management.
                    job,
                    job_name,
                    elevated: false,
                },
            );
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (pid, name, exe_path, job_name);
            Err("process adoption is only supported on Windows".to_string())
        }
    }

    /// Stops every process this launcher started and still tracks.
    pub fn stop_all(&mut self, logger: &Logger) {
        // The VRChat entry stops through its graceful path even
        // here: stop_all runs on the way out (app exit, headless
        // shutdown), where no exit poll runs again, so its wait is
        // finished synchronously instead of being left pending.
        let vrchat = self.vrchat_entry.filter(|&id| {
            self.processes.contains_key(&id)
                || self.vrchat_graceful_stop.as_ref().is_some_and(|s| s.id == id)
        });
        if let Some(id) = vrchat {
            self.stop_vrchat(id, logger);
        }
        let targets: Vec<(u64, String)> = self
            .running_ids()
            .into_iter()
            .filter(|&id| Some(id) != self.vrchat_entry)
            .filter_map(|id| self.processes.get(&id).map(|proc| (id, proc.name.clone())))
            .collect();
        for (id, name) in targets {
            self.stop(id, &name, logger);
        }
    }

    /// Stops one tracked process. Returns true when the app ended
    /// up stopped: terminated by this call, or already exited on
    /// its own. For the VRChat entry, a graceful stop this call
    /// begins also counts (see below): the exit poll finishes it,
    /// with the hard stop at the deadline. Returns false when the
    /// app was not tracked, and when the stop failed — in that
    /// case the process stays tracked, so it is not counted as
    /// stopped anywhere and Stop can be retried.
    pub fn stop(&mut self, id: u64, name: &str, logger: &Logger) -> bool {
        // A VRChat launch still waiting for its game process has no
        // process to terminate yet: stopping cancels the adoption.
        // The game may still appear afterwards; it is then untracked,
        // like a launch through the Steam protocol.
        if self.vrchat_adoption.as_ref().is_some_and(|a| a.id == id) {
            let adoption = self.vrchat_adoption.take().expect("checked above");
            if self.vrchat_entry == Some(id) {
                self.vrchat_entry = None;
            }
            logger.push(i18n::tf(
                "log.launcher.stopped",
                &[("name", name), ("path", &adoption.game_exe)],
            ));
            return true;
        }

        // The VRChat entry is asked to close first, so its exit
        // reads as a normal quit to other tools instead of a crash.
        // Every other entry stops the hard way at once, as before.
        if self.vrchat_entry == Some(id) && self.processes.contains_key(&id) {
            if self.vrchat_graceful_stop.as_ref().is_some_and(|s| s.id == id) {
                // Stop pressed again during the wait: force the
                // hard stop now instead of waiting out the deadline.
                self.vrchat_graceful_stop = None;
            } else {
                match self.begin_graceful_stop(id, name, logger) {
                    GracefulBegin::AlreadyExited | GracefulBegin::Waiting => return true,
                    GracefulBegin::Unavailable => {}
                }
            }
        }
        self.stop_hard(id, name, logger)
    }

    /// Begins the VRChat entry's graceful stop: asks the game
    /// process's main window to close and starts the wait the exit
    /// poll finishes (see poll_exits). A process that already
    /// exited on its own is reported the same way the hard stop
    /// reports that case.
    fn begin_graceful_stop(&mut self, id: u64, name: &str, logger: &Logger) -> GracefulBegin {
        let Some(proc) = self.processes.get_mut(&id) else {
            return GracefulBegin::Unavailable;
        };
        if let Some(status) = proc.exited_status() {
            self.processes.remove(&id);
            if self.vrchat_entry == Some(id) {
                self.vrchat_entry = None;
            }
            logger.push(i18n::tf(
                "log.launcher.already_exited",
                &[("name", name), ("status", &status)],
            ));
            return GracefulBegin::AlreadyExited;
        }
        let pid = proc.pid();
        if !post_close_request(pid) {
            return GracefulBegin::Unavailable;
        }
        self.vrchat_graceful_stop = Some(VrchatGracefulStop {
            id,
            deadline: Instant::now() + VRCHAT_GRACEFUL_STOP_WAIT,
        });
        logger.push(i18n::tf(
            "log.launcher.close_requested",
            &[("name", name)],
        ));
        GracefulBegin::Waiting
    }

    /// Stops the VRChat entry completely, waiting out the graceful
    /// window on the spot: used by stop_all, whose callers are on
    /// their way out, so no exit poll will run again to finish a
    /// wait begun here. The wait is the same one stop begins,
    /// polled in short sleeps; the hard stop follows if the
    /// process outlives it.
    fn stop_vrchat(&mut self, id: u64, logger: &Logger) -> bool {
        let name = self.tracked_name(id);
        if !self.vrchat_graceful_stop.as_ref().is_some_and(|s| s.id == id) {
            match self.begin_graceful_stop(id, &name, logger) {
                GracefulBegin::AlreadyExited => return true,
                GracefulBegin::Waiting => {}
                GracefulBegin::Unavailable => return self.stop_hard(id, &name, logger),
            }
        }
        let deadline = self
            .vrchat_graceful_stop
            .as_ref()
            .map(|s| s.deadline)
            .expect("the wait is in progress");
        loop {
            let result = self
                .processes
                .get_mut(&id)
                .and_then(|proc| proc.poll_exit());
            match result {
                Some(result) => {
                    self.processes.remove(&id);
                    self.vrchat_graceful_stop = None;
                    if self.vrchat_entry == Some(id) {
                        self.vrchat_entry = None;
                    }
                    logger.push(exit_log_message(&name, result));
                    return true;
                }
                None => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        self.vrchat_graceful_stop = None;
        self.stop_hard(id, &name, logger)
    }

    /// The hard stop every entry except VRChat gets, and VRChat's
    /// fallback: terminate the tracked process (its whole job tree
    /// where it has one) and log the outcome. A failed stop puts
    /// the process back under tracking.
    fn stop_hard(&mut self, id: u64, name: &str, logger: &Logger) -> bool {
        let Some(mut proc) = self.processes.remove(&id) else {
            return false;
        };

        let stopped = if let Some(status) = proc.exited_status() {
            logger.push(i18n::tf(
                "log.launcher.already_exited",
                &[("name", name), ("status", &status)],
            ));
            true
        } else {
            match proc.kill() {
                Ok(()) => {
                    logger.push(i18n::tf(
                        "log.launcher.stopped",
                        &[("name", name), ("path", &proc.exe_path)],
                    ));
                    true
                }
                Err(err) => {
                    if proc.elevated {
                        logger.push(i18n::tf(
                            "log.launcher.stop_failed_admin",
                            &[("name", name), ("path", &proc.exe_path)],
                        ));
                    } else {
                        logger.push(i18n::tf(
                            "log.launcher.stop_failed",
                            &[("name", name), ("path", &proc.exe_path), ("error", &err)],
                        ));
                    }
                    self.processes.insert(id, proc);
                    false
                }
            }
        };
        // The entry is gone for good: markers left behind would
        // misread the next launch under the same id. A failed stop
        // reinserts the process and keeps the markers.
        if stopped {
            if self.vrchat_bootstrapper == Some(id) {
                self.vrchat_bootstrapper = None;
            }
            if self.vrchat_entry == Some(id) {
                self.vrchat_entry = None;
            }
            if self.vrchat_graceful_stop.as_ref().is_some_and(|s| s.id == id) {
                self.vrchat_graceful_stop = None;
            }
        }
        stopped
    }
}

/// Opens a file through its shell association and returns the process.
#[cfg(windows)]
fn shell_start(
    file: &str,
    args: &[String],
    working_dir: Option<&str>,
) -> Result<ShellProcess, String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Threading::GetProcessId;
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };

    let verb = crate::platform::wide("open");
    let file_w = crate::platform::wide(file);
    let params = join_params(args);
    let params_w = crate::platform::wide(&params);
    let dir_w = working_dir.map(crate::platform::wide);

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file_w.as_ptr();
    info.lpParameters = if params.is_empty() {
        std::ptr::null()
    } else {
        params_w.as_ptr()
    };
    info.lpDirectory = dir_w
        .as_ref()
        .map(|d| d.as_ptr())
        .unwrap_or(std::ptr::null());
    info.nShow = 1; // SW_SHOWNORMAL

    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(i18n::tf(
            "log.launcher.shell_failed",
            &[(
                "error",
                &std::io::Error::from_raw_os_error(code as i32).to_string(),
            )],
        ));
    }
    if info.hProcess.is_null() {
        return Err(i18n::t("log.launcher.shell_no_handle").to_string());
    }
    let pid = unsafe { GetProcessId(info.hProcess) };
    if pid == 0 {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe { CloseHandle(info.hProcess) };
        return Err(i18n::t("log.launcher.shell_no_pid").to_string());
    }
    Ok(ShellProcess {
        handle: info.hProcess as usize,
        pid,
    })
}

/// The folder a launched app starts in when its entry sets no
/// working directory: the folder containing the app's file. None
/// when the path has no parent (a bare file name), in which case the
/// spawn keeps the inherited folder as before.
fn default_working_dir(exe: &str) -> Option<String> {
    let parent = Path::new(exe).parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    Some(parent.to_string_lossy().to_string())
}

const SRC_IP: &str = "127.0.0.1";

/// Splits the template and expands the placeholders defined in SPEC
/// section 2.3, plus the legacy aliases.
pub fn build_args(template: &str, host: &str, port: u16, listen_port: u16) -> Vec<String> {
    let rcv_port = port.to_string();
    let src_port = listen_port.to_string();
    let replacements = [
        ("{RcvPort}", rcv_port.as_str()),
        ("{RcvIp}", host),
        ("{SrcPort}", src_port.as_str()),
        ("{SrcIp}", SRC_IP),
        ("{port}", rcv_port.as_str()),
        ("{host}", host),
    ];

    split_args(template)
        .into_iter()
        .map(|arg| replace_placeholders(&arg, &replacements))
        .collect()
}

fn replace_placeholders(input: &str, replacements: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if let Some((token, value)) = replacements
            .iter()
            .find(|(token, _)| rest.starts_with(token))
        {
            out.push_str(value);
            rest = &rest[token.len()..];
        } else if let Some(c) = rest.chars().next() {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// Splits arguments the Windows way (CommandLineToArgvW): only double
/// quotes group words, and single quotes are literal characters.
/// Backslashes are literal except before a double quote: a run of
/// backslashes before a quote yields half as many literal backslashes,
/// and the quote is a literal character when the run is odd, or a
/// grouping toggle when it is even.
pub(crate) fn split_args(template: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut count = 1_usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    count += 1;
                }
                if chars.peek() == Some(&'"') {
                    chars.next();
                    for _ in 0..count / 2 {
                        current.push('\\');
                    }
                    if count % 2 == 1 {
                        current.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                } else {
                    for _ in 0..count {
                        current.push('\\');
                    }
                }
                has_token = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token || !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            _ => {
                current.push(c);
                has_token = true;
            }
        }
    }

    if has_token || !current.is_empty() {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_classification() {
        assert!(is_direct_executable(r"C:\tools\app.exe"));
        assert!(is_direct_executable(r"C:\tools\app.EXE"));
        assert!(is_direct_executable(r"C:\tools\app.com"));
        assert!(is_direct_executable(r"C:\tools\app.Com"));
        assert!(!is_direct_executable(r"C:\tools\script.py"));
        assert!(!is_direct_executable(r"C:\tools\script.bat"));
        assert!(!is_direct_executable(r"C:\tools\script.ps1"));
        assert!(!is_direct_executable(r"C:\tools\noextension"));
        assert!(!is_direct_executable(""));
    }

    #[test]
    fn default_working_dir_is_the_files_folder() {
        assert_eq!(
            default_working_dir("C:/tools/app.exe"),
            Some("C:/tools".to_string())
        );
        assert_eq!(
            default_working_dir("C:/tools/sub dir/run.py"),
            Some("C:/tools/sub dir".to_string())
        );
        // A bare file name has no folder to default to.
        assert_eq!(default_working_dir("app.exe"), None);
        assert_eq!(default_working_dir(""), None);
    }

    #[test]
    fn quoting_plain_args_stay_unquoted() {
        assert_eq!(quote_arg("abc"), "abc");
        assert_eq!(quote_arg(r"C:\path\file"), r"C:\path\file");
        assert_eq!(
            join_params(&["/ReceivePort:9001".to_string()]),
            "/ReceivePort:9001"
        );
    }

    #[test]
    fn quoting_args_with_spaces_or_empty() {
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(
            join_params(&["a b".to_string(), "c".to_string()]),
            "\"a b\" c"
        );
    }

    #[test]
    fn quoting_embedded_quotes_and_trailing_backslash() {
        assert_eq!(quote_arg("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote_arg(r"C:\a b\"), r#""C:\a b\\""#);
    }

    #[test]
    fn quoting_single_quotes_need_no_quoting() {
        assert_eq!(quote_arg("it's"), "it's");
    }

    #[test]
    fn split_args_groups_only_on_double_quotes() {
        assert_eq!(
            split_args(r#"/path "a b" c"#),
            vec!["/path".to_string(), "a b".to_string(), "c".to_string()]
        );
        assert_eq!(split_args(""), Vec::<String>::new());
        assert_eq!(
            split_args(r"C:\tools\app.exe /flag"),
            vec![r"C:\tools\app.exe".to_string(), "/flag".to_string()]
        );
    }

    #[test]
    fn split_args_backslash_before_quote_follows_windows_rules() {
        // An odd run makes the quote a literal character.
        assert_eq!(split_args(r#""a\"b""#), vec!["a\"b".to_string()]);
        // An even run yields half the backslashes and the quote groups.
        assert_eq!(
            split_args(r#""C:\dir\\" x"#),
            vec!["C:\\dir\\".to_string(), "x".to_string()]
        );
        // Backslashes not before a quote are kept as they are.
        assert_eq!(split_args(r"C:\a\\b"), vec![r"C:\a\\b".to_string()]);
    }

    #[test]
    fn split_args_roundtrips_quote_arg_output() {
        // quote_arg escapes a trailing backslash as \\ before the closing
        // quote; split_args must read that back as the original argument.
        let original = r"C:\a b\";
        let quoted = quote_arg(original);
        assert_eq!(split_args(&quoted), vec![original.to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn stop_reports_whether_the_app_stopped() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        // An app this launcher does not track did not stop.
        assert!(!launcher.stop(99, "Ghost", &logger));

        let cfg = DestinationConfig {
            name: "Sleeper".to_string(),
            exe_path: "sleep".to_string(),
            args_template: "30".to_string(),
            ..Default::default()
        };
        launcher.start(1, &cfg, 9001, &logger);
        assert!(launcher.stop(1, "Sleeper", &logger));
        assert!(!launcher.is_running(1));
    }

    #[cfg(unix)]
    #[test]
    fn stop_all_stops_every_tracked_process() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let cfg = DestinationConfig {
            name: "Sleeper".to_string(),
            exe_path: "sleep".to_string(),
            args_template: "30".to_string(),
            ..Default::default()
        };
        launcher.start(1, &cfg, 9001, &logger);
        launcher.start(2, &cfg, 9001, &logger);
        assert_eq!(launcher.running_ids().len(), 2);

        launcher.stop_all(&logger);
        assert!(!launcher.has_running());
    }

    #[test]
    fn bootstrapper_path_matching() {
        assert!(is_bootstrapper_path(r"C:\Steam\steamapps\common\VRChat\launch.exe"));
        assert!(is_bootstrapper_path(r"C:\VRChat\LAUNCH.EXE"));
        assert!(is_bootstrapper_path("launch.exe"));
        assert!(!is_bootstrapper_path(r"C:\VRChat\VRChat.exe"));
        assert!(!is_bootstrapper_path(r"C:\tools\mylaunch.exe"));
        assert!(!is_bootstrapper_path(""));
    }

    #[test]
    fn game_exe_path_is_the_bootstrappers_sibling() {
        assert_eq!(
            vrchat_game_exe_path(r"C:\Steam\steamapps\common\VRChat\launch.exe"),
            r"C:\Steam\steamapps\common\VRChat\VRChat.exe"
        );
        // No folder to take the sibling from: the bare name.
        assert_eq!(vrchat_game_exe_path("launch.exe"), "VRChat.exe");
    }

    #[test]
    fn adoption_adopts_a_reported_game_process() {
        let now = Instant::now();
        // Inside the window.
        assert_eq!(
            adoption_decision(now + Duration::from_secs(60), now, Some(1234)),
            AdoptionDecision::Adopt(1234)
        );
        // A game process reported as the window closes is still
        // adopted: it is there when the poll runs.
        assert_eq!(
            adoption_decision(now, now, Some(1234)),
            AdoptionDecision::Adopt(1234)
        );
    }

    #[test]
    fn adoption_waits_inside_the_window_and_expires_at_the_deadline() {
        let now = Instant::now();
        assert_eq!(
            adoption_decision(now + Duration::from_secs(60), now, None),
            AdoptionDecision::Wait
        );
        assert_eq!(
            adoption_decision(now, now, None),
            AdoptionDecision::Expire
        );
        assert_eq!(
            adoption_decision(now - Duration::from_secs(1), now, None),
            AdoptionDecision::Expire
        );
    }

    fn window(hwnd: usize, visible: bool, owned: bool) -> WindowCandidate {
        WindowCandidate {
            hwnd,
            visible,
            owned,
        }
    }

    #[test]
    fn main_window_choice_prefers_a_visible_unowned_window() {
        // The visible main window wins over an invisible unowned
        // one listed before it, and over owned popups.
        let candidates = [
            window(10, false, false),
            window(11, true, true),
            window(12, true, false),
        ];
        assert_eq!(pick_main_window(&candidates), Some(12));
        // The first visible unowned window wins when several fit.
        let candidates = [window(20, true, false), window(21, true, false)];
        assert_eq!(pick_main_window(&candidates), Some(20));
    }

    #[test]
    fn main_window_choice_falls_back_to_an_unowned_window() {
        // Nothing visible: an unowned window still takes the close
        // (a minimized main window is invisible but unowned).
        let candidates = [window(10, false, true), window(11, false, false)];
        assert_eq!(pick_main_window(&candidates), Some(11));
    }

    #[test]
    fn main_window_choice_skips_owned_windows() {
        // Owned windows alone cannot be asked to close the app.
        let candidates = [window(10, true, true), window(11, false, true)];
        assert_eq!(pick_main_window(&candidates), None);
        assert_eq!(pick_main_window(&[]), None);
    }

    #[test]
    fn graceful_stop_finishes_when_the_process_exits() {
        let now = Instant::now();
        // Exited inside the wait.
        assert_eq!(
            graceful_stop_decision(now + VRCHAT_GRACEFUL_STOP_WAIT, now, false),
            GracefulStopDecision::Finish
        );
        // An exit noticed as the wait runs out still finishes the
        // stop: the process is gone, so there is nothing to force.
        assert_eq!(
            graceful_stop_decision(now, now, false),
            GracefulStopDecision::Finish
        );
    }

    #[test]
    fn graceful_stop_waits_then_forces_the_hard_stop() {
        let now = Instant::now();
        assert_eq!(
            graceful_stop_decision(now + VRCHAT_GRACEFUL_STOP_WAIT, now, true),
            GracefulStopDecision::Wait
        );
        assert_eq!(
            graceful_stop_decision(now, now, true),
            GracefulStopDecision::ForceStop
        );
        assert_eq!(
            graceful_stop_decision(now - Duration::from_secs(1), now, true),
            GracefulStopDecision::ForceStop
        );
    }

    #[test]
    fn split_args_single_quotes_are_literal() {
        // Before the fix, '...' grouped words like double quotes. Now the
        // quotes are passed through and the words split on whitespace.
        assert_eq!(
            split_args("'a b'"),
            vec!["'a".to_string(), "b'".to_string()]
        );
        assert_eq!(
            build_args("name='x y' {port}", "127.0.0.1", 9001, 9001),
            vec!["name='x".to_string(), "y'".to_string(), "9001".to_string()]
        );
    }
}
