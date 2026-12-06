use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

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
    // A VRChat.exe process is still inside its startup window
    // (VRCHAT_STARTUP_WINDOW from its creation): the game is
    // loading EAC on its splash screen, after the bootstrapper
    // has already exited, and the EAC single-instance restriction
    // covers that phase too, so the launch deferral treats it as
    // busy the same way as the bootstrapper (see launcher.rs). A
    // game that has been running longer than the window does not
    // set this.
    pub vrchat_starting: bool,
    pub method: Option<DetectionMethod>,
}

impl HmdStatus {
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
    status: Arc<Mutex<HmdStatus>>,
    first_poll_complete: Arc<AtomicBool>,
    stop_tx: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl HmdWatcher {
    pub fn start(interval_ms: u64, logger: Logger, repaint_ctx: Option<egui::Context>) -> Self {
        let interval = Duration::from_millis(interval_ms.max(100));
        let status = Arc::new(Mutex::new(HmdStatus::default()));
        let shared_status = Arc::clone(&status);
        let first_poll_complete = Arc::new(AtomicBool::new(false));
        let shared_first_poll_complete = Arc::clone(&first_poll_complete);
        let (stop_tx, stop_rx) = mpsc::channel();

        let handle = thread::Builder::new()
            .name("hmd-watcher".to_string())
            .spawn(move || {
                watch_loop(
                    interval,
                    stop_rx,
                    shared_status,
                    shared_first_poll_complete,
                    logger,
                    repaint_ctx,
                );
            })
            .ok();

        Self {
            status,
            first_poll_complete,
            stop_tx: Some(stop_tx),
            handle,
        }
    }

    pub fn status(&self) -> HmdStatus {
        self.status
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Waits briefly for the first OS process/device poll. Runtime
    /// handoffs use this to seed their previous source state, preventing
    /// an already-active source from being mistaken for a new event.
    pub fn wait_for_initial_poll(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !self.first_poll_complete.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
        true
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
    shared_status: Arc<Mutex<HmdStatus>>,
    first_poll_complete: Arc<AtomicBool>,
    logger: Logger,
    repaint_ctx: Option<egui::Context>,
) {
    let mut sys = System::new();
    let mut pico_tailer = PicoLogTailer::default();
    let mut prev = HmdStatus::default();

    loop {
        let next = poll_once(&mut sys, &mut pico_tailer);

        if next != prev {
            if let Ok(mut guard) = shared_status.lock() {
                *guard = next.clone();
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

            if let Some(ref ctx) = repaint_ctx {
                ctx.request_repaint();
            }
            prev = next;
        }

        first_poll_complete.store(true, Ordering::Release);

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
    let mut vrchat_newest_start: Option<u64> = None;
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
            vrchat_pids.push(pid.as_u32());
            // The creation time rides along on the same process
            // refresh; only the newest one decides the startup
            // window, so the rest are not kept.
            let start = proc_info.start_time();
            vrchat_newest_start =
                Some(vrchat_newest_start.map_or(start, |newest| newest.max(start)));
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

    let now_secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    HmdStatus {
        hmd_connected: method.is_some(),
        steamvr_running,
        vrchat_running: vrchat_pid.is_some(),
        vrchat_pid,
        vrchat_pids,
        bootstrapper_running,
        vrchat_starting: vrchat_starting(vrchat_newest_start, now_secs),
        method,
    }
}

/// How long after a VRChat.exe process is created it still
/// counts as starting. The EAC single-instance restriction
/// covers the game while it loads EAC on its splash screen,
/// after the bootstrapper has already exited, so the launch
/// deferral holds launches back for this long past a game
/// process's appearance. The bound is a chosen constant
/// covering that loading, not a measured EAC signal.
const VRCHAT_STARTUP_WINDOW: Duration = Duration::from_secs(30);

/// Whether the newest VRChat process (created at
/// `newest_start_time`, seconds since the epoch, None while no
/// game process is present) is still inside its startup window
/// at `now` (same scale). A creation time in the future counts
/// as inside: the two clock readings cannot be reconciled, and
/// holding a launch back is the safe side. A creation time of 0
/// (the platform could not report one) reads as long past the
/// window, so an unmeasurable process never holds launches back
/// for good.
fn vrchat_starting(newest_start_time: Option<u64>, now: u64) -> bool {
    match newest_start_time {
        Some(start) => now.saturating_sub(start) < VRCHAT_STARTUP_WINDOW.as_secs(),
        None => false,
    }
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
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, MIB_TCP_STATE_ESTAB,
        TCP_TABLE_OWNER_PID_ALL,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    if pids.is_empty() {
        return false;
    }

    let mut size: u32 = 0;
    let mut buf: Vec<u32> = Vec::new();
    let header_bytes = std::mem::size_of::<u32>();
    let row_bytes = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();

    for _ in 0..4 {
        let ptr: *mut c_void = if buf.is_empty() {
            std::ptr::null_mut()
        } else {
            buf.as_mut_ptr().cast()
        };
        let ret = unsafe {
            GetExtendedTcpTable(
                ptr,
                &mut size,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if ret == NO_ERROR {
            let buf_bytes = buf.len() * std::mem::size_of::<u32>();
            if buf.is_empty() || buf_bytes < header_bytes {
                return false;
            }
            let table_ptr = buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
            let count = unsafe { (*table_ptr).dwNumEntries } as usize;
            let max_rows = (buf_bytes - header_bytes) / row_bytes;
            let safe_count = count.min(max_rows);
            let row_ptr =
                unsafe { std::ptr::addr_of!((*table_ptr).table) }.cast::<MIB_TCPROW_OWNER_PID>();
            let rows = unsafe { std::slice::from_raw_parts(row_ptr, safe_count) };
            return rows.iter().any(|row| {
                pids.contains(&row.dwOwningPid)
                    && row.dwState == MIB_TCP_STATE_ESTAB as u32
                    && u16::from_be(row.dwLocalPort as u16) == port
            });
        }
        if ret != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return false;
        }
        buf.resize((size as usize).div_ceil(std::mem::size_of::<u32>()), 0);
    }

    false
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
        if line.contains("key: start_link,") {
            self.connected = true;
        } else if line.contains("type: DisconnectFromPeerDeviceRequest") {
            self.connected = false;
        }
    }

    fn ingest(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.pending.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            self.apply_line(&line);
        }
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

        let Ok(mut file) = File::open(&newest) else {
            return self.connected;
        };
        let Ok(meta) = file.metadata() else {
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
    fn vrchat_starting_inside_the_window() {
        // Created 10 seconds ago: still loading.
        assert!(vrchat_starting(Some(1_000), 1_010));
        // Created in the future (clock readings disagree): the
        // safe side is to treat it as inside.
        assert!(vrchat_starting(Some(2_000), 1_000));
    }

    #[test]
    fn vrchat_starting_after_the_window() {
        // At the bound the window is over.
        assert!(!vrchat_starting(Some(1_000), 1_030));
        // A game started minutes ago never holds launches back.
        assert!(!vrchat_starting(Some(1_000), 4_600));
        // No game process, and an unmeasurable creation time.
        assert!(!vrchat_starting(None, 1_000));
        assert!(!vrchat_starting(Some(0), 1_700_000_000));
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
}
