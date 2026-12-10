use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use eframe::egui;
use sysinfo::{ProcessRefreshKind, System};

use crate::i18n;
use crate::logger::Logger;

const VIRTUAL_DESKTOP_TCP_PORT: u16 = 38840;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionMethod {
    Oculus,
    SteamVr,
    VirtualDesktop,
    PicoConnect,
}

impl fmt::Display for DetectionMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oculus => write!(f, "Oculus"),
            // The signal is vrcompositor, i.e. SteamVR is running. It
            // cannot tell a wired headset from Steam Link streaming,
            // so the label names SteamVR, not Steam Link.
            Self::SteamVr => write!(f, "SteamVR"),
            Self::VirtualDesktop => write!(f, "Virtual Desktop"),
            Self::PicoConnect => write!(f, "PICO Connect"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HmdStatus {
    pub hmd_connected: bool,
    pub steamvr_running: bool,
    // VRChat.exe process presence. Like the other fields it reports
    // the true state from the first poll on: process presence needs
    // no history, so an already-running VRChat reads as running at
    // startup and the app's trigger evaluation treats that exactly
    // like the HMD and SteamVR sources (one start transition).
    pub vrchat_running: bool,
    // The VRChat.exe process id behind vrchat_running (the first
    // match when several exist), None while no client process is
    // present. The launcher adopts this process after the EAC
    // bootstrapper hands off to it (see launcher.rs).
    pub vrchat_pid: Option<u32>,
    // Every VRChat.exe process id, ascending. The adoption logic
    // works on the full set: a launch takes the set at its start
    // as the baseline of instances that are not its own, and only
    // a process outside that set can be the game it started (see
    // launcher.rs). vrchat_pid stays as the first element for the
    // readers that only need one.
    pub vrchat_pids: Vec<u32>,
    // A process named launch.exe is present: the EAC bootstrapper
    // is running (this launcher's own or another launcher's). The
    // bootstrapper is single-instance, so a VRChat launch made
    // while it is up is deferred until it exits (see launcher.rs).
    // The match is by process name only; an unrelated program
    // named launch.exe would also hold launches back, until the
    // deferral bound drops them.
    pub bootstrapper_running: bool,
    // The newest VRChat.exe process id (the one created last),
    // None while no client process is present. The launch
    // deferral's busy signal works on the newest process: it is
    // the one whose loading can still conflict with a new
    // launch.
    pub vrchat_newest_pid: Option<u32>,
    // The newest VRChat.exe process's main window size in
    // pixels, when it has a main window at all. The game has a
    // main window from early in its loading on, so the size is
    // the only part of the window state the busy signal can
    // work on; it is also what the busy diagnostics report (see
    // watch_loop).
    pub vrchat_main_window_size: Option<(u32, u32)>,
    // The newest VRChat.exe process's main window is up: it
    // exists and is at least the qualifying size (see
    // main_window_qualifies). The EAC single-instance
    // restriction covers the game while it loads EAC on its
    // splash screen, after the bootstrapper has already exited,
    // so the launch deferral treats a game without a qualifying
    // main window as busy the same way as the bootstrapper (see
    // launcher.rs). A game whose main window is up clears this
    // side of the busy state for good.
    pub vrchat_main_window_ready: bool,
    pub method: Option<DetectionMethod>,
}

impl HmdStatus {
    /// Whether the VRChat launch path is busy for the launch
    /// deferral: a bootstrapper is running, or a game process
    /// is present whose main window is not up yet.
    pub fn vrchat_launch_busy(&self) -> bool {
        self.bootstrapper_running || (self.vrchat_running && !self.vrchat_main_window_ready)
    }

    /// The trigger sources' states this snapshot stands for, the
    /// form condition evaluation and the transition bookkeeping
    /// work on.
    pub fn source_states(&self) -> crate::triggers::SourceStates {
        crate::triggers::SourceStates {
            hmd: self.hmd_connected,
            steamvr: self.steamvr_running,
            vrchat: self.vrchat_running,
        }
    }
}

pub struct HmdWatcher {
    status: Arc<Mutex<Arc<HmdStatus>>>,
    // The context repaint requests go to, behind a slot the app
    // refills: the window is destroyed and recreated while the
    // watcher keeps running (background mode), and each recreation
    // brings a new context. The watch thread reads the slot on
    // every status change, so a refill takes effect on the next
    // change without restarting the thread.
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    stop_tx: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl HmdWatcher {
    pub fn start(interval_ms: u64, logger: Logger, repaint_ctx: Option<egui::Context>) -> Self {
        let interval = Duration::from_millis(interval_ms.max(100));
        let status = Arc::new(Mutex::new(Arc::new(HmdStatus::default())));
        let shared_status = Arc::clone(&status);
        let repaint_ctx = Arc::new(Mutex::new(repaint_ctx));
        let thread_repaint_ctx = Arc::clone(&repaint_ctx);
        let (stop_tx, stop_rx) = mpsc::channel();

        let handle = thread::Builder::new()
            .name("hmd-watcher".to_string())
            .spawn(move || {
                watch_loop(interval, stop_rx, shared_status, logger, thread_repaint_ctx);
            })
            .ok();

        Self {
            status,
            repaint_ctx,
            stop_tx: Some(stop_tx),
            handle,
        }
    }

    /// Points the watch thread's repaint requests at a new window
    /// context (or none, while no window exists).
    pub fn set_repaint_ctx(&self, ctx: Option<egui::Context>) {
        if let Ok(mut guard) = self.repaint_ctx.lock() {
            *guard = ctx;
        }
    }

    pub fn status(&self) -> Arc<HmdStatus> {
        self.status
            .lock()
            .map(|guard| Arc::clone(&guard))
            .unwrap_or_else(|_| Arc::new(HmdStatus::default()))
    }
}

impl Drop for HmdWatcher {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn watch_loop(
    interval: Duration,
    stop_rx: mpsc::Receiver<()>,
    shared_status: Arc<Mutex<Arc<HmdStatus>>>,
    logger: Logger,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
) {
    let mut sys = System::new();
    let mut pico_tailer = PicoLogTailer::default();
    let mut prev = HmdStatus::default();
    // Game processes whose first observed main-window size has
    // been logged (see below); entries leave the set when the
    // process does, so a reused process id can log again.
    let mut window_size_logged: HashSet<u32> = HashSet::new();

    loop {
        let next = poll_once(&mut sys, &mut pico_tailer);

        if next != prev {
            if let Ok(mut guard) = shared_status.lock() {
                *guard = Arc::new(next.clone());
            }

            if !prev.hmd_connected && next.hmd_connected {
                let via = next
                    .method
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| i18n::t("log.watcher.unknown").to_string());
                logger.push(i18n::tf("log.watcher.hmd_connected", &[("via", &via)]));
            } else if prev.hmd_connected && !next.hmd_connected {
                let via = prev
                    .method
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| i18n::t("log.watcher.unknown").to_string());
                logger.push(i18n::tf("log.watcher.hmd_disconnected", &[("via", &via)]));
            }

            if !prev.vrchat_running && next.vrchat_running {
                logger.push(i18n::t("log.watcher.vrchat_started").to_string());
            } else if prev.vrchat_running && !next.vrchat_running {
                logger.push(i18n::t("log.watcher.vrchat_exited").to_string());
            }

            // Launch-path diagnostics, one line each: the reason
            // the path stopped being busy, and the first main
            // window size observed for a game process, whatever
            // it is — during the splash phase the game already
            // has a main window, so whether its size differs
            // from the loaded game's is what the threshold is
            // calibrated from.
            match busy_cleared_reason(&prev, &next) {
                Some(BusyCleared::MainWindowAppeared(width, height)) => {
                    logger.push(i18n::tf(
                        "log.watcher.vrchat_busy_cleared_window",
                        &[
                            ("width", &width.to_string()),
                            ("height", &height.to_string()),
                        ],
                    ));
                }
                Some(BusyCleared::BootstrapperGone) => {
                    logger
                        .push(i18n::t("log.watcher.vrchat_busy_cleared_bootstrapper").to_string());
                }
                Some(BusyCleared::ProcessGone) => {
                    logger.push(i18n::t("log.watcher.vrchat_busy_cleared_process").to_string());
                }
                None => {}
            }
            if let (Some(pid), Some(size)) = (next.vrchat_newest_pid, next.vrchat_main_window_size)
            {
                if window_size_logged.insert(pid) {
                    logger.push(i18n::tf(
                        "log.watcher.vrchat_window_size_first",
                        &[
                            ("pid", &pid.to_string()),
                            ("width", &size.0.to_string()),
                            ("height", &size.1.to_string()),
                        ],
                    ));
                }
            }
            window_size_logged.retain(|pid| next.vrchat_pids.contains(pid));

            let current_ctx = repaint_ctx.lock().ok().and_then(|guard| guard.clone());
            if let Some(ctx) = current_ctx {
                ctx.request_repaint();
            }
            prev = next;
        }

        if wait_for_stop(&stop_rx, interval) {
            break;
        }
    }
}

/// Waits out one poll interval, returning true as soon as a stop is
/// requested (or the sender is gone). A single recv_timeout is
/// enough: it wakes the moment the stop is sent, so slicing the wait
/// only added wakeups (20 per second at a 50 ms slice).
fn wait_for_stop(stop_rx: &mpsc::Receiver<()>, interval: Duration) -> bool {
    match stop_rx.recv_timeout(interval) {
        Ok(()) | Err(RecvTimeoutError::Disconnected) => true,
        Err(RecvTimeoutError::Timeout) => false,
    }
}

fn poll_once(sys: &mut System, pico_tailer: &mut PicoLogTailer) -> HmdStatus {
    // Detection needs process names only. `refresh_processes()` also
    // reads memory, CPU, disk usage and executable paths for every
    // process; keeping those details in this long-lived watcher adds
    // startup and resident-memory cost without changing any result.
    sys.refresh_processes_specifics(ProcessRefreshKind::new());

    let mut oculus = false;
    let mut steamvr_running = false;
    let mut vrchat_pids = Vec::new();
    let mut vrchat_newest: Option<(u64, u32)> = None;
    let mut bootstrapper_running = false;
    let mut vd_pids = Vec::new();

    for (pid, proc_info) in sys.processes() {
        let name = proc_info.name();
        if process_matches(name, "OculusDash") {
            oculus = true;
        }
        if process_matches(name, "vrcompositor") {
            steamvr_running = true;
        }
        if is_vrchat_process(name) {
            let pid_u32 = pid.as_u32();
            vrchat_pids.push(pid_u32);
            // The creation time rides along on the same process
            // refresh; only the newest game process decides the
            // launch path's busy signal, so the rest are not kept.
            let start = proc_info.start_time();
            let is_newest = match vrchat_newest {
                Some((newest_start, _)) => start >= newest_start,
                None => true,
            };
            if is_newest {
                vrchat_newest = Some((start, pid_u32));
            }
        }
        if is_bootstrapper_process(name) {
            bootstrapper_running = true;
        }
        if process_matches(name, "VirtualDesktop.Streamer") {
            vd_pids.push(pid.as_u32());
        }
    }
    // Ascending, so "the first match" is the same process on every
    // poll instead of depending on the process table's order.
    vrchat_pids.sort_unstable();
    let vrchat_pid = vrchat_pids.first().copied();

    let virtual_desktop =
        !vd_pids.is_empty() && has_established_tcp_on_port(&vd_pids, VIRTUAL_DESKTOP_TCP_PORT);
    let pico_connect = pico_tailer.poll();

    // Check dedicated runtimes before SteamVR so SteamVR running under them keeps the primary source.
    let method = if oculus {
        Some(DetectionMethod::Oculus)
    } else if virtual_desktop {
        Some(DetectionMethod::VirtualDesktop)
    } else if pico_connect {
        Some(DetectionMethod::PicoConnect)
    } else if steamvr_running {
        Some(DetectionMethod::SteamVr)
    } else {
        None
    };

    let vrchat_newest_pid = vrchat_newest.map(|(_, pid)| pid);
    // The newest game process's main window, read in the same
    // poll: its size decides whether that game is still loading
    // (see the field docs on HmdStatus).
    let vrchat_main_window_size = vrchat_newest_pid.and_then(crate::launcher::main_window_size);

    HmdStatus {
        hmd_connected: method.is_some(),
        steamvr_running,
        vrchat_running: vrchat_pid.is_some(),
        vrchat_pid,
        vrchat_pids,
        bootstrapper_running,
        vrchat_newest_pid,
        vrchat_main_window_size,
        vrchat_main_window_ready: main_window_qualifies(vrchat_main_window_size),
        method,
    }
}

/// The smallest main window, in pixels, that counts as the
/// game being up rather than still on its splash screen. A
/// first value, to be corrected from real-machine log data:
/// the watcher logs the first main-window size it sees for a
/// game process, and the launcher logs the size again at
/// adoption, so the splash phase's size and the loaded game's
/// size can be compared (see watch_loop).
const VRCHAT_MAIN_WINDOW_MIN_WIDTH: u32 = 640;
const VRCHAT_MAIN_WINDOW_MIN_HEIGHT: u32 = 480;

/// Whether a main window of this size (None: the process has
/// no main window) counts as the game being up.
fn main_window_qualifies(size: Option<(u32, u32)>) -> bool {
    match size {
        Some((width, height)) => {
            width >= VRCHAT_MAIN_WINDOW_MIN_WIDTH && height >= VRCHAT_MAIN_WINDOW_MIN_HEIGHT
        }
        None => false,
    }
}

/// Why the VRChat launch path stopped being busy between two
/// polls, for the one diagnostic line the watcher logs then.
#[derive(Debug, PartialEq, Eq)]
enum BusyCleared {
    /// The newest game process's main window appeared, at this
    /// pixel size.
    MainWindowAppeared(u32, u32),
    /// The bootstrapper exited, and nothing else held the path.
    BootstrapperGone,
    /// The game process that was loading exited.
    ProcessGone,
}

/// The reason the launch path cleared between `prev` and
/// `next`, or None when it did not clear (it was not busy, or
/// it still is). The main window appearing is named first: it
/// is the normal end of a load. A game process that vanished
/// while loading is named next; what remains is the
/// bootstrapper having been the only thing holding the path.
fn busy_cleared_reason(prev: &HmdStatus, next: &HmdStatus) -> Option<BusyCleared> {
    if !prev.vrchat_launch_busy() || next.vrchat_launch_busy() {
        return None;
    }
    if !prev.vrchat_main_window_ready
        && next.vrchat_main_window_ready
        && next.vrchat_newest_pid.is_some()
        && prev.vrchat_newest_pid == next.vrchat_newest_pid
    {
        let (width, height) = next.vrchat_main_window_size.unwrap_or((0, 0));
        return Some(BusyCleared::MainWindowAppeared(width, height));
    }
    if prev.vrchat_running && !next.vrchat_running {
        return Some(BusyCleared::ProcessGone);
    }
    Some(BusyCleared::BootstrapperGone)
}

/// Whether a process name is the VRChat client itself. The install
/// helper (VRChat Installation Helper) and the crash handler are
/// different executables and do not match.
fn is_vrchat_process(proc_name: &str) -> bool {
    process_matches(proc_name, "VRChat")
}

/// Whether a process name is the EAC bootstrapper, launch.exe.
/// The name is generic, so this is a presence signal for the
/// launch deferral (see HmdStatus::bootstrapper_running), not an
/// identification of a specific install.
fn is_bootstrapper_process(proc_name: &str) -> bool {
    process_matches(proc_name, "launch")
}

fn process_matches(proc_name: &str, expected: &str) -> bool {
    if proc_name.eq_ignore_ascii_case(expected) {
        return true;
    }
    proc_name.is_ascii()
        && proc_name.len() == expected.len() + 4
        && proc_name[..expected.len()].eq_ignore_ascii_case(expected)
        && proc_name[expected.len()..].eq_ignore_ascii_case(".exe")
}

#[cfg(windows)]
fn has_established_tcp_on_port(pids: &[u32], port: u16) -> bool {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, MIB_TCP_STATE_ESTAB,
        TCP_TABLE_OWNER_PID_ALL,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    if pids.is_empty() {
        return false;
    }

    let header_bytes = std::mem::size_of::<u32>();
    let row_bytes = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();

    let Some(buf) = crate::platform::read_ip_table(|ptr, size| unsafe {
        GetExtendedTcpTable(ptr, size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_ALL, 0)
    }) else {
        return false;
    };
    let buf_bytes = buf.len() * std::mem::size_of::<u32>();
    let table_ptr = buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
    let count = unsafe { (*table_ptr).dwNumEntries } as usize;
    let max_rows = (buf_bytes - header_bytes) / row_bytes;
    let safe_count = count.min(max_rows);
    let row_ptr = unsafe { std::ptr::addr_of!((*table_ptr).table) }.cast::<MIB_TCPROW_OWNER_PID>();
    let rows = unsafe { std::slice::from_raw_parts(row_ptr, safe_count) };
    rows.iter().any(|row| {
        pids.contains(&row.dwOwningPid)
            && row.dwState == MIB_TCP_STATE_ESTAB as u32
            && u16::from_be(row.dwLocalPort as u16) == port
    })
}

#[cfg(not(windows))]
fn has_established_tcp_on_port(_pids: &[u32], _port: u16) -> bool {
    false
}

#[derive(Default)]
struct PicoLogTailer {
    initialized: bool,
    current_file: Option<PathBuf>,
    offset: u64,
    pending: Vec<u8>,
    connected: bool,
    /// The logs directory's modified time at the last directory
    /// scan. Creating or deleting a log file changes it; appending
    /// to a log does not, so between changes the tailer stats only
    /// the directory and its known file instead of listing the
    /// whole directory on every poll.
    last_scan_dir_modified: Option<SystemTime>,
}

/// The connection state a PICO log line sets when it carries one
/// of the markers: a start_link line connects, a disconnect
/// request line drops the connection. Other lines set nothing.
fn pico_line_connection_state(line: &str) -> Option<bool> {
    if line.contains("key: start_link,") {
        Some(true)
    } else if line.contains("type: DisconnectFromPeerDeviceRequest") {
        Some(false)
    } else {
        None
    }
}

impl PicoLogTailer {
    fn reset_file(&mut self) {
        self.current_file = None;
        self.last_scan_dir_modified = None;
        self.offset = 0;
        self.pending.clear();
        self.connected = false;
        // The next file seen counts as a first poll again, so a log
        // file that reappears is seeded from its tail (see poll)
        // instead of being read from the start.
        self.initialized = false;
    }

    fn apply_line(&mut self, line: &str) {
        if let Some(state) = pico_line_connection_state(line) {
            self.connected = state;
        }
    }

    fn ingest(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        // Walk the buffered bytes once, applying each complete
        // line, then drop the consumed prefix with a single drain:
        // draining per line made ingest quadratic in the chunk
        // size and allocated a Vec per line.
        let mut consumed = 0;
        while let Some(rel) = self.pending[consumed..].iter().position(|&b| b == b'\n') {
            let end = consumed + rel + 1;
            let line = String::from_utf8_lossy(&self.pending[consumed..end]);
            if let Some(state) = pico_line_connection_state(&line) {
                self.connected = state;
            }
            consumed = end;
        }
        self.pending.drain(..consumed);
    }

    /// Seeds the connected state from the last chunk of a log file,
    /// so a session that connected before this app started is not
    /// missed: its start_link line sits near the end of the log.
    /// Only the latest markers in the tail count, in file order.
    fn seed_from_tail(&mut self, path: &Path) {
        const TAIL_BYTES: u64 = 64 * 1024;

        let Ok(mut file) = File::open(path) else {
            return;
        };
        let Ok(meta) = file.metadata() else {
            return;
        };
        let start = meta.len().saturating_sub(TAIL_BYTES);
        if file.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() {
            return;
        }
        let text = String::from_utf8_lossy(&buf);
        let mut lines = text.split('\n');
        if start > 0 {
            // The first segment is the middle of a line; skip it.
            lines.next();
        }
        for line in lines {
            self.apply_line(line);
        }
    }

    fn poll(&mut self) -> bool {
        let is_first_poll = !self.initialized;
        self.initialized = true;

        let Some(dir) = pico_logs_dir() else {
            self.reset_file();
            return false;
        };
        // Re-list the directory only when its modified time says
        // the file set changed (or nothing is known yet); otherwise
        // keep tailing the file already found.
        let dir_modified = fs::metadata(&dir).and_then(|meta| meta.modified()).ok();
        let newest = if self.current_file.is_some()
            && dir_modified.is_some()
            && dir_modified == self.last_scan_dir_modified
        {
            self.current_file.clone().expect("checked above")
        } else {
            self.last_scan_dir_modified = dir_modified;
            let Some(newest) = find_newest_pico_log(&dir) else {
                self.reset_file();
                return false;
            };
            newest
        };

        if self.current_file.as_ref() != Some(&newest) {
            self.current_file = Some(newest.clone());
            self.pending.clear();
            if is_first_poll {
                // Tail from EOF, but seed the state from the tail of
                // the log first: a session that is already connected
                // has its start_link behind us, and EOF-only tailing
                // would report it as disconnected until it reconnects.
                self.offset = fs::metadata(&newest).map(|m| m.len()).unwrap_or(0);
                self.seed_from_tail(&newest);
                return self.connected;
            }
            self.offset = 0;
        }

        // Stat before opening: most polls find the file unchanged
        // and return here without paying for the open.
        let Ok(meta) = fs::metadata(&newest) else {
            return self.connected;
        };
        let len = meta.len();
        if len < self.offset {
            self.offset = 0;
            self.pending.clear();
        }
        if len == self.offset {
            return self.connected;
        }
        let Ok(mut file) = File::open(&newest) else {
            return self.connected;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return self.connected;
        }

        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() {
            return self.connected;
        }
        self.offset += buf.len() as u64;
        self.ingest(&buf);

        self.connected
    }
}

fn pico_logs_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("PICO Connect").join("logs"))
}

fn find_newest_pico_log(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<(SystemTime, String, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !(lower.starts_with("pico_connect") && lower.ends_with(".log")) {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let replace = match &best {
            None => true,
            Some((best_time, best_name, _)) => (modified, &name) > (*best_time, best_name),
        };
        if replace {
            best = Some((modified, name, path));
        }
    }
    best.map(|(_, _, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_state(content: &str) -> bool {
        let dir = std::env::temp_dir().join(format!(
            "vrc_ignition_pico_test_{}_{}",
            std::process::id(),
            content.len()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("pico_connect_test.log");
        std::fs::write(&path, content).expect("write log");
        let mut tailer = PicoLogTailer::default();
        tailer.seed_from_tail(&path);
        let connected = tailer.connected;
        let _ = std::fs::remove_dir_all(&dir);
        connected
    }

    #[test]
    fn name_only_refresh_keeps_process_names_available() {
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessRefreshKind::new());
        let current_pid = sysinfo::Pid::from_u32(std::process::id());
        let process = sys
            .process(current_pid)
            .expect("the current process should be present after refresh");
        assert!(!process.name().is_empty());
    }

    #[test]
    fn name_only_refresh_keeps_process_start_times_available() {
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessRefreshKind::new());
        let current_pid = sysinfo::Pid::from_u32(std::process::id());
        let process = sys
            .process(current_pid)
            .expect("the current process should be present after refresh");
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        assert!(process.start_time() > 0 && process.start_time() <= now);
    }

    #[test]
    fn main_window_qualifies_at_the_bound() {
        assert!(main_window_qualifies(Some((640, 480))));
        assert!(main_window_qualifies(Some((1920, 1080))));
        // A splash-sized window does not qualify, in either
        // dimension, and neither does no window at all.
        assert!(!main_window_qualifies(Some((639, 480))));
        assert!(!main_window_qualifies(Some((640, 479))));
        assert!(!main_window_qualifies(Some((400, 300))));
        assert!(!main_window_qualifies(None));
    }

    fn status_with(bootstrapper: bool, pids: &[u32], size: Option<(u32, u32)>) -> HmdStatus {
        HmdStatus {
            vrchat_running: !pids.is_empty(),
            vrchat_pid: pids.first().copied(),
            vrchat_pids: pids.to_vec(),
            vrchat_newest_pid: pids.last().copied(),
            vrchat_main_window_size: size,
            vrchat_main_window_ready: main_window_qualifies(size),
            bootstrapper_running: bootstrapper,
            ..Default::default()
        }
    }

    #[test]
    fn launch_busy_follows_the_bootstrapper_and_the_main_window() {
        // No game, no bootstrapper: clear.
        assert!(!status_with(false, &[], None).vrchat_launch_busy());
        // A bootstrapper alone holds the path.
        assert!(status_with(true, &[], None).vrchat_launch_busy());
        // A game with no window yet, or only a splash window,
        // holds it too.
        assert!(status_with(false, &[10], None).vrchat_launch_busy());
        assert!(status_with(false, &[10], Some((400, 300))).vrchat_launch_busy());
        // A game whose main window is up does not.
        assert!(!status_with(false, &[10], Some((1920, 1080))).vrchat_launch_busy());
    }

    #[test]
    fn busy_cleared_reason_names_what_cleared() {
        let loading = status_with(false, &[10], Some((400, 300)));
        let up = status_with(false, &[10], Some((1920, 1080)));
        // The normal end of a load: the main window appeared.
        assert_eq!(
            busy_cleared_reason(&loading, &up),
            Some(BusyCleared::MainWindowAppeared(1920, 1080))
        );
        // Still busy, and never busy: no reason.
        assert_eq!(busy_cleared_reason(&loading, &loading), None);
        assert_eq!(busy_cleared_reason(&up, &up), None);
        // The loading process exited instead.
        let gone = status_with(false, &[], None);
        assert_eq!(
            busy_cleared_reason(&loading, &gone),
            Some(BusyCleared::ProcessGone)
        );
        // The bootstrapper was the only hold on the path.
        let held = status_with(true, &[10], Some((1920, 1080)));
        assert_eq!(
            busy_cleared_reason(&held, &up),
            Some(BusyCleared::BootstrapperGone)
        );
    }

    #[test]
    fn vrchat_process_name_matching() {
        assert!(is_vrchat_process("VRChat"));
        assert!(is_vrchat_process("VRChat.exe"));
        assert!(is_vrchat_process("vrchat.EXE"));
        assert!(!is_vrchat_process("VRChat Installation Helper.exe"));
        assert!(!is_vrchat_process("VRChatHelper"));
        assert!(!is_vrchat_process("vrcompositor"));
        assert!(!is_vrchat_process(""));
    }

    #[test]
    fn bootstrapper_process_name_matching() {
        assert!(is_bootstrapper_process("launch"));
        assert!(is_bootstrapper_process("launch.exe"));
        assert!(is_bootstrapper_process("LAUNCH.EXE"));
        // Longer names that merely start with the word do not match.
        assert!(!is_bootstrapper_process("launcher.exe"));
        assert!(!is_bootstrapper_process("LaunchPad.exe"));
        assert!(!is_bootstrapper_process("VRChat.exe"));
        assert!(!is_bootstrapper_process(""));
    }

    #[test]
    fn seed_reads_the_latest_marker_in_the_tail() {
        // Connected, with no disconnect after: already-connected
        // sessions are picked up at startup.
        assert!(seed_state("noise\nkey: start_link, session\nmore\n"));
        // A disconnect after the connect wins.
        assert!(!seed_state(
            "key: start_link, session\ntype: DisconnectFromPeerDeviceRequest\n"
        ));
        // No markers at all stays disconnected.
        assert!(!seed_state("just noise\n"));
    }
    #[test]
    fn source_states_map_all_watcher_flags() {
        assert_eq!(
            HmdStatus {
                hmd_connected: true,
                steamvr_running: false,
                vrchat_running: true,
                vrchat_pid: Some(42),
                vrchat_pids: vec![42],
                bootstrapper_running: false,
                vrchat_newest_pid: Some(42),
                vrchat_main_window_size: None,
                vrchat_main_window_ready: false,
                method: None,
            }
            .source_states(),
            crate::triggers::SourceStates {
                hmd: true,
                steamvr: false,
                vrchat: true,
            }
        );
    }

    #[test]
    fn ingest_applies_complete_lines_and_keeps_the_partial_one() {
        let mut tailer = PicoLogTailer::default();
        // A marker split across two chunks applies only once the
        // line completes; the partial line stays buffered.
        tailer.ingest(b"noise\nkey: start_li");
        assert!(!tailer.connected);
        assert_eq!(tailer.pending, b"key: start_li");
        tailer.ingest(b"nk, session\ntype: DisconnectFromPeerDeviceRequest\n");
        assert!(!tailer.connected);
        assert!(tailer.pending.is_empty());
        // Several lines in one chunk apply in order.
        tailer.ingest(b"key: start_link, again\nnoise\n");
        assert!(tailer.connected);
        assert!(tailer.pending.is_empty());
    }
}
