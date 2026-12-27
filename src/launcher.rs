use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::config::{DestinationConfig, VrchatArgs};
use crate::i18n;
use crate::logger::Logger;

/// Launcher tracking id for VRChat itself. Registered apps use small
/// sequential ids, so u64::MAX can never collide with one.
pub const VRCHAT_ENTRY_ID: u64 = u64::MAX;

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
    /// A process this launcher did not start, adopted by pid
    /// (see Launcher::start). Windows adoption holds a process
    /// handle instead (the Shell backend), so this form is for
    /// other platforms.
    #[cfg(not(windows))]
    Adopted(u32),
}

/// Normalizes an executable path for comparison: quotes and the
/// extended-length prefix come off, separators unify, `.` and
/// `..` resolve lexically, and case folds (Windows paths are
/// case-insensitive; folding elsewhere only risks matching two
/// files whose names differ by case alone, which the registered
/// path naming one of them makes a non-issue in practice).
fn normalize_exe_path(path: &str) -> String {
    let path = path.trim().trim_matches('"');
    let path = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\\.\"))
        .unwrap_or(path);
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("\\").to_lowercase()
}

/// The pid of an already-running process for the same executable
/// file, whoever started it, or None. Only a path (not a bare
/// file name) can identify the file, and on Windows only a
/// directly spawnable file: a shell-association target (.bat,
/// .py) runs under an interpreter whose executable is not the
/// registered file, so it cannot be matched this way. Processes
/// this launcher already tracks and this process itself never
/// count. When several match (duplicates left from before this
/// check existed), the longest-running one is adopted; the rest
/// are left alone.
fn existing_process_pid(exe: &str, tracked_pids: &[u32]) -> Option<u32> {
    if !exe.contains(['\\', '/']) {
        return None;
    }
    #[cfg(windows)]
    if !is_direct_executable(exe) {
        return None;
    }
    let wanted = normalize_exe_path(exe);
    let mut sys = sysinfo::System::new();
    sys.refresh_processes_specifics(
        sysinfo::ProcessRefreshKind::new().with_exe(sysinfo::UpdateKind::Always),
    );
    let own_pid = std::process::id();
    sys.processes()
        .iter()
        .filter(|(pid, _)| pid.as_u32() != own_pid && !tracked_pids.contains(&pid.as_u32()))
        .filter(|(_, proc_info)| {
            proc_info
                .exe()
                .is_some_and(|path| normalize_exe_path(&path.to_string_lossy()) == wanted)
        })
        .min_by_key(|(_, proc_info)| proc_info.start_time())
        .map(|(pid, _)| pid.as_u32())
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
        None => i18n::tf(
            "log.launcher.exit_status",
            &[("code", i18n::t("common.unknown"))],
        ),
    }
}

/// How long Stop waits for a terminated process to actually
/// exit before giving up on the wait. The wait runs on the
/// caller's thread (a manual Stop, a trigger's stop, stop_all),
/// so it must never be open-ended: a process lingering in its
/// own teardown would otherwise hold the whole app. Matches
/// the bound ShellProcess::reap has always had.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// The interval the bounded kill wait polls at: short enough
/// that a process exiting promptly is noticed at once, long
/// enough that the loop is not a busy spin.
const KILL_WAIT_POLL: Duration = Duration::from_millis(50);

/// What one bounded kill-wait poll does, decided from the
/// deadline, the time, and whether the process has exited.
/// An exit wins over the deadline, as in
/// graceful_stop_decision: a process that is gone when the
/// poll runs counts as exited, even if the wait has just
/// run out.
#[derive(Debug, PartialEq, Eq)]
enum KillWaitDecision {
    Exited,
    TimedOut,
    Wait,
}

fn kill_wait_decision(deadline: Instant, now: Instant, exited: bool) -> KillWaitDecision {
    match (exited, now >= deadline) {
        (true, _) => KillWaitDecision::Exited,
        (false, true) => KillWaitDecision::TimedOut,
        (false, false) => KillWaitDecision::Wait,
    }
}

/// Waits for a terminated child to exit, up to KILL_WAIT.
/// True when the child exited inside the wait; false when the
/// wait ran out with the child still going (its teardown is
/// left to finish on its own; the entry is already being
/// dropped). A status check that errors counts as exited:
/// there is nothing left to wait for.
fn wait_child_bounded(child: &mut Child) -> bool {
    let deadline = Instant::now() + KILL_WAIT;
    loop {
        let exited = !matches!(child.try_wait(), Ok(None));
        match kill_wait_decision(deadline, Instant::now(), exited) {
            KillWaitDecision::Exited => return true,
            KillWaitDecision::TimedOut => return false,
            KillWaitDecision::Wait => std::thread::sleep(KILL_WAIT_POLL),
        }
    }
}

impl ManagedProcess {
    fn pid(&self) -> u32 {
        match &self.backend {
            ProcessBackend::Child(child) => child.id(),
            #[cfg(windows)]
            ProcessBackend::Shell(shell) => shell.pid,
            #[cfg(not(windows))]
            ProcessBackend::Adopted(pid) => *pid,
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
            #[cfg(not(windows))]
            ProcessBackend::Adopted(pid) => {
                let sys_pid = sysinfo::Pid::from_u32(*pid);
                let mut sys = sysinfo::System::new();
                sys.refresh_process_specifics(sys_pid, sysinfo::ProcessRefreshKind::new());
                // No exit code is available for a process this
                // launcher did not start; the unknown form names
                // no number rather than inventing one.
                sys.process(sys_pid)
                    .is_none()
                    .then(|| Ok(exit_status_text(None)))
            }
        }
    }

    /// Status text when the process already exited on its own.
    fn exited_status(&mut self) -> Option<String> {
        match self.poll_exit() {
            Some(Ok(status)) => Some(status),
            _ => None,
        }
    }

    /// Terminates the process (its whole job tree where it has
    /// one) and waits for it to exit, up to KILL_WAIT. Ok(true)
    /// when the process exited inside the wait; Ok(false) when
    /// the termination went out but the process had not exited
    /// by the deadline — the stop still counts (the entry is
    /// being torn down), and the caller logs the timeout.
    fn kill(&mut self) -> Result<bool, String> {
        #[cfg(windows)]
        if let Some(job) = self.job {
            use windows_sys::Win32::Foundation::HANDLE;
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;

            if unsafe { TerminateJobObject(job as HANDLE, 1) } != 0 {
                // The whole tree is terminated; reap the main process.
                let exited = self.reap_main();
                self.close_job();
                return Ok(exited);
            }
            // Fall through to the per-process kill. The job handle
            // is closed below either way, so a stopped entry never
            // keeps a stale job handle.
        }
        let result = match &mut self.backend {
            ProcessBackend::Child(child) => {
                child.kill().map_err(|err| err.to_string())?;
                Ok(wait_child_bounded(child))
            }
            #[cfg(windows)]
            ProcessBackend::Shell(shell) => shell.kill(),
            #[cfg(not(windows))]
            ProcessBackend::Adopted(pid) => {
                let sys_pid = sysinfo::Pid::from_u32(*pid);
                let mut sys = sysinfo::System::new();
                sys.refresh_process_specifics(sys_pid, sysinfo::ProcessRefreshKind::new());
                match sys.process(sys_pid) {
                    Some(proc_info) => {
                        if !proc_info.kill() {
                            return Err(format!("kill failed for pid {pid}"));
                        }
                        let deadline = Instant::now() + KILL_WAIT;
                        loop {
                            let mut sys = sysinfo::System::new();
                            sys.refresh_process_specifics(
                                sys_pid,
                                sysinfo::ProcessRefreshKind::new(),
                            );
                            let exited = sys.process(sys_pid).is_none();
                            match kill_wait_decision(deadline, Instant::now(), exited) {
                                KillWaitDecision::Exited => break Ok(true),
                                KillWaitDecision::TimedOut => break Ok(false),
                                KillWaitDecision::Wait => std::thread::sleep(KILL_WAIT_POLL),
                            }
                        }
                    }
                    None => Ok(true),
                }
            }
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

    /// Waits for the main process after its whole job was
    /// terminated, bounded like the plain kill's wait. True
    /// when it exited inside the wait.
    #[cfg(windows)]
    fn reap_main(&mut self) -> bool {
        match &mut self.backend {
            ProcessBackend::Child(child) => wait_child_bounded(child),
            #[cfg(windows)]
            ProcessBackend::Shell(shell) => shell.reap(),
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
) -> Option<usize> {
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
    Some(job as usize)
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

    /// Terminates the process and waits for it to exit, up to
    /// KILL_WAIT (through reap). Ok(true) when it exited inside
    /// the wait, Ok(false) when it had not exited by the
    /// deadline — the same contract as ManagedProcess::kill.
    fn kill(&mut self) -> Result<bool, String> {
        use windows_sys::Win32::System::Threading::TerminateProcess;

        if self.handle == 0 {
            return Ok(true);
        }
        let result = unsafe { TerminateProcess(self.handle(), 1) };
        if result == 0 {
            // The handle stays open: the process is still running
            // (an elevated process cannot be terminated from here),
            // and exit polling still needs the handle.
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(self.reap())
    }

    /// Waits for the process to end, up to KILL_WAIT, and closes
    /// its handle, without terminating it (used after a job-wide
    /// termination, and by this backend's own kill). True when
    /// the process exited inside the wait.
    fn reap(&mut self) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        if self.handle == 0 {
            return true;
        }
        let waited = unsafe { WaitForSingleObject(self.handle(), KILL_WAIT.as_millis() as u32) };
        unsafe { CloseHandle(self.handle()) };
        self.handle = 0;
        waited == WAIT_OBJECT_0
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

fn adoption_decision(deadline: Instant, now: Instant, game_pid: Option<u32>) -> AdoptionDecision {
    match game_pid {
        Some(pid) => AdoptionDecision::Adopt(pid),
        None if now >= deadline => AdoptionDecision::Expire,
        None => AdoptionDecision::Wait,
    }
}

/// The game process an adoption may take: the first process the
/// watcher currently reports that is neither in the launch's
/// baseline (the VRChat processes already present when the launch
/// started, which belong to someone else's session) nor already
/// tracked by this launcher (an earlier instance's game, or one
/// another pending adoption in the same poll just claimed). None
/// when every reported process is spoken for.
fn adoption_candidate(current_pids: &[u32], baseline: &[u32], tracked: &[u32]) -> Option<u32> {
    current_pids
        .iter()
        .copied()
        .find(|pid| !baseline.contains(pid) && !tracked.contains(pid))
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
    /// The VRChat processes present when the launch started. They
    /// are never adopted: they are not the game this launch
    /// started, however long they stay around.
    baseline_pids: Vec<u32>,
    deadline: Instant,
}

/// How long a VRChat launch waits for a busy bootstrapper before
/// it is dropped. The bootstrapper normally exits within seconds
/// of starting its game; the bound only has to cover a slow
/// anti-cheat start or a launch the user started elsewhere.
const VRCHAT_LAUNCH_DEFER_WINDOW: Duration = Duration::from_secs(120);

/// Whether a VRChat launch starts now or waits for the EAC
/// restriction to clear. Only a bootstrapper target can
/// conflict: the restriction is single-instance, so starting a
/// bootstrapper while the watcher reports the launch path busy —
/// another bootstrapper running, or a game process whose main
/// window is not up yet (see watcher.rs) — or while one of this
/// launcher's own launches is still in flight (see
/// own_launch_in_flight), or while an earlier launch is already
/// waiting, fails. A direct VRChat.exe target has no
/// bootstrapper and always starts.
#[derive(Debug, PartialEq, Eq)]
enum VrchatLaunchDecision {
    Start,
    Defer,
}

fn vrchat_launch_decision(
    bootstrapper_target: bool,
    launcher_busy: bool,
    own_launch_in_flight: bool,
    queue_nonempty: bool,
) -> VrchatLaunchDecision {
    if bootstrapper_target && (launcher_busy || own_launch_in_flight || queue_nonempty) {
        VrchatLaunchDecision::Defer
    } else {
        VrchatLaunchDecision::Start
    }
}

/// What one deferred-launch poll does, decided from the deadline,
/// the time, and whether the launch path is still busy. Expiry
/// wins over the busy state: a request whose bound ran out while
/// the path stayed busy is dropped, not held longer.
#[derive(Debug, PartialEq, Eq)]
enum DeferredDecision {
    Fire,
    Drop,
    Wait,
}

fn deferred_decision(
    deadline: Instant,
    now: Instant,
    launcher_busy: bool,
    own_launch_in_flight: bool,
) -> DeferredDecision {
    if now >= deadline {
        DeferredDecision::Drop
    } else if launcher_busy || own_launch_in_flight {
        DeferredDecision::Wait
    } else {
        DeferredDecision::Fire
    }
}

/// A VRChat launch waiting for the EAC restriction to clear. The
/// launch fires from the exit poll once the watcher reports the
/// launch path clear — no bootstrapper, and no game process
/// without its main window up — and no launch of this launcher's
/// own is still in flight; past the deadline it is dropped
/// instead. The baseline of pre-existing
/// game processes is taken when the launch actually starts, not
/// when it was requested, so instances that appeared during the
/// wait are not adopted by it either. The launch setup and the
/// deconfliction switches are likewise the ones from the request;
/// the ports are allocated when the launch fires, against the
/// port facts the exit poll is then given.
struct VrchatDeferredLaunch {
    entry_id: u64,
    exe: String,
    args: VrchatArgs,
    avoid_in_conflict: bool,
    avoid_out_conflict: bool,
    /// The launch's origin, recorded with the instance when the
    /// launch fires, like its setup.
    origin: VrchatLaunchOrigin,
    deadline: Instant,
}

/// How one VRChat launch was set up, recorded with its instance
/// so the panel can say how the instance was launched: a launch
/// from a preset names the preset, a launch whose options differ
/// from the default (saved) VRChat settings without a preset is
/// custom, and a launch with exactly those settings is neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VrchatLaunchOrigin {
    Default,
    Custom,
    Preset(String),
}

/// The origin one VRChat launch is recorded with: a preset
/// launch carries its preset's name; without a preset, the
/// launch is custom when its options differ from the default
/// settings, and the default launch otherwise.
pub fn vrchat_launch_origin(
    preset_name: Option<&str>,
    args: &VrchatArgs,
    default_args: &VrchatArgs,
) -> VrchatLaunchOrigin {
    match preset_name {
        Some(name) => VrchatLaunchOrigin::Preset(name.to_string()),
        None if args != default_args => VrchatLaunchOrigin::Custom,
        None => VrchatLaunchOrigin::Default,
    }
}

/// The number the next tracked VRChat instance takes: the
/// smallest positive number no live instance holds, so the first
/// tracked instance is #1 and the next #2, and a number is free
/// again only once its instance is gone.
fn next_instance_number(used: &[u64]) -> u64 {
    (1..)
        .find(|n| !used.contains(n))
        .expect("instance numbers do not run out")
}

/// What state one tracked VRChat instance is in, as its panel
/// row reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VrchatInstanceState {
    /// The game process itself is tracked.
    Running,
    /// The launch is still on its way to a game process: the
    /// bootstrapper is tracked, or its exit opened the adoption
    /// window and no game process has been adopted yet.
    Starting,
    /// A graceful stop asked the game to close and is waiting
    /// for its exit.
    Stopping,
}

/// One tracked VRChat instance, as the VRChat panel lists it:
/// its number, its game process id once the game itself is
/// tracked, the OSC port pair it launched with, how it was
/// launched, and its state. The row's Stop acts on `id`; its
/// Show window button is enabled when `has_window` says the
/// game has a window to bring forward.
#[derive(Debug, Clone)]
pub struct VrchatInstanceInfo {
    pub id: u64,
    pub number: u64,
    pub pid: Option<u32>,
    pub ports: Option<(u16, u16)>,
    pub origin: VrchatLaunchOrigin,
    pub state: VrchatInstanceState,
    pub has_window: bool,
}

/// One queued (deferred) VRChat launch as the panel lists it:
/// how the launch was set up, and how long its wait can still
/// run before the launch is dropped. A queued launch has no
/// instance yet — no number, no ports, no process — so it is
/// listed separately from the instances, in request order.
#[derive(Debug, Clone)]
pub struct VrchatDeferredInfo {
    pub origin: VrchatLaunchOrigin,
    pub remaining: Duration,
}

/// The port facts one VRChat launch is judged against when it
/// picks the OSC ports for its instance (SPEC 2.8): the two
/// deconfliction switches from the VRChat settings, this
/// launcher's relay listen port, and the ports the config assigns
/// to the registered apps. The launch's own setup travels with
/// the launch; these facts are supplied fresh at the moment the
/// launch actually starts, so a deferred launch allocates against
/// the state at its fire time, not at its request time.
#[derive(Debug, Clone, Default)]
pub struct VrchatPortContext {
    pub avoid_in_conflict: bool,
    pub avoid_out_conflict: bool,
    pub listen_port: u16,
    pub app_ports: Vec<u16>,
}

/// How far apart the OSC port blocks for extra VRChat instances
/// sit: block k starts this many ports above the configured
/// receive port. A block holds the receive port and the send port
/// side by side, and the stride keeps blocks far apart, so many
/// instances fit before the blocks run into each other or into
/// the port range's end.
const OSC_PORT_BLOCK_STRIDE: u32 = 100;

/// The OSC port pair one more VRChat instance launches with, or
/// None when the launch keeps its configured pair as built: both
/// switches off, or no instance tracked yet (the first instance
/// always keeps the configured ports), or no block left in the
/// port range. Block k assigns the receive port
/// `base_in + 100 * k` and the send port one above it; a switch
/// that is off keeps its configured port instead, for this
/// instance and every other. A block is free when each port it
/// would assign is outside `used` — the tracked VRChat instances'
/// ports, the relay listen port, the registered apps' ports and
/// the tracked app instances' ports, all in one set — and differs
/// from the pair's other port: a receive candidate equal to the
/// (kept) send port would make the instance listen and send on
/// one port. Freed blocks are simply absent from `used` again,
/// so the first free block is reused.
fn allocate_osc_ports(
    base_in: u16,
    base_out: u16,
    avoid_in: bool,
    avoid_out: bool,
    instance_running: bool,
    used: &HashSet<u16>,
) -> Option<(u16, u16)> {
    if (!avoid_in && !avoid_out) || !instance_running {
        return None;
    }
    let mut k: u32 = 1;
    loop {
        let start = u32::from(base_in) + OSC_PORT_BLOCK_STRIDE * k;
        if start + 1 > u32::from(u16::MAX) {
            return None;
        }
        let cand_in = if avoid_in { start as u16 } else { base_in };
        let cand_out = if avoid_out {
            (start + 1) as u16
        } else {
            base_out
        };
        let distinct = cand_in != cand_out;
        let in_free = !avoid_in || (distinct && !used.contains(&cand_in));
        let out_free = !avoid_out || (distinct && !used.contains(&cand_out));
        if in_free && out_free {
            return Some((cand_in, cand_out));
        }
        k += 1;
    }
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

/// One step of the shared wait stop_all runs for every VRChat
/// instance at once, decided from the waiting ids, the ones
/// still running, and the one shared deadline. An exit wins
/// over the deadline, as in graceful_stop_decision: an instance
/// that is gone when the step runs is finished, even if the
/// wait has just run out, and only the instances still running
/// at the deadline are force-stopped.
#[derive(Debug, PartialEq, Eq)]
struct SharedWaitStep {
    finished: Vec<u64>,
    force_stop: Vec<u64>,
    wait: bool,
}

fn shared_wait_step(
    waiting: &[u64],
    still_running: &[u64],
    deadline: Instant,
    now: Instant,
) -> SharedWaitStep {
    let finished: Vec<u64> = waiting
        .iter()
        .copied()
        .filter(|id| !still_running.contains(id))
        .collect();
    if now >= deadline {
        SharedWaitStep {
            finished,
            force_stop: still_running.to_vec(),
            wait: false,
        }
    } else {
        SharedWaitStep {
            finished,
            force_stop: Vec::new(),
            wait: !still_running.is_empty(),
        }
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

/// A process's main window, chosen the way the graceful close
/// chooses: the first visible unowned top-level window of the
/// process, else its first unowned one. None when the process
/// has no unowned top-level window.
#[cfg(windows)]
fn find_main_window(pid: u32) -> Option<usize> {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowThreadProcessId, IsWindowVisible, GW_OWNER,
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
    unsafe { EnumWindows(Some(enum_proc), &mut state as *mut EnumState as LPARAM) };
    pick_main_window(&state.windows)
}

#[cfg(not(windows))]
fn find_main_window(_pid: u32) -> Option<usize> {
    None
}

/// The pixel size of a process's main window — the window
/// find_main_window picks — read from its window rectangle.
/// None when the process has no main window, or its rectangle
/// cannot be read. The watcher works on this to tell a game
/// that is still loading from one whose main window is up
/// (see watcher.rs).
#[cfg(windows)]
pub(crate) fn main_window_size(pid: u32) -> Option<(u32, u32)> {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let hwnd = find_main_window(pid)? as HWND;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let width = rect.right.saturating_sub(rect.left).max(0) as u32;
    let height = rect.bottom.saturating_sub(rect.top).max(0) as u32;
    Some((width, height))
}

#[cfg(not(windows))]
pub(crate) fn main_window_size(_pid: u32) -> Option<(u32, u32)> {
    None
}

/// Asks a process's main window to close (WM_CLOSE) and reports
/// whether the ask was posted. False when the process has no
/// window to ask: the caller then stops it the hard way.
#[cfg(windows)]
fn post_close_request(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

    let Some(hwnd) = find_main_window(pid) else {
        return false;
    };
    (unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) }) != 0
}

#[cfg(not(windows))]
fn post_close_request(_pid: u32) -> bool {
    false
}

/// Brings a process's main window forward so the owner can tell
/// which window it is: restores it when minimized, asks for the
/// foreground, and flashes it — the flash runs until the window
/// actually comes forward, so the window still identifies itself
/// when the focus rules refuse the raise. False when the process
/// has no window to bring forward.
#[cfg(windows)]
fn raise_process_window(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FlashWindowEx, IsIconic, SetForegroundWindow, ShowWindowAsync, FLASHWINFO, FLASHW_ALL,
        FLASHW_TIMERNOFG, SW_RESTORE,
    };

    let Some(hwnd) = find_main_window(pid) else {
        return false;
    };
    let hwnd = hwnd as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
        let mut info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        FlashWindowEx(&mut info);
    }
    true
}

#[cfg(not(windows))]
fn raise_process_window(_pid: u32) -> bool {
    false
}

/// Whether an instance row's Show window button is enabled: the
/// game process itself is tracked (its process id is known) and
/// it has a main window to bring forward. While the bootstrapper
/// is tracked or the adoption is still waiting there is no game
/// process yet, so the button stays disabled.
pub fn show_window_enabled(pid: Option<u32>, has_window: bool) -> bool {
    pid.is_some() && has_window
}

pub struct Launcher {
    processes: HashMap<u64, ManagedProcess>,
    /// The tracked processes that are the VRChat bootstrapper,
    /// keyed by tracking id, with the game processes that were
    /// present when each launch started (its adoption baseline).
    /// A bootstrapper's exit opens its adoption window instead of
    /// ending the launch. The launch deferral keeps at most one
    /// bootstrapper running at a time, but the tracking does not
    /// rely on that.
    vrchat_bootstrappers: HashMap<u64, Vec<u32>>,
    /// VRChat launches waiting for their game process (see
    /// VrchatAdoption). Several launches can wait at once — one
    /// per instance — and each adopts only a process outside its
    /// own baseline.
    vrchat_adoptions: Vec<VrchatAdoption>,
    /// The entries started as VRChat (through start_vrchat):
    /// their stop is the graceful one. Entries leave the set
    /// when their instance leaves tracking.
    vrchat_entries: HashSet<u64>,
    /// The entry id VRChat launches are requested under (the
    /// panel's entry). Stopping it stops the newest instance,
    /// because the panel has the one Stop for all of them.
    vrchat_primary: Option<u64>,
    /// The tracking ids of the VRChat instances, in launch order:
    /// the primary entry's own id for the instance that took it,
    /// synthetic ids for the rest. Entries are pruned lazily, when
    /// a reader finds the instance gone.
    vrchat_instance_order: Vec<u64>,
    /// Graceful stops in progress (see VrchatGracefulStop), one
    /// per instance being stopped.
    vrchat_graceful_stops: Vec<VrchatGracefulStop>,
    /// VRChat launches deferred while the bootstrapper is busy,
    /// in request order. Driven by the exit poll.
    vrchat_deferred: VecDeque<VrchatDeferredLaunch>,
    /// The OSC port pair each tracked VRChat instance launched
    /// with, by tracking id: the configured pair, or the
    /// deconflicted block its launch was assigned. Written when
    /// the instance spawns and removed when its tracking ends
    /// for good, so a freed block can be assigned again. A
    /// bootstrapper turning into an adoption keeps its record:
    /// the launch continues under the same id. An instance
    /// whose launch this process did not record has no entry
    /// here; a later allocation does not count its ports.
    vrchat_instance_ports: HashMap<u64, (u16, u16)>,
    /// The number each tracked VRChat instance is known by, by
    /// tracking id: assigned when the instance is spawned (the
    /// smallest number no live instance holds) and kept across
    /// its bootstrapper's adoption, so the instance's panel row
    /// and its log lines name the same number throughout. Removed
    /// when the instance's tracking ends for good.
    vrchat_instance_numbers: HashMap<u64, u64>,
    /// How each tracked VRChat instance was launched (see
    /// VrchatLaunchOrigin), by tracking id: recorded at its
    /// launch — at fire time for a deferred launch — and removed
    /// with its number. An instance whose launch this process
    /// did not record has no entry here either.
    vrchat_instance_origins: HashMap<u64, VrchatLaunchOrigin>,
    /// The panel rows for the tracked VRChat instances, rebuilt
    /// on the first read after the tracking state changes (see
    /// vrchat_instances_dirty). The panel reads this snapshot,
    /// so a redraw neither rebuilds the rows nor scans the
    /// desktop windows for each row's window check.
    vrchat_instances_cache: Vec<VrchatInstanceInfo>,
    /// Whether the tracking state changed since the instances
    /// cache was last built. The state-change sites set this
    /// instead of rebuilding: the rebuild runs a window scan
    /// per instance, and the exit poll changes state every
    /// 250 ms while VRChat runs, so rebuilding there rebuilt
    /// the cache — and scanned — at that rate even in
    /// background mode, where nothing ever reads it. Starts
    /// set, so the first read builds the cache.
    vrchat_instances_dirty: bool,
    /// The OSC port each tracked app instance was started with,
    /// by tracking id: the destination's port at its start time,
    /// which the config may have moved away from since. Removed
    /// when the app's tracking ends for good.
    app_instance_ports: HashMap<u64, u16>,
    /// The next synthetic tracking id for a VRChat instance whose
    /// launch found the primary entry busy. Counts down from just
    /// below the primary entry's id (VRCHAT_ENTRY_ID), so it
    /// cannot collide with a registered app's runtime id.
    next_vrchat_instance_id: u64,
}

impl Default for Launcher {
    fn default() -> Self {
        Self {
            processes: HashMap::new(),
            vrchat_bootstrappers: HashMap::new(),
            vrchat_adoptions: Vec::new(),
            vrchat_entries: HashSet::new(),
            vrchat_primary: None,
            vrchat_instance_order: Vec::new(),
            vrchat_graceful_stops: Vec::new(),
            vrchat_deferred: VecDeque::new(),
            vrchat_instance_ports: HashMap::new(),
            vrchat_instance_numbers: HashMap::new(),
            vrchat_instance_origins: HashMap::new(),
            vrchat_instances_cache: Vec::new(),
            vrchat_instances_dirty: true,
            app_instance_ports: HashMap::new(),
            next_vrchat_instance_id: VRCHAT_ENTRY_ID - 1,
        }
    }
}

impl Launcher {
    pub fn is_running(&self, id: u64) -> bool {
        self.processes.contains_key(&id) || self.vrchat_adoptions.iter().any(|a| a.id == id)
    }

    /// Whether the tracked process for `id` runs with
    /// administrator rights. Such a process cannot be
    /// terminated from this launcher; the row shows that
    /// state instead of letting a stop click fail into the
    /// log.
    pub fn is_elevated(&self, id: u64) -> bool {
        self.processes.get(&id).is_some_and(|p| p.elevated)
    }

    /// Whether anything VRChat is tracked or pending under the
    /// primary entry: an instance process, an adoption window, or
    /// a deferred launch. The panel's tracked state reads this, so
    /// it covers every instance, not just the one holding the
    /// entry's own id.
    pub fn vrchat_tracked(&self) -> bool {
        !self.vrchat_deferred.is_empty()
            || !self.vrchat_adoptions.is_empty()
            || self
                .vrchat_instance_order
                .iter()
                .any(|id| self.processes.contains_key(id))
    }

    /// Whether a graceful stop is in progress for any VRChat
    /// instance: its window was asked to close and its exit is
    /// still pending.
    pub fn vrchat_stopping(&self) -> bool {
        !self.vrchat_graceful_stops.is_empty()
    }

    /// The name one VRChat instance's log lines carry: "VRChat"
    /// plus its number, so a line can be matched to the
    /// instance's panel row and to the process the owner sees in
    /// a terminal. An id holding no number — not a launched
    /// instance — keeps the plain name.
    fn vrchat_display_name(&self, id: u64) -> String {
        match self.vrchat_instance_numbers.get(&id) {
            Some(number) => format!("VRChat #{number}"),
            None => "VRChat".to_string(),
        }
    }

    /// The game process id of the instance tracked under `id`,
    /// once the game itself is tracked. While the bootstrapper
    /// is tracked, or its adoption is still waiting, the tracked
    /// process is not the game, and naming its id would point at
    /// the wrong process.
    fn vrchat_game_pid(&self, id: u64) -> Option<u32> {
        if self.vrchat_bootstrappers.contains_key(&id)
            || self.vrchat_adoptions.iter().any(|a| a.id == id)
        {
            return None;
        }
        self.processes.get(&id).map(|proc| proc.pid())
    }

    /// The tracked VRChat instances, in launch order, as the
    /// panel lists them: one row per instance, with the facts
    /// its row shows and the id its Stop acts on. This returns
    /// the cached snapshot, rebuilding it first when a
    /// state-change site marked it dirty, so reading it — the
    /// panel does so on every redraw — costs a window scan only
    /// on the first read after a change, and nothing at all
    /// while the state is unchanged.
    pub fn vrchat_instances(&mut self) -> &[VrchatInstanceInfo] {
        if self.vrchat_instances_dirty {
            self.refresh_vrchat_instances_cache();
        }
        &self.vrchat_instances_cache
    }

    /// The queued VRChat launches, in request order, as the
    /// panel lists them under the instances: a deferred launch
    /// is part of what the header's Stop acts on (it cancels
    /// the queue first), so the panel shows it while it waits.
    /// The remaining wait is measured against each launch's
    /// deadline; a launch whose deadline has passed is dropped
    /// by the next exit poll and reads as zero here until then.
    pub fn vrchat_deferred_launches(&self) -> Vec<VrchatDeferredInfo> {
        let now = Instant::now();
        self.vrchat_deferred
            .iter()
            .map(|launch| VrchatDeferredInfo {
                origin: launch.origin.clone(),
                remaining: launch.deadline.saturating_duration_since(now),
            })
            .collect()
    }

    /// Rebuilds the cached panel rows from the current tracking
    /// state: one row per instance, in launch order, with each
    /// row's window check done here. Instance-order entries whose
    /// instance is gone (not yet pruned) are skipped. Runs only
    /// from vrchat_instances, on the first read after a
    /// state-change site marked the cache dirty.
    fn refresh_vrchat_instances_cache(&mut self) {
        let rows: Vec<VrchatInstanceInfo> = self
            .vrchat_instance_order
            .iter()
            .filter_map(|&id| {
                let adoption_pending = self.vrchat_adoptions.iter().any(|a| a.id == id);
                let proc = self.processes.get(&id);
                if proc.is_none() && !adoption_pending {
                    return None;
                }
                let bootstrapper = self.vrchat_bootstrappers.contains_key(&id);
                let state = if self.vrchat_graceful_stops.iter().any(|s| s.id == id) {
                    VrchatInstanceState::Stopping
                } else if adoption_pending || bootstrapper {
                    VrchatInstanceState::Starting
                } else {
                    VrchatInstanceState::Running
                };
                let pid = self.vrchat_game_pid(id);
                Some(VrchatInstanceInfo {
                    id,
                    number: self.vrchat_instance_numbers.get(&id).copied().unwrap_or(0),
                    pid,
                    ports: self.vrchat_instance_ports.get(&id).copied(),
                    origin: self
                        .vrchat_instance_origins
                        .get(&id)
                        .cloned()
                        .unwrap_or(VrchatLaunchOrigin::Default),
                    state,
                    has_window: pid.is_some_and(|pid| find_main_window(pid).is_some()),
                })
            })
            .collect();
        self.vrchat_instances_cache = rows;
        self.vrchat_instances_dirty = false;
    }

    /// Brings the game window of exactly the instance tracked
    /// under `id` to the front — its panel row's Show window
    /// button: how the owner tells several running instances
    /// apart on the desktop. The window is restored when
    /// minimized, raised, and flashed until it comes forward.
    /// Returns false when the instance has no game window to
    /// bring forward: still starting, or its window is gone.
    pub fn show_vrchat_instance_window(&self, id: u64, logger: &Logger) -> bool {
        let Some(pid) = self.vrchat_game_pid(id) else {
            return false;
        };
        if !raise_process_window(pid) {
            return false;
        }
        let name = self.vrchat_display_name(id);
        logger.push_debug(i18n::tf("log.launcher.window_shown", &[("name", &name)]));
        true
    }

    pub fn has_running(&self) -> bool {
        !self.processes.is_empty() || !self.vrchat_adoptions.is_empty()
    }

    /// Every port a new VRChat instance must not be assigned:
    /// the relay listen port, the ports the config assigns to
    /// the registered apps, and the ports of everything this
    /// launcher tracks — each VRChat instance's pair and each app
    /// instance's start-time port.
    fn used_osc_ports(&self, listen_port: u16, app_ports: &[u16]) -> HashSet<u16> {
        let mut used: HashSet<u16> = app_ports.iter().copied().collect();
        used.insert(listen_port);
        used.extend(self.app_instance_ports.values().copied());
        for (in_port, out_port) in self.vrchat_instance_ports.values() {
            used.insert(*in_port);
            used.insert(*out_port);
        }
        used
    }

    /// Drops the per-instance records of a tracking id whose
    /// process is gone for good: its port pair (so its block can
    /// be assigned again), its number (so the number is free
    /// again) and its launch origin, plus a tracked app
    /// instance's start-time port. Called wherever a tracked
    /// process leaves the map without coming back; a
    /// bootstrapper turning into an adoption does not call this,
    /// because its launch continues under the same id.
    fn forget_instance_records(&mut self, id: u64) {
        self.vrchat_instance_ports.remove(&id);
        self.vrchat_instance_numbers.remove(&id);
        self.vrchat_instance_origins.remove(&id);
        self.app_instance_ports.remove(&id);
    }

    /// Drops instance-order entries whose instance is gone (its
    /// process exited and was removed, or its adoption ended
    /// without one), keeping the launch order of the rest.
    fn prune_vrchat_instances(&mut self) {
        let processes = &self.processes;
        let adoptions = &self.vrchat_adoptions;
        self.vrchat_instance_order
            .retain(|id| processes.contains_key(id) || adoptions.iter().any(|a| a.id == *id));
    }

    /// The newest tracked VRChat instance: the one a stop of the
    /// primary entry acts on. None when no instance is tracked (a
    /// pending adoption is not an instance yet).
    fn newest_vrchat_instance(&mut self) -> Option<u64> {
        self.prune_vrchat_instances();
        self.vrchat_instance_order
            .iter()
            .rev()
            .find(|id| self.processes.contains_key(id))
            .copied()
    }

    /// Whether one of this launcher's own bootstrapper processes
    /// is still tracked as running. The watcher reports it too,
    /// but only on its own poll cadence; this check has no lag.
    fn own_bootstrapper_running(&self) -> bool {
        self.vrchat_bootstrappers
            .keys()
            .any(|id| self.processes.contains_key(id))
    }

    /// Whether one of this launcher's own VRChat launches is
    /// still in flight before its game process is tracked: its
    /// bootstrapper is running, or the bootstrapper has exited
    /// and its adoption is still waiting for the game process.
    /// The second half is the half the watcher cannot cover: the
    /// bootstrapper exits within about a second of starting,
    /// while the watcher reports the game only on its own poll
    /// cadence — the report that ends the adoption wait — so in
    /// between, the watcher-side busy signal can read clear
    /// while the game is already loading EAC and the restriction
    /// still applies. This check reads the launcher's own
    /// tracking instead, so it holds for the whole launch.
    fn own_launch_in_flight(&self) -> bool {
        self.own_bootstrapper_running() || !self.vrchat_adoptions.is_empty()
    }

    /// Polls tracked processes for exits and drives the VRChat
    /// launch state: bootstrapper adoptions, graceful-stop waits,
    /// and deferred launches. `vrchat_game_pids` is every game
    /// process the watcher currently reports (its VRChat.exe
    /// detection), and `launcher_busy` is the launch path's busy
    /// state from the same watcher — a bootstrapper running, or
    /// a game process whose main window is not up yet; deferred
    /// launches wait while it holds.
    pub fn poll_exits(
        &mut self,
        logger: &Logger,
        vrchat_game_pids: &[u32],
        launcher_busy: bool,
        listen_port: u16,
        app_ports: &[u16],
    ) {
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
            if let Some(baseline_pids) = self.vrchat_bootstrappers.remove(&id) {
                self.vrchat_adoptions.push(VrchatAdoption {
                    id,
                    exit_message: msg,
                    game_exe: vrchat_game_exe_path(&proc.exe_path),
                    baseline_pids,
                    deadline: Instant::now() + VRCHAT_ADOPTION_WINDOW,
                });
                continue;
            }
            logger.push(msg);
            // The entry is gone: its VRChat marker goes with it. A
            // graceful stop waiting on this exit is finished by it
            // (the stop driver below sees the process gone) — the
            // line above is the process's own exit line, with its
            // real exit code, as the stop intended.
            self.vrchat_entries.remove(&id);
            self.forget_instance_records(id);
        }

        // Adoptions, oldest first. A process one adoption claims
        // is tracked from then on, so the next adoption in the
        // same poll cannot claim it too.
        let mut idx = 0;
        while idx < self.vrchat_adoptions.len() {
            let tracked: Vec<u32> = self.processes.values().map(|proc| proc.pid()).collect();
            let candidate = adoption_candidate(
                vrchat_game_pids,
                &self.vrchat_adoptions[idx].baseline_pids,
                &tracked,
            );
            let decision = adoption_decision(
                self.vrchat_adoptions[idx].deadline,
                Instant::now(),
                candidate,
            );
            match decision {
                AdoptionDecision::Adopt(pid) => {
                    let adoption = self.vrchat_adoptions.remove(idx);
                    // The instance keeps its number across the
                    // adoption, so the game process is tracked and
                    // logged under the same name as its launch.
                    let display_name = self.vrchat_display_name(adoption.id);
                    match self.adopt_existing(
                        adoption.id,
                        pid,
                        display_name.clone(),
                        adoption.game_exe.clone(),
                    ) {
                        Ok(()) => {
                            logger.push(i18n::tf(
                                "log.launcher.vrchat_adopted",
                                &[("name", &display_name), ("pid", &pid.to_string())],
                            ));
                            // The adopted game's main window size,
                            // logged with the adoption: with the
                            // watcher's first-seen size it brackets
                            // the loading phase, which is what the
                            // launch deferral's qualifying window
                            // size is calibrated from.
                            let size = match main_window_size(pid) {
                                Some((width, height)) => format!("{width} x {height}"),
                                None => i18n::t("log.watcher.unknown").to_string(),
                            };
                            logger.push(i18n::tf(
                                "log.launcher.vrchat_adopted_window",
                                &[("name", &display_name), ("size", &size)],
                            ));
                        }
                        // The reported process is already gone (or
                        // cannot be opened): put it back and move
                        // on; the deadline still ends the window.
                        Err(_) => {
                            self.vrchat_adoptions.insert(idx, adoption);
                            idx += 1;
                        }
                    }
                }
                AdoptionDecision::Expire => {
                    let adoption = self.vrchat_adoptions.remove(idx);
                    self.vrchat_entries.remove(&adoption.id);
                    self.forget_instance_records(adoption.id);
                    logger.push(adoption.exit_message);
                }
                AdoptionDecision::Wait => idx += 1,
            }
        }

        // Graceful stops: each wait is driven against its own
        // instance's tracked state.
        let mut idx = 0;
        while idx < self.vrchat_graceful_stops.len() {
            let pending = &self.vrchat_graceful_stops[idx];
            let still_tracked = self.processes.contains_key(&pending.id);
            match graceful_stop_decision(pending.deadline, Instant::now(), still_tracked) {
                // The exit above already logged the process's own
                // exit line; the stop is done.
                GracefulStopDecision::Finish => {
                    self.vrchat_graceful_stops.remove(idx);
                }
                // The wait ran out with the process still running:
                // the hard stop takes over, exactly as a stop
                // before the graceful path existed.
                GracefulStopDecision::ForceStop => {
                    let pending = self.vrchat_graceful_stops.remove(idx);
                    let name = self.tracked_name(pending.id);
                    self.stop_hard(pending.id, &name, logger);
                }
                GracefulStopDecision::Wait => idx += 1,
            }
        }

        // Deferred launches, in request order. Firing one starts
        // its bootstrapper, which the own-launch check then holds
        // the rest of the queue against until its game is adopted
        // and shows its main window.
        loop {
            let Some(front) = self.vrchat_deferred.front() else {
                break;
            };
            match deferred_decision(
                front.deadline,
                Instant::now(),
                launcher_busy,
                self.own_launch_in_flight(),
            ) {
                DeferredDecision::Fire => {
                    let launch = self.vrchat_deferred.pop_front().expect("checked above");
                    // The launch's setup and switches are the ones
                    // from its request; the port facts are this
                    // poll's, so the ports are allocated against
                    // the state at the fire time.
                    let ports = VrchatPortContext {
                        avoid_in_conflict: launch.avoid_in_conflict,
                        avoid_out_conflict: launch.avoid_out_conflict,
                        listen_port,
                        app_ports: app_ports.to_vec(),
                    };
                    self.launch_vrchat_tracked(
                        launch.entry_id,
                        &launch.exe,
                        &launch.args,
                        &ports,
                        launch.origin.clone(),
                        vrchat_game_pids,
                        logger,
                    );
                }
                DeferredDecision::Drop => {
                    self.vrchat_deferred.pop_front();
                    logger.push(i18n::tf(
                        "log.launcher.vrchat_launch_dropped",
                        &[("name", "VRChat")],
                    ));
                }
                DeferredDecision::Wait => break,
            }
        }

        self.vrchat_instances_dirty = true;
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

        // Duplicate-launch prevention: an instance of the same
        // executable file may already be running without this
        // launcher tracking it — started by hand, or left behind
        // by an earlier VRC Ignition run that exited without
        // stopping its apps. Starting another copy is what left
        // duplicates behind (two OSCQuery advertisers under one
        // name, so neither was discovered), so the running one
        // is adopted for tracking instead, on every start path
        // that comes through here: single start, preset bulk
        // start, automation, and start-on-launch. VRChat itself
        // is not covered: several instances are intentional
        // there (see start_vrchat).
        let tracked_pids: Vec<u32> = self.processes.values().map(|proc| proc.pid()).collect();
        if let Some(pid) = existing_process_pid(exe, &tracked_pids) {
            match self.adopt_existing(id, pid, cfg.name.clone(), exe.to_string()) {
                Ok(()) => {
                    self.app_instance_ports.insert(id, cfg.port);
                    logger.push(i18n::tf(
                        "log.launcher.adopted_existing",
                        &[("name", &cfg.name), ("pid", &pid.to_string())],
                    ));
                }
                Err(err) => {
                    // Still no second copy: an instance that
                    // cannot be adopted (for example one running
                    // as administrator) is left running as the
                    // only one, untracked.
                    logger.push(i18n::tf(
                        "log.launcher.adopt_failed",
                        &[
                            ("name", &cfg.name),
                            ("pid", &pid.to_string()),
                            ("error", &err),
                        ],
                    ));
                }
            }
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
                    let job = job_for_process(shell.handle(), id, shell.pid);
                    self.register_started(
                        id,
                        ManagedProcess {
                            name: cfg.name.clone(),
                            exe_path: exe.to_string(),
                            backend: ProcessBackend::Shell(shell),
                            job,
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
            // The instance's port is the config's port at this
            // start; the VRChat port allocation avoids it while
            // the instance is tracked (see used_osc_ports).
            if self.processes.contains_key(&id) {
                self.app_instance_ports.insert(id, cfg.port);
            }
            return;
        }

        self.spawn_direct(id, &cfg.name, exe, &args, working_dir, logger);
        if self.processes.contains_key(&id) {
            self.app_instance_ports.insert(id, cfg.port);
        }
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

    /// Starts VRChat from one launch setup, as one more instance:
    /// a launch is never skipped for an instance already running,
    /// whoever started it. The instance is tracked under the
    /// entry id while that id is free, and under a synthetic id
    /// once it is taken, so several instances are tracked side by
    /// side; every one is a VRChat entry, with the graceful stop
    /// (see stop). `game_pids` is the watcher's current set of
    /// VRChat processes: it becomes the launch's adoption
    /// baseline, so only a game process appearing after this
    /// launch can be adopted as its own.
    ///
    /// The instance's OSC ports are picked when it actually
    /// starts (see launch_vrchat_tracked): the first tracked
    /// instance keeps the setup's configured pair, and a later
    /// one takes the first free deconfliction block for the ports
    /// whose switch in `ports` is on.
    ///
    /// When the target is the EAC bootstrapper (launch.exe) and
    /// the launch path is busy — `launcher_busy` from the watcher
    /// (a bootstrapper running, or a game process whose main
    /// window is not up yet), one of this launcher's own launches
    /// still in flight (its bootstrapper running, or its
    /// bootstrapper gone with the game not yet adopted), or an
    /// earlier deferred launch waiting — the launch is deferred
    /// instead: the EAC restriction is single-instance and a
    /// second start while it applies fails. The exit poll fires
    /// the deferred launch once the path clears, or drops it at
    /// its deadline (see poll_exits). A direct VRChat.exe target
    /// never defers.
    #[allow(clippy::too_many_arguments)]
    pub fn start_vrchat(
        &mut self,
        entry_id: u64,
        exe: &str,
        args: &VrchatArgs,
        ports: &VrchatPortContext,
        origin: VrchatLaunchOrigin,
        game_pids: &[u32],
        launcher_busy: bool,
        logger: &Logger,
    ) {
        if self.vrchat_primary.is_none() {
            self.vrchat_primary = Some(entry_id);
        }
        let decision = vrchat_launch_decision(
            is_bootstrapper_path(exe),
            launcher_busy,
            self.own_launch_in_flight(),
            !self.vrchat_deferred.is_empty(),
        );
        if decision == VrchatLaunchDecision::Defer {
            self.vrchat_deferred.push_back(VrchatDeferredLaunch {
                entry_id,
                exe: exe.to_string(),
                args: args.clone(),
                avoid_in_conflict: ports.avoid_in_conflict,
                avoid_out_conflict: ports.avoid_out_conflict,
                origin,
                deadline: Instant::now() + VRCHAT_LAUNCH_DEFER_WINDOW,
            });
            logger.push(i18n::tf(
                "log.launcher.vrchat_launch_deferred",
                &[("name", "VRChat")],
            ));
            return;
        }
        self.launch_vrchat_tracked(entry_id, exe, args, ports, origin, game_pids, logger);
        self.vrchat_instances_dirty = true;
    }

    /// Spawns one VRChat instance and tracks it. The tracking id
    /// is the entry id while it is free (no process tracked under
    /// it, no adoption waiting for it), so the single-instance
    /// case keeps the entry's own id, and a synthetic id once it
    /// is taken. A bootstrapper
    /// spawn is marked with the launch's baseline: the
    /// bootstrapper exits as soon as it has started the game, and
    /// that exit opens the adoption window (see poll_exits)
    /// instead of ending the launch.
    ///
    /// The OSC ports are allocated here, at the actual start, so
    /// a deferred launch allocates at its fire time with the port
    /// facts of that moment. An allocated pair is forced through
    /// the setup's dedicated OSC values; a setup whose Extra field
    /// carries its own --osc is exempt, because the extra
    /// arguments win there and an offset could not take effect.
    /// The pair the instance launches with is recorded under its
    /// tracking id, so its block stays taken while it runs.
    ///
    /// The instance also takes its number here — the smallest
    /// number no live instance holds — and its launch origin;
    /// both are recorded under the tracking id on a successful
    /// spawn. The process is tracked under the name "VRChat #N",
    /// so its start, adoption, exit and stop lines carry the
    /// number its panel row shows.
    #[allow(clippy::too_many_arguments)]
    fn launch_vrchat_tracked(
        &mut self,
        entry_id: u64,
        exe: &str,
        args: &VrchatArgs,
        ports: &VrchatPortContext,
        origin: VrchatLaunchOrigin,
        game_pids: &[u32],
        logger: &Logger,
    ) {
        let entry_free = !self.processes.contains_key(&entry_id)
            && !self.vrchat_adoptions.iter().any(|a| a.id == entry_id);
        let tracking_id = if entry_free {
            entry_id
        } else {
            let mut candidate = self.next_vrchat_instance_id;
            while self.processes.contains_key(&candidate)
                || self.vrchat_adoptions.iter().any(|a| a.id == candidate)
            {
                candidate = candidate.wrapping_sub(1);
            }
            self.next_vrchat_instance_id = candidate.wrapping_sub(1);
            candidate
        };
        let allocation = if crate::vrchat::extra_has_osc(args) {
            None
        } else {
            let used = self.used_osc_ports(ports.listen_port, &ports.app_ports);
            allocate_osc_ports(
                args.osc_in_port,
                args.osc_out_port,
                ports.avoid_in_conflict,
                ports.avoid_out_conflict,
                !self.vrchat_instance_ports.is_empty(),
                &used,
            )
        };
        let mut effective = args.clone();
        if let Some((in_port, out_port)) = allocation {
            effective.osc_override = true;
            effective.osc_in_port = in_port;
            effective.osc_out_port = out_port;
        }
        let launched_pair = (effective.osc_in_port, effective.osc_out_port);
        let arg_vec = crate::vrchat::build_vrchat_args(&effective);
        let working_dir = default_working_dir(exe);
        // The number is chosen before the spawn because the
        // process carries it in its tracked name; a failed spawn
        // records nothing, so the number stays free.
        let used_numbers: Vec<u64> = self.vrchat_instance_numbers.values().copied().collect();
        let number = next_instance_number(&used_numbers);
        let display_name = format!("VRChat #{number}");
        self.spawn_direct(
            tracking_id,
            &display_name,
            exe,
            &arg_vec,
            working_dir.as_deref(),
            logger,
        );
        if self.processes.contains_key(&tracking_id) {
            self.vrchat_instance_ports
                .insert(tracking_id, launched_pair);
            self.vrchat_instance_numbers.insert(tracking_id, number);
            self.vrchat_instance_origins.insert(tracking_id, origin);
            self.vrchat_entries.insert(tracking_id);
            // The order names each live instance once, newest
            // last: a relaunched entry id (its earlier instance
            // stopped, leaving the id in the list) moves to the
            // end instead of appearing twice.
            self.vrchat_instance_order
                .retain(|&existing| existing != tracking_id);
            self.vrchat_instance_order.push(tracking_id);
            if is_bootstrapper_path(exe) {
                self.vrchat_bootstrappers
                    .insert(tracking_id, game_pids.to_vec());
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
                let job = {
                    use std::os::windows::io::AsRawHandle;
                    job_for_process(
                        child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
                        id,
                        child.id(),
                    )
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
                            let job = job_for_process(shell.handle(), id, shell.pid);
                            self.register_started(
                                id,
                                ManagedProcess {
                                    name: name.to_string(),
                                    exe_path: exe.to_string(),
                                    backend: ProcessBackend::Shell(shell),
                                    job,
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
    /// VRChat launches waiting for their game process are included,
    /// so a stop-all also cancels the pending adoptions.
    pub fn running_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.processes.keys().copied().collect();
        for adoption in &self.vrchat_adoptions {
            ids.push(adoption.id);
        }
        ids
    }

    /// Reattaches management to an already-running process; the
    /// process itself is not restarted. The VRChat launch path
    /// uses this when the game process appears after its
    /// bootstrapper exited.
    pub fn adopt_existing(
        &mut self,
        id: u64,
        pid: u32,
        name: String,
        exe_path: String,
    ) -> Result<(), String> {
        if self.processes.contains_key(&id) {
            return Ok(());
        }
        // The adopted process is tracked directly; a bootstrapper
        // marker for the same id must not outlive it.
        self.vrchat_bootstrappers.remove(&id);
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
            self.processes.insert(
                id,
                ManagedProcess {
                    name,
                    exe_path,
                    backend: ProcessBackend::Shell(ShellProcess {
                        handle: handle as usize,
                        pid,
                    }),
                    // No job: the adopted process is managed
                    // per-process, not as a tree.
                    job: None,
                    elevated: false,
                },
            );
            self.vrchat_instances_dirty = true;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            self.processes.insert(
                id,
                ManagedProcess {
                    name,
                    exe_path,
                    backend: ProcessBackend::Adopted(pid),
                    job: None,
                    elevated: false,
                },
            );
            self.vrchat_instances_dirty = true;
            Ok(())
        }
    }

    /// Stops every process this launcher started and still tracks.
    pub fn stop_all(&mut self, logger: &Logger) {
        // Deferred launches have no process to stop; they are
        // dropped with the runtime, like pending adoptions are.
        self.vrchat_deferred.clear();
        // Every VRChat instance stops through its graceful path
        // even here: stop_all runs on the way out (app exit),
        // where no exit poll runs again, so
        // each wait is finished synchronously instead of being
        // left pending. Newest first, like the entry's own stop.
        self.prune_vrchat_instances();
        let vrchat_ids: Vec<u64> = self
            .vrchat_instance_order
            .iter()
            .rev()
            .copied()
            .filter(|id| {
                self.processes.contains_key(id)
                    || self.vrchat_graceful_stops.iter().any(|s| s.id == *id)
            })
            .collect();
        self.stop_vrchat_all(&vrchat_ids, logger);
        let targets: Vec<(u64, String)> = self
            .running_ids()
            .into_iter()
            .filter(|id| !self.vrchat_entries.contains(id))
            .filter_map(|id| self.processes.get(&id).map(|proc| (id, proc.name.clone())))
            .collect();
        for (id, name) in targets {
            self.stop(id, &name, logger);
        }
        self.vrchat_instances_dirty = true;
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
        // The primary VRChat entry's stop works on the newest
        // thing it has pending, in the order the launch went out:
        // deferred launches first (nothing has started yet), then
        // an adoption still waiting for its game process, then the
        // newest tracked instance. Other ids act on exactly the
        // entry they name.
        if self.vrchat_primary == Some(id) && !self.vrchat_deferred.is_empty() {
            // Launches still waiting for the bootstrapper have no
            // process to terminate: stopping cancels them, each
            // with the line a cancelled adoption gets.
            while let Some(launch) = self.vrchat_deferred.pop_front() {
                logger.push(i18n::tf(
                    "log.launcher.stopped",
                    &[("name", name), ("path", &launch.exe)],
                ));
            }
            return true;
        }

        // A VRChat launch still waiting for its game process has no
        // process to terminate yet: stopping cancels the adoption.
        // The game may still appear afterwards; it is then untracked,
        // like a launch through the Steam protocol.
        let adoption_idx = if self.vrchat_primary == Some(id) {
            self.vrchat_adoptions.len().checked_sub(1)
        } else {
            self.vrchat_adoptions.iter().position(|a| a.id == id)
        };
        if let Some(idx) = adoption_idx {
            return self.cancel_adoption(idx, logger);
        }

        // The panel's one stop acts on the newest instance; the
        // entry's own id acts on the instance it names.
        let target = if self.vrchat_primary == Some(id) {
            self.newest_vrchat_instance().unwrap_or(id)
        } else {
            id
        };
        // A VRChat instance's stop lines name the instance, like
        // its start line did; the caller's name is only the
        // fallback for an id that is not a tracked instance.
        let vrchat_name;
        let name = if self.vrchat_entries.contains(&target) {
            vrchat_name = self.vrchat_display_name(target);
            vrchat_name.as_str()
        } else {
            name
        };
        self.stop_instance_process(target, name, logger)
    }

    /// Stops exactly the VRChat instance tracked under `id` —
    /// the per-instance Stop on its panel row. Unlike the
    /// entry's stop, this never resolves to another instance:
    /// the entry's own id is also the first instance's tracking
    /// id, and stopping it here stops that instance, not the
    /// newest one. A pending adoption under the id is cancelled;
    /// a tracked process goes through the graceful stop like the
    /// entry's. Returns false when nothing is tracked under the
    /// id.
    pub fn stop_vrchat_instance(&mut self, id: u64, logger: &Logger) -> bool {
        if let Some(idx) = self.vrchat_adoptions.iter().position(|a| a.id == id) {
            return self.cancel_adoption(idx, logger);
        }
        if !self.processes.contains_key(&id) {
            return false;
        }
        let name = self.vrchat_display_name(id);
        self.stop_instance_process(id, &name, logger)
    }

    /// Cancels the pending adoption at `idx`: the launch is
    /// over, and a game process that still appears afterwards is
    /// untracked, like a launch through the Steam protocol. The
    /// cancelled launch already holds its number, so its line
    /// names the instance like its start did.
    fn cancel_adoption(&mut self, idx: usize, logger: &Logger) -> bool {
        let display_name = self.vrchat_display_name(self.vrchat_adoptions[idx].id);
        let adoption = self.vrchat_adoptions.remove(idx);
        self.vrchat_entries.remove(&adoption.id);
        self.forget_instance_records(adoption.id);
        logger.push(i18n::tf(
            "log.launcher.stopped",
            &[("name", &display_name), ("path", &adoption.game_exe)],
        ));
        self.vrchat_instances_dirty = true;
        true
    }

    /// Stops the process tracked under `target`: a VRChat
    /// instance is asked to close first, so its exit reads as a
    /// normal quit to other tools instead of a crash; every other
    /// entry stops the hard way at once, as before. A graceful
    /// stop this call begins counts as stopped (the exit poll
    /// finishes it, with the hard stop at the deadline).
    fn stop_instance_process(&mut self, target: u64, name: &str, logger: &Logger) -> bool {
        if self.vrchat_entries.contains(&target) && self.processes.contains_key(&target) {
            if self.vrchat_graceful_stops.iter().any(|s| s.id == target) {
                // Stop pressed again during the wait: force the
                // hard stop now instead of waiting out the deadline.
                self.vrchat_graceful_stops.retain(|s| s.id != target);
            } else {
                match self.begin_graceful_stop(target, name, logger) {
                    GracefulBegin::AlreadyExited | GracefulBegin::Waiting => {
                        self.vrchat_instances_dirty = true;
                        return true;
                    }
                    GracefulBegin::Unavailable => {}
                }
            }
        }
        self.stop_hard(target, name, logger)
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
            self.vrchat_entries.remove(&id);
            self.forget_instance_records(id);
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
        self.vrchat_graceful_stops.push(VrchatGracefulStop {
            id,
            deadline: Instant::now() + VRCHAT_GRACEFUL_STOP_WAIT,
        });
        logger.push(i18n::tf("log.launcher.close_requested", &[("name", name)]));
        GracefulBegin::Waiting
    }

    /// Stops every VRChat instance in `ids` completely, on the
    /// spot: used by stop_all, whose callers are on their way
    /// out, so no exit poll will run again to finish a wait begun
    /// here. Every instance is asked to close first, then all of
    /// them are waited on against one shared deadline, so several
    /// instances together take at most one graceful wait, not one
    /// per instance. The hard stop follows for the instances
    /// still running when the shared wait runs out.
    fn stop_vrchat_all(&mut self, ids: &[u64], logger: &Logger) {
        let deadline = Instant::now() + VRCHAT_GRACEFUL_STOP_WAIT;
        // Ask first, wait afterwards: an instance whose close is
        // posted only after another instance's wait would get
        // less than the shared wait, and the waits would add up
        // again. An instance already waiting keeps waiting; its
        // close was posted when that wait began.
        let mut waiting: Vec<(u64, String)> = Vec::new();
        for &id in ids {
            let name = self.tracked_name(id);
            if self.vrchat_graceful_stops.iter().any(|s| s.id == id) {
                waiting.push((id, name));
                continue;
            }
            match self.begin_graceful_stop(id, &name, logger) {
                GracefulBegin::AlreadyExited => {}
                GracefulBegin::Waiting => waiting.push((id, name)),
                GracefulBegin::Unavailable => {
                    self.stop_hard(id, &name, logger);
                }
            }
        }
        loop {
            if waiting.is_empty() {
                break;
            }
            let waiting_ids: Vec<u64> = waiting.iter().map(|(id, _)| *id).collect();
            let mut exited: Vec<(u64, Result<String, String>)> = Vec::new();
            let mut still_running: Vec<u64> = Vec::new();
            for (id, _) in &waiting {
                match self.processes.get_mut(id).and_then(|proc| proc.poll_exit()) {
                    Some(result) => exited.push((*id, result)),
                    None if self.processes.contains_key(id) => still_running.push(*id),
                    None => {}
                }
            }
            let step = shared_wait_step(&waiting_ids, &still_running, deadline, Instant::now());
            for id in &step.finished {
                self.vrchat_graceful_stops.retain(|s| s.id != *id);
                if let Some((_, result)) = exited.iter().find(|(eid, _)| eid == id) {
                    self.processes.remove(id);
                    self.vrchat_entries.remove(id);
                    self.forget_instance_records(*id);
                    let name = &waiting
                        .iter()
                        .find(|(wid, _)| wid == id)
                        .expect("a finished id is a waiting id")
                        .1;
                    logger.push(exit_log_message(name, result.clone()));
                }
            }
            waiting.retain(|(id, _)| still_running.contains(id));
            if step.wait {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            for id in &step.force_stop {
                let name = waiting
                    .iter()
                    .find(|(wid, _)| wid == id)
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| "VRChat".to_string());
                self.vrchat_graceful_stops.retain(|s| s.id != *id);
                self.stop_hard(*id, &name, logger);
            }
            break;
        }
        self.vrchat_instances_dirty = true;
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
                Ok(exited) => {
                    if !exited {
                        // The termination went out but the process
                        // outlived the bounded wait: say so, so the
                        // stop line below does not read as if the
                        // process were confirmed gone.
                        logger.push(i18n::tf(
                            "log.launcher.stop_wait_timeout",
                            &[
                                ("name", name),
                                ("seconds", &KILL_WAIT.as_secs().to_string()),
                            ],
                        ));
                    }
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
            self.vrchat_bootstrappers.remove(&id);
            self.vrchat_entries.remove(&id);
            self.vrchat_graceful_stops.retain(|s| s.id != id);
            self.forget_instance_records(id);
        }
        self.vrchat_instances_dirty = true;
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
    fn exe_path_normalization_matches_the_same_file() {
        assert_eq!(
            normalize_exe_path(r"C:\Tools\ToN_Overlay.exe"),
            normalize_exe_path(r"c:/tools/ton_overlay.exe")
        );
        assert_eq!(
            normalize_exe_path(r"\\?\C:\Tools\..\Tools\app.exe"),
            normalize_exe_path(r"C:\Tools\app.exe")
        );
        assert_ne!(
            normalize_exe_path(r"C:\Tools\app.exe"),
            normalize_exe_path(r"D:\Tools\app.exe")
        );
        // A bare file name identifies no file, so it never
        // matches a running process.
        assert_eq!(existing_process_pid("sleep", &[]), None);
    }

    #[cfg(unix)]
    #[test]
    fn start_adopts_an_already_running_instance() {
        let sleep = ["/usr/bin/sleep", "/bin/sleep"]
            .into_iter()
            .find(|path| Path::new(path).exists())
            .expect("sleep exists");
        // Started outside the launcher, as a hand-started or
        // left-behind instance would be.
        let mut external = Command::new(sleep).arg("30").spawn().unwrap();
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let cfg = DestinationConfig {
            name: "Sleeper".to_string(),
            exe_path: sleep.to_string(),
            args_template: "30".to_string(),
            ..Default::default()
        };
        launcher.start(1, &cfg, 9001, &logger);
        // Adopted, not started again: the tracked pid is the
        // external process itself.
        assert_eq!(launcher.running_ids(), vec![1]);
        assert_eq!(launcher.processes[&1].pid(), external.id());
        // Stop acts on the adopted process.
        assert!(launcher.stop(1, "Sleeper", &logger));
        assert!(!launcher.is_running(1));
        assert!(external.wait().is_ok());
    }

    #[test]
    fn bootstrapper_path_matching() {
        assert!(is_bootstrapper_path(
            r"C:\Steam\steamapps\common\VRChat\launch.exe"
        ));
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
        assert_eq!(adoption_decision(now, now, None), AdoptionDecision::Expire);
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
    fn kill_wait_finishes_when_the_process_exits() {
        let now = Instant::now();
        // Exited inside the wait.
        assert_eq!(
            kill_wait_decision(now + KILL_WAIT, now, true),
            KillWaitDecision::Exited
        );
        // An exit noticed as the wait runs out still counts: the
        // process is gone, so the wait did not time out.
        assert_eq!(kill_wait_decision(now, now, true), KillWaitDecision::Exited);
    }

    #[test]
    fn kill_wait_waits_then_times_out() {
        let now = Instant::now();
        assert_eq!(
            kill_wait_decision(now + KILL_WAIT, now, false),
            KillWaitDecision::Wait
        );
        assert_eq!(
            kill_wait_decision(now, now, false),
            KillWaitDecision::TimedOut
        );
        assert_eq!(
            kill_wait_decision(now - Duration::from_secs(1), now, false),
            KillWaitDecision::TimedOut
        );
    }

    #[test]
    fn shared_wait_finishes_exited_instances_and_keeps_waiting() {
        let now = Instant::now();
        // 1 exited inside the wait, 2 and 3 are still running:
        // only the running ones keep the wait going, and nothing
        // is force-stopped before the shared deadline.
        let step = shared_wait_step(&[1, 2, 3], &[2, 3], now + VRCHAT_GRACEFUL_STOP_WAIT, now);
        assert_eq!(step.finished, vec![1]);
        assert!(step.force_stop.is_empty());
        assert!(step.wait);
    }

    #[test]
    fn shared_wait_ends_when_every_instance_exited() {
        let now = Instant::now();
        let step = shared_wait_step(&[1, 2], &[], now + VRCHAT_GRACEFUL_STOP_WAIT, now);
        assert_eq!(step.finished, vec![1, 2]);
        assert!(step.force_stop.is_empty());
        assert!(!step.wait);
        // An exit noticed as the wait runs out still finishes the
        // stop: nothing is left to force.
        let step = shared_wait_step(&[1, 2], &[], now, now);
        assert_eq!(step.finished, vec![1, 2]);
        assert!(step.force_stop.is_empty());
        assert!(!step.wait);
    }

    #[test]
    fn shared_wait_force_stops_only_the_instances_left_at_the_deadline() {
        let now = Instant::now();
        // 1 exited, 2 and 3 outlived the one shared deadline:
        // both are force-stopped together, not one deadline each.
        let step = shared_wait_step(&[1, 2, 3], &[2, 3], now, now);
        assert_eq!(step.finished, vec![1]);
        assert_eq!(step.force_stop, vec![2, 3]);
        assert!(!step.wait);
        let step = shared_wait_step(&[1, 2, 3], &[2, 3], now - Duration::from_secs(1), now);
        assert_eq!(step.force_stop, vec![2, 3]);
    }

    #[test]
    fn adoption_candidate_takes_the_first_unclaimed_process() {
        // 10 is in the launch's baseline (it was already running),
        // 20 is already tracked as another instance's game: only
        // 30 can be the game this launch started.
        assert_eq!(adoption_candidate(&[10, 20, 30], &[10], &[20]), Some(30));
        // Slice order decides when several qualify.
        assert_eq!(adoption_candidate(&[20, 10], &[20], &[]), Some(10));
    }

    #[test]
    fn adoption_candidate_skips_baseline_and_tracked_processes() {
        // A process that was already running at launch time is
        // never adopted, however long it stays around.
        assert_eq!(adoption_candidate(&[10], &[10], &[]), None);
        // Everything reported is already tracked (an earlier
        // instance's game, or one just claimed in the same poll).
        assert_eq!(adoption_candidate(&[10, 20], &[], &[10, 20]), None);
        assert_eq!(adoption_candidate(&[], &[], &[]), None);
    }

    #[test]
    fn launch_defers_only_for_a_bootstrapper_target() {
        // A direct VRChat.exe target always starts, even with a
        // bootstrapper up and launches waiting.
        assert_eq!(
            vrchat_launch_decision(false, true, true, true),
            VrchatLaunchDecision::Start
        );
        // A bootstrapper target starts when nothing is busy.
        assert_eq!(
            vrchat_launch_decision(true, false, false, false),
            VrchatLaunchDecision::Start
        );
    }

    #[test]
    fn launch_defers_while_the_bootstrapper_is_busy() {
        // The watcher reports one running.
        assert_eq!(
            vrchat_launch_decision(true, true, false, false),
            VrchatLaunchDecision::Defer
        );
        // One of this launcher's own launches is still in flight
        // (its bootstrapper tracked, or its adoption still
        // waiting — the watcher has not necessarily seen its
        // game yet).
        assert_eq!(
            vrchat_launch_decision(true, false, true, false),
            VrchatLaunchDecision::Defer
        );
        // An earlier launch is already waiting: keep request order.
        assert_eq!(
            vrchat_launch_decision(true, false, false, true),
            VrchatLaunchDecision::Defer
        );
    }

    #[test]
    fn deferred_launch_fires_once_the_bootstrapper_clears() {
        let now = Instant::now();
        assert_eq!(
            deferred_decision(now + VRCHAT_LAUNCH_DEFER_WINDOW, now, false, false),
            DeferredDecision::Fire
        );
        assert_eq!(
            deferred_decision(now + VRCHAT_LAUNCH_DEFER_WINDOW, now, true, false),
            DeferredDecision::Wait
        );
        assert_eq!(
            deferred_decision(now + VRCHAT_LAUNCH_DEFER_WINDOW, now, false, true),
            DeferredDecision::Wait
        );
    }

    #[test]
    fn deferred_launch_drops_at_its_deadline_even_while_busy() {
        let now = Instant::now();
        assert_eq!(
            deferred_decision(now, now, false, false),
            DeferredDecision::Drop
        );
        assert_eq!(
            deferred_decision(now - Duration::from_secs(1), now, true, true),
            DeferredDecision::Drop
        );
    }

    #[test]
    fn osc_allocation_keeps_the_configured_pair_without_switches_or_instances() {
        let used: HashSet<u16> = [9000, 9001].into_iter().collect();
        // Both switches off: never an offset, however many run.
        assert_eq!(
            allocate_osc_ports(9000, 9001, false, false, true, &used),
            None
        );
        // The first instance keeps the configured pair.
        assert_eq!(
            allocate_osc_ports(9000, 9001, true, true, false, &used),
            None
        );
    }

    #[test]
    fn osc_allocation_steps_by_block_and_reuses_freed_blocks() {
        let mut used: HashSet<u16> = [9000, 9001].into_iter().collect();
        assert_eq!(
            allocate_osc_ports(9000, 9001, true, true, true, &used),
            Some((9100, 9101))
        );
        used.extend([9100, 9101]);
        assert_eq!(
            allocate_osc_ports(9000, 9001, true, true, true, &used),
            Some((9200, 9201))
        );
        // Block 1's instance exited, so its ports left the used
        // set: the block is the first free one again and is
        // reused, not stepped over.
        used.remove(&9100);
        used.remove(&9101);
        assert_eq!(
            allocate_osc_ports(9000, 9001, true, true, true, &used),
            Some((9100, 9101))
        );
    }

    #[test]
    fn osc_allocation_moves_only_the_switched_ports() {
        let used: HashSet<u16> = [9000, 9001].into_iter().collect();
        assert_eq!(
            allocate_osc_ports(9000, 9001, true, false, true, &used),
            Some((9100, 9001))
        );
        assert_eq!(
            allocate_osc_ports(9000, 9001, false, true, true, &used),
            Some((9000, 9101))
        );
    }

    #[test]
    fn osc_allocation_skips_blocks_taken_by_the_relay_or_an_app() {
        // The relay listens on block 1's receive port.
        let used: HashSet<u16> = [9000, 9001, 9100].into_iter().collect();
        assert_eq!(
            allocate_osc_ports(9000, 9001, true, true, true, &used),
            Some((9200, 9201))
        );
        assert_eq!(
            allocate_osc_ports(9000, 9001, true, false, true, &used),
            Some((9200, 9001))
        );
        // A registered app's port — or a tracked app instance's —
        // holds block 1's send port.
        let used: HashSet<u16> = [9000, 9001, 9101].into_iter().collect();
        assert_eq!(
            allocate_osc_ports(9000, 9001, true, true, true, &used),
            Some((9200, 9201))
        );
        assert_eq!(
            allocate_osc_ports(9000, 9001, false, true, true, &used),
            Some((9000, 9201))
        );
    }

    #[test]
    fn osc_allocation_skips_a_block_colliding_with_the_kept_port() {
        // The send port stays at the configured 9100; block 1's
        // receive candidate is that same port, so block 2 is taken.
        let used: HashSet<u16> = [9000, 9100].into_iter().collect();
        assert_eq!(
            allocate_osc_ports(9000, 9100, true, false, true, &used),
            Some((9200, 9100))
        );
    }

    #[test]
    fn osc_allocation_gives_up_past_the_port_range() {
        let used: HashSet<u16> = [65500, 65501].into_iter().collect();
        assert_eq!(
            allocate_osc_ports(65500, 65501, true, true, true, &used),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn vrchat_launches_track_several_instances() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let args = VrchatArgs {
            extra_args: "30".to_string(),
            ..VrchatArgs::default()
        };
        let ports = VrchatPortContext::default();
        // The first launch takes the entry's own id; the second,
        // made while the first still runs, takes a synthetic one.
        // Neither is skipped.
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        assert_eq!(launcher.running_ids().len(), 2);
        assert!(launcher.vrchat_tracked());

        // The entry's stop acts on the newest instance first.
        assert!(launcher.stop(7, "VRChat", &logger));
        assert_eq!(launcher.running_ids().len(), 1);
        assert!(launcher.is_running(7));
        // A second stop ends the remaining instance.
        assert!(launcher.stop(7, "VRChat", &logger));
        assert!(!launcher.vrchat_tracked());
    }

    #[cfg(unix)]
    #[test]
    fn second_launch_waits_while_the_first_launch_awaits_adoption() {
        // The real-machine sequence of 2026-12-06: the first
        // launch's bootstrapper exited within about a second —
        // its exit opened the adoption window — and a second
        // launch requested one second after the first, before
        // the watcher had reported the game process, started at
        // once and hit the EAC single-instance error. In that
        // gap the bootstrapper is no longer tracked, and the
        // watcher-side busy signal cannot cover a game process
        // it has not seen yet; only the pending adoption marks
        // the launch as still in flight.
        let sleep = ["/usr/bin/sleep", "/bin/sleep"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .expect("sleep must exist for the process tests");
        let dir = std::env::temp_dir().join(format!(
            "vrc-ignition-deferral-gap-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let bootstrapper_path = dir.join("launch.exe");
        std::fs::copy(sleep, &bootstrapper_path).expect("copy sleep");
        let bootstrapper = bootstrapper_path.to_string_lossy().to_string();

        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let args = VrchatArgs::default();
        let ports = VrchatPortContext::default();
        // The first launch starts at once: nothing is busy. The
        // copied sleep rejects the launch arguments and exits
        // immediately, like the real bootstrapper does once it
        // has handed off. Retry past a "Text file busy" refusal
        // of the freshly copied file, as in the adoption test.
        let spawn_deadline = Instant::now() + Duration::from_secs(30);
        while !launcher.is_running(7) && Instant::now() < spawn_deadline {
            launcher.start_vrchat(
                7,
                &bootstrapper,
                &args,
                &ports,
                VrchatLaunchOrigin::Default,
                &[],
                false,
                &logger,
            );
            if !launcher.is_running(7) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        assert!(launcher.is_running(7), "log was: {:?}", logger.snapshot());
        // The bootstrapper's exit opens the adoption window; the
        // watcher reports no game process yet.
        let adopt_deadline = Instant::now() + Duration::from_secs(30);
        while launcher.vrchat_adoptions.len() != 1 && Instant::now() < adopt_deadline {
            std::thread::sleep(Duration::from_millis(10));
            launcher.poll_exits(&logger, &[], false, 9001, &[]);
        }
        assert_eq!(
            launcher.vrchat_adoptions.len(),
            1,
            "log was: {:?}",
            logger.snapshot()
        );
        assert!(launcher.processes.is_empty());
        // The second launch, requested in the gap with the
        // watcher reporting nothing busy, waits instead of
        // starting a second bootstrapper.
        launcher.start_vrchat(
            7,
            &bootstrapper,
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        assert_eq!(
            launcher.vrchat_deferred.len(),
            1,
            "log was: {:?}",
            logger.snapshot()
        );
        assert!(launcher.processes.is_empty());
        // The exit poll does not fire it while the first launch's
        // adoption is still waiting either.
        launcher.poll_exits(&logger, &[], false, 9001, &[]);
        assert_eq!(launcher.vrchat_deferred.len(), 1);
        assert!(launcher.processes.is_empty());
        // Cleanup: the entry's stop cancels the queued launch,
        // then the pending adoption.
        assert!(launcher.stop(7, "VRChat", &logger));
        assert!(launcher.stop(7, "VRChat", &logger));
        assert!(!launcher.vrchat_tracked());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn vrchat_launch_waits_out_a_busy_bootstrapper() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        // The bootstrapper is reported busy: the launch is queued,
        // nothing starts, and the entry reads as tracked so its
        // stop can cancel the wait.
        let args = VrchatArgs::default();
        let ports = VrchatPortContext::default();
        launcher.start_vrchat(
            7,
            "/no/such/launch.exe",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            true,
            &logger,
        );
        assert!(launcher.running_ids().is_empty());
        assert!(launcher.vrchat_tracked());
        // Still busy at the next poll: still waiting.
        launcher.poll_exits(&logger, &[], true, 9001, &[]);
        assert!(launcher.vrchat_tracked());
        // The bootstrapper cleared: the launch fires. Its target
        // does not exist here, so the start fails and the queue
        // drains instead of retrying.
        launcher.poll_exits(&logger, &[], false, 9001, &[]);
        assert!(!launcher.vrchat_tracked());
    }

    #[cfg(unix)]
    #[test]
    fn vrchat_launch_waits_for_the_main_window() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let args = VrchatArgs::default();
        let ports = VrchatPortContext::default();
        launcher.start_vrchat(
            7,
            "/no/such/launch.exe",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            true,
            &logger,
        );
        assert!(launcher.vrchat_tracked());
        // The bootstrapper is gone, but a game process still
        // has no main window up: the launch keeps waiting.
        launcher.poll_exits(&logger, &[], true, 9001, &[]);
        assert!(launcher.vrchat_tracked());
        assert!(launcher.running_ids().is_empty());
        // The main window is up too: the launch fires (and
        // fails on the missing target, draining the queue).
        launcher.poll_exits(&logger, &[], false, 9001, &[]);
        assert!(!launcher.vrchat_tracked());
    }

    #[cfg(unix)]
    #[test]
    fn vrchat_stop_cancels_a_deferred_launch() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let args = VrchatArgs::default();
        let ports = VrchatPortContext::default();
        launcher.start_vrchat(
            7,
            "/no/such/launch.exe",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            true,
            &logger,
        );
        assert!(launcher.stop(7, "VRChat", &logger));
        assert!(!launcher.vrchat_tracked());
        // Nothing fires for the cancelled launch afterwards.
        launcher.poll_exits(&logger, &[], false, 9001, &[]);
        assert!(launcher.running_ids().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn vrchat_instances_record_their_port_blocks() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let args = VrchatArgs {
            extra_args: "30".to_string(),
            ..VrchatArgs::default()
        };
        let ports = VrchatPortContext {
            avoid_in_conflict: true,
            avoid_out_conflict: true,
            listen_port: 9001,
            app_ports: vec![],
        };
        // The first instance keeps the configured pair; the second
        // takes block 1. (sleep rejects the --osc argument and
        // exits; the records are written at spawn, before any exit
        // is polled, so they can be read right away.)
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        let mut pairs: Vec<(u16, u16)> = launcher.vrchat_instance_ports.values().copied().collect();
        pairs.sort();
        assert_eq!(pairs, vec![(9000, 9001), (9100, 9101)]);

        // Stopping the newest instance frees its block, and the
        // next launch reuses it instead of stepping further.
        assert!(launcher.stop(7, "VRChat", &logger));
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        let mut pairs: Vec<(u16, u16)> = launcher.vrchat_instance_ports.values().copied().collect();
        pairs.sort();
        assert_eq!(pairs, vec![(9000, 9001), (9100, 9101)]);
        launcher.stop_all(&logger);
    }

    #[test]
    fn instance_numbers_take_the_smallest_free_number() {
        assert_eq!(next_instance_number(&[]), 1);
        assert_eq!(next_instance_number(&[1]), 2);
        assert_eq!(next_instance_number(&[1, 2]), 3);
        // A number is free again once its instance is gone.
        assert_eq!(next_instance_number(&[2]), 1);
        assert_eq!(next_instance_number(&[1, 3]), 2);
        assert_eq!(next_instance_number(&[3, 2]), 1);
    }

    #[test]
    fn launch_origin_names_the_preset_and_flags_custom_options() {
        let defaults = VrchatArgs::default();
        let custom = VrchatArgs {
            desktop_mode: true,
            ..VrchatArgs::default()
        };
        // A preset launch carries the preset's name, whatever its
        // options are.
        assert_eq!(
            vrchat_launch_origin(Some("Evening"), &custom, &defaults),
            VrchatLaunchOrigin::Preset("Evening".to_string())
        );
        assert_eq!(
            vrchat_launch_origin(Some("Evening"), &defaults, &defaults),
            VrchatLaunchOrigin::Preset("Evening".to_string())
        );
        // Without a preset, options differing from the saved
        // settings are custom; the settings themselves are not.
        assert_eq!(
            vrchat_launch_origin(None, &custom, &defaults),
            VrchatLaunchOrigin::Custom
        );
        assert_eq!(
            vrchat_launch_origin(None, &defaults, &defaults),
            VrchatLaunchOrigin::Default
        );
    }

    #[cfg(unix)]
    #[test]
    fn vrchat_instances_are_numbered_and_stop_individually() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let args = VrchatArgs {
            extra_args: "30".to_string(),
            ..VrchatArgs::default()
        };
        let ports = VrchatPortContext::default();
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Preset("Alpha".to_string()),
            &[],
            false,
            &logger,
        );
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Custom,
            &[],
            false,
            &logger,
        );

        // Both instances are listed in launch order, numbered,
        // with their ports and origins recorded.
        let instances = launcher.vrchat_instances();
        assert_eq!(instances.len(), 2);
        assert_eq!(instances[0].number, 1);
        assert_eq!(instances[1].number, 2);
        assert_eq!(instances[0].ports, Some((9000, 9001)));
        assert_eq!(
            instances[0].origin,
            VrchatLaunchOrigin::Preset("Alpha".to_string())
        );
        assert_eq!(instances[1].origin, VrchatLaunchOrigin::Custom);
        assert!(instances[0].pid.is_some());
        // The start lines carry the numbers the rows show.
        let log = logger.snapshot().join("\n");
        assert!(log.contains("[VRChat #1]"), "log was: {log}");
        assert!(log.contains("[VRChat #2]"), "log was: {log}");

        // Stopping the first instance by its own id leaves the
        // second one tracked under its number — even though the
        // first instance holds the entry's id, whose aggregate
        // stop would have acted on the newest instead.
        let first_id = instances[0].id;
        let second_id = instances[1].id;
        assert!(launcher.stop_vrchat_instance(first_id, &logger));
        assert!(!launcher.is_running(first_id));
        assert!(launcher.is_running(second_id));
        let instances = launcher.vrchat_instances();
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].number, 2);

        // A new launch takes the freed number, listed after the
        // survivor in launch order.
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        let instances = launcher.vrchat_instances();
        assert_eq!(instances.len(), 2);
        assert_eq!(instances[0].number, 2);
        assert_eq!(instances[1].number, 1);
        assert_eq!(instances[1].origin, VrchatLaunchOrigin::Default);

        // The entry's aggregate stop still acts on the newest
        // instance: the one just launched, not the survivor.
        assert!(launcher.stop(7, "VRChat", &logger));
        let instances = launcher.vrchat_instances();
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].number, 2);
        launcher.stop_all(&logger);
    }

    #[test]
    fn show_window_button_needs_a_game_process_with_a_window() {
        // No game process yet (the bootstrapper is tracked, or
        // the adoption is still waiting): disabled, window or not.
        assert!(!show_window_enabled(None, false));
        assert!(!show_window_enabled(None, true));
        // A game process without a window has nothing to raise.
        assert!(!show_window_enabled(Some(42), false));
        assert!(show_window_enabled(Some(42), true));
    }

    #[cfg(unix)]
    #[test]
    fn show_window_acts_only_on_a_tracked_game_process() {
        let logger = Logger::new();
        let mut launcher = Launcher::default();
        // Nothing tracked under the id: nothing to show.
        assert!(!launcher.show_vrchat_instance_window(7, &logger));

        let args = VrchatArgs {
            extra_args: "30".to_string(),
            ..VrchatArgs::default()
        };
        let ports = VrchatPortContext::default();
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        let instances = launcher.vrchat_instances();
        assert_eq!(instances.len(), 1);
        assert!(instances[0].pid.is_some());
        // This host's window layer finds no window for the
        // process (windows are a Windows surface, and a sleep
        // process has none anywhere), so the row reports no
        // window, its button stays disabled, and the show
        // attempt changes nothing and logs nothing.
        assert!(!instances[0].has_window);
        assert!(!show_window_enabled(
            instances[0].pid,
            instances[0].has_window
        ));
        let instance_id = instances[0].id;
        let lines = logger.snapshot().len();
        assert!(!launcher.show_vrchat_instance_window(instance_id, &logger));
        assert_eq!(logger.snapshot().len(), lines);
        launcher.stop_all(&logger);
    }

    #[cfg(unix)]
    #[test]
    fn vrchat_instance_keeps_its_number_while_its_adoption_waits() {
        // A bootstrapper that exits at once: a copy of sleep
        // under the bootstrapper's name (it rejects the launch
        // arguments and exits immediately, which is all this
        // test needs).
        let sleep = ["/usr/bin/sleep", "/bin/sleep"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .expect("sleep must exist for the process tests");
        let dir =
            std::env::temp_dir().join(format!("vrc-ignition-adoption-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let bootstrapper_path = dir.join("launch.exe");
        std::fs::copy(sleep, &bootstrapper_path).expect("copy sleep");
        let bootstrapper = bootstrapper_path.to_string_lossy().to_string();

        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let args = VrchatArgs::default();
        let ports = VrchatPortContext::default();
        // The freshly copied file can refuse its first exec
        // ("Text file busy") on this filesystem: retry the
        // launch until one spawn is tracked. A failed spawn
        // records nothing, so the successful one still takes #1.
        let spawn_deadline = Instant::now() + Duration::from_secs(30);
        while !launcher.is_running(7) && Instant::now() < spawn_deadline {
            launcher.start_vrchat(
                7,
                &bootstrapper,
                &args,
                &ports,
                VrchatLaunchOrigin::Default,
                &[],
                false,
                &logger,
            );
            if !launcher.is_running(7) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        assert!(launcher.is_running(7), "log was: {:?}", logger.snapshot());
        // Poll until the bootstrapper's exit opens the adoption
        // window.
        let adopt_deadline = Instant::now() + Duration::from_secs(30);
        while launcher.vrchat_adoptions.len() != 1 && Instant::now() < adopt_deadline {
            std::thread::sleep(Duration::from_millis(10));
            launcher.poll_exits(&logger, &[], false, 9001, &[]);
        }
        assert_eq!(
            launcher.vrchat_adoptions.len(),
            1,
            "log was: {:?}",
            logger.snapshot()
        );
        let instances = launcher.vrchat_instances();
        // The instance is still listed under its number, in the
        // starting state, with no game process id yet.
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].number, 1);
        assert_eq!(instances[0].state, VrchatInstanceState::Starting);
        assert_eq!(instances[0].pid, None);

        // Stopping the instance cancels its pending adoption and
        // the listing empties.
        assert!(launcher.stop_vrchat_instance(7, &logger));
        assert!(launcher.vrchat_instances().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn deferred_vrchat_launch_allocates_its_ports_when_it_fires() {
        // A bootstrapper that can actually be spawned here: a copy
        // of sleep under the bootstrapper's name.
        let sleep = ["/usr/bin/sleep", "/bin/sleep"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .expect("sleep must exist for the process tests");
        let dir =
            std::env::temp_dir().join(format!("vrc-ignition-deferred-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let bootstrapper_path = dir.join("launch.exe");
        std::fs::copy(sleep, &bootstrapper_path).expect("copy sleep");
        let bootstrapper = bootstrapper_path.to_string_lossy().to_string();

        let logger = Logger::new();
        let mut launcher = Launcher::default();
        let args = VrchatArgs {
            extra_args: "30".to_string(),
            ..VrchatArgs::default()
        };
        let ports = VrchatPortContext {
            avoid_in_conflict: true,
            avoid_out_conflict: true,
            listen_port: 9001,
            app_ports: vec![],
        };
        // One instance running with the configured pair.
        launcher.start_vrchat(
            7,
            "sleep",
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            false,
            &logger,
        );
        assert_eq!(launcher.vrchat_instance_ports.len(), 1);
        // The bootstrapper is busy: the second launch waits, and
        // no ports are allocated for it yet.
        launcher.start_vrchat(
            7,
            &bootstrapper,
            &args,
            &ports,
            VrchatLaunchOrigin::Default,
            &[],
            true,
            &logger,
        );
        assert_eq!(launcher.vrchat_instance_ports.len(), 1);
        // The bootstrapper clears and the launch fires: its ports
        // are allocated now, against the running instance.
        launcher.poll_exits(&logger, &[], false, 9001, &[]);
        assert_eq!(launcher.vrchat_instance_ports.len(), 2);
        assert!(launcher
            .vrchat_instance_ports
            .values()
            .any(|pair| *pair == (9100, 9101)));
        launcher.stop_all(&logger);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deferred_launches_are_listed_with_origin_and_remaining_wait() {
        // The panel lists the queue the header's Stop acts on:
        // each queued launch with the origin it will record
        // when it fires and the wait it has left, in request
        // order. An expired launch reads as no wait left (the
        // exit poll drops it).
        let mut launcher = Launcher::default();
        assert!(launcher.vrchat_deferred_launches().is_empty());
        let queued = |origin: VrchatLaunchOrigin, wait: Duration| VrchatDeferredLaunch {
            entry_id: 7,
            exe: "launch.exe".to_string(),
            args: VrchatArgs::default(),
            avoid_in_conflict: true,
            avoid_out_conflict: true,
            origin,
            deadline: Instant::now() + wait,
        };
        launcher.vrchat_deferred.push_back(queued(
            VrchatLaunchOrigin::Preset("Alpha".to_string()),
            Duration::from_secs(90),
        ));
        launcher
            .vrchat_deferred
            .push_back(queued(VrchatLaunchOrigin::Custom, Duration::ZERO));
        let listed = launcher.vrchat_deferred_launches();
        assert_eq!(listed.len(), 2);
        assert_eq!(
            listed[0].origin,
            VrchatLaunchOrigin::Preset("Alpha".to_string())
        );
        assert!(
            listed[0].remaining <= Duration::from_secs(90)
                && listed[0].remaining > Duration::from_secs(89),
            "remaining was {:?}",
            listed[0].remaining
        );
        assert_eq!(listed[1].origin, VrchatLaunchOrigin::Custom);
        assert_eq!(listed[1].remaining, Duration::ZERO);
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
