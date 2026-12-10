use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::net::UdpSocket;
use tokio::sync::{oneshot, watch};

use crate::i18n;
use crate::logger::Logger;
use crate::oscquery::{DiscoveryStage, DiscoveryState, OscQueryService, SharedDiscoveryState};
use crate::portowner::{udp_port_owner, PortOwner};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayTarget {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub enabled: bool,
    pub resolved_ip: Option<SocketAddr>,
}

impl RelayTarget {
    pub fn new(name: String, host: String, port: u16, enabled: bool) -> Self {
        let trimmed = host.trim().to_string();
        let resolved_ip = trimmed
            .parse::<IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, port));
        Self {
            name,
            host: trimmed,
            port,
            enabled,
            resolved_ip,
        }
    }
}

#[derive(Clone, Default)]
pub struct RelayStats {
    rx_packets: Arc<AtomicU64>,
    tx_packets: Arc<AtomicU64>,
}

impl RelayStats {
    pub fn rx(&self) -> u64 {
        self.rx_packets.load(Ordering::Relaxed)
    }

    pub fn tx(&self) -> u64 {
        self.tx_packets.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayMode {
    Fixed,
    OscQueryFallback,
}

#[derive(Debug, Clone)]
pub struct PortConflict {
    pub port: u16,
    pub owner: Option<PortOwner>,
    pub owner_is_self: bool,
}

pub enum StartOutcome {
    Started,
    PortInUse(PortConflict),
    Failed,
}

/// Whether any destination receives the relay: an enabled app
/// with OSC on. Drives the no-targets hint both runtimes log.
pub fn any_relay_targets<'a>(
    configs: impl Iterator<Item = &'a crate::config::DestinationConfig>,
) -> bool {
    configs.into_iter().any(|d| d.use_osc && d.enabled)
}

/// The launch-time relay start both runtimes perform when
/// auto-start is on, with its log lines. Unlike a manual start it
/// never leaves a pending conflict prompt: when the port is taken
/// and the fallback would need confirmation, the auto-start is
/// skipped and the relay stays stopped. Returns true when the
/// caller should run its own fallback start (the two runtimes'
/// fallback starts differ in the state they keep).
pub fn start_auto_on_launch(
    relay: &mut RelayController,
    listen_port: u16,
    auto_fallback: bool,
    has_targets: bool,
    logger: &Logger,
) -> bool {
    match relay.start(listen_port) {
        StartOutcome::Started => {
            logger.push(i18n::t("log.app.auto_started"));
            if !has_targets {
                logger.push(i18n::t("log.app.no_targets"));
            }
            false
        }
        StartOutcome::PortInUse(conflict) => {
            if conflict.owner_is_self {
                logger.push(i18n::t("log.app.auto_skipped_self"));
                false
            } else if auto_fallback {
                logger.push(i18n::t("log.app.auto_fallback"));
                true
            } else {
                logger.push(i18n::t("log.app.auto_skipped_confirm"));
                false
            }
        }
        StartOutcome::Failed => {
            logger.push(i18n::t("log.app.auto_failed"));
            false
        }
    }
}

struct RunningRelay {
    listen_port: u16,
    mode: RelayMode,
    stop_tx: Option<oneshot::Sender<()>>,
    is_active: Arc<AtomicBool>,
    discovery: Option<SharedDiscoveryState>,
    oscquery: Option<OscQueryService>,
    handle: std::thread::JoinHandle<()>,
}

/// The context repaint requests go to, behind a slot shared
/// with the relay worker thread: the window is destroyed and
/// recreated while the relay keeps running (background mode),
/// and each recreation brings a new context. Sharing the slot
/// (instead of handing the worker a clone at start) is what
/// lets a background transition clear the last window's context
/// out of the worker too — a retained context keeps its font
/// atlas and widget state allocated for the whole phase.
type RepaintCtxSlot = Arc<Mutex<Option<egui::Context>>>;

fn repaint_ctx_slot(ctx: Option<egui::Context>) -> RepaintCtxSlot {
    Arc::new(Mutex::new(ctx))
}

fn slot_ctx(slot: &RepaintCtxSlot) -> Option<egui::Context> {
    slot.lock().ok().and_then(|guard| guard.clone())
}

/// One queued host-name resolution for the resident resolver
/// worker, carrying the target-list generation it was made for.
struct ResolveRequest {
    generation: u64,
    targets: Vec<RelayTarget>,
}

/// The body of the resident `osc-target-resolver` worker. Waits for
/// target lists, coalesces any that queued up while it was busy down
/// to the newest one (a replaced list is not worth a DNS call each),
/// resolves that list's host names, and hands the result back
/// through the watch channel when its generation is still the
/// current one — the same guard the per-update threads used. Exits
/// when the controller drops the sender.
fn run_resolver_worker(
    rx: mpsc::Receiver<ResolveRequest>,
    tx: watch::Sender<Vec<RelayTarget>>,
    generation_counter: Arc<AtomicU64>,
    logger: Logger,
) {
    while let Ok(mut request) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            request = newer;
        }
        let errors = resolve_target_ips(&mut request.targets);
        if generation_counter.load(Ordering::SeqCst) == request.generation {
            for error in errors {
                logger.push(error);
            }
            tx.send_replace(request.targets);
        }
    }
}

pub struct RelayController {
    targets_tx: watch::Sender<Vec<RelayTarget>>,
    targets_generation: Arc<AtomicU64>,
    resolver_tx: Mutex<Option<mpsc::Sender<ResolveRequest>>>,
    stats: RelayStats,
    logger: Logger,
    repaint_ctx: RepaintCtxSlot,
    running: Option<RunningRelay>,
}

impl RelayController {
    pub fn new(logger: Logger, repaint_ctx: Option<egui::Context>) -> Self {
        let (targets_tx, _) = watch::channel(Vec::new());
        Self {
            targets_tx,
            targets_generation: Arc::new(AtomicU64::new(0)),
            resolver_tx: Mutex::new(None),
            stats: RelayStats::default(),
            logger,
            repaint_ctx: repaint_ctx_slot(repaint_ctx),
            running: None,
        }
    }

    /// Rebinds the context repaint requests go to, or clears it
    /// (None, at a background transition: the window is gone, and
    /// every retained clone of its context would keep the
    /// context alive). A running fallback discovery is rebound
    /// or cleared with it, and the worker thread reads the same
    /// slot, so it lets go at the same moment.
    pub fn set_repaint_ctx(&mut self, ctx: Option<egui::Context>) {
        if let Ok(mut guard) = self.repaint_ctx.lock() {
            *guard = ctx.clone();
        }
        if let Some(running) = &self.running {
            if let Some(discovery) = &running.discovery {
                discovery.set_repaint_ctx(ctx);
            }
        }
    }

    pub fn stats(&self) -> &RelayStats {
        &self.stats
    }

    pub fn update_targets(&self, mut targets: Vec<RelayTarget>) {
        let generation = self.targets_generation.fetch_add(1, Ordering::SeqCst) + 1;
        // Carry resolved addresses over from the current list, keyed
        // by (host, port): a rebuild caused by an unrelated edit then
        // never drops a working address while re-resolution runs.
        {
            let current = self.targets_tx.borrow();
            for target in targets.iter_mut() {
                if target.resolved_ip.is_none() {
                    target.resolved_ip = current
                        .iter()
                        .find(|old| old.host == target.host && old.port == target.port)
                        .and_then(|old| old.resolved_ip);
                }
            }
        }
        // Literal addresses are already resolved; send what we have
        // now so the relay never waits on name resolution.
        self.targets_tx.send_replace(targets.clone());
        if !targets
            .iter()
            .any(|t| t.resolved_ip.is_none() && !t.host.is_empty())
        {
            return;
        }
        // Host names are resolved by one resident worker, off both
        // the UI thread and the packet path. The worker coalesces
        // queued lists down to the newest, and the generation guard
        // keeps a slow result from overwriting a newer target list;
        // error lines are logged only when the result is still the
        // current one, so typing a host name does not log an error
        // per keystroke for lists that were already replaced.
        if let Err(err) = self.queue_resolution(generation, targets) {
            self.logger.push(i18n::tf(
                "log.relay.resolver_spawn_failed",
                &[("error", &err.to_string())],
            ));
        }
    }

    /// Hands a target list to the resident resolver worker, starting
    /// the worker on first use. The worker holds the only receiver,
    /// so a send can only fail if it died; a dead worker is replaced
    /// once before giving up.
    fn queue_resolution(&self, generation: u64, targets: Vec<RelayTarget>) -> std::io::Result<()> {
        let mut request = ResolveRequest {
            generation,
            targets,
        };
        let mut slot = self.resolver_tx.lock().unwrap();
        let mut replaced = false;
        loop {
            if slot.is_none() {
                let (tx, rx) = mpsc::channel::<ResolveRequest>();
                let watch_tx = self.targets_tx.clone();
                let generation_counter = Arc::clone(&self.targets_generation);
                let logger = self.logger.clone();
                std::thread::Builder::new()
                    .name("osc-target-resolver".to_string())
                    .spawn(move || run_resolver_worker(rx, watch_tx, generation_counter, logger))?;
                *slot = Some(tx);
            }
            match slot.as_ref().unwrap().send(request) {
                Ok(()) => return Ok(()),
                Err(mpsc::SendError(failed)) => {
                    request = failed;
                    *slot = None;
                    if replaced {
                        return Err(std::io::Error::other("resolver worker unavailable"));
                    }
                    replaced = true;
                }
            }
        }
    }

    /// Re-sends the current targets so host names are resolved again.
    /// Called on relay start, which is the recovery point when an
    /// earlier resolution failed (for example DNS was down).
    fn refresh_targets(&self) {
        let current = self.targets_tx.borrow().clone();
        self.update_targets(current);
    }

    pub fn is_running(&mut self) -> bool {
        if let Some(ref running) = self.running {
            if running.is_active.load(Ordering::SeqCst) {
                return true;
            }
            self.running = None;
        }
        false
    }

    pub fn mode(&self) -> Option<RelayMode> {
        self.running.as_ref().map(|running| running.mode)
    }

    pub fn discovery_stage(&self) -> Option<DiscoveryStage> {
        self.running
            .as_ref()
            .and_then(|running| running.discovery.as_ref())
            .map(|state| state.stage())
    }

    pub fn start(&mut self, listen_port: u16) -> StartOutcome {
        if self.is_running() {
            return StartOutcome::Started;
        }
        if listen_port == 0 {
            let msg = i18n::t("log.relay.invalid_port").to_string();
            self.logger.push(&msg);
            return StartOutcome::Failed;
        }

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], listen_port));
        let recv_socket = match std::net::UdpSocket::bind(bind_addr) {
            Ok(socket) => socket,
            Err(err) => {
                if err.kind() == ErrorKind::AddrInUse {
                    let owner = udp_port_owner(listen_port);
                    let owner_is_self = owner
                        .as_ref()
                        .map(|o| is_own_process_name(&o.process_name))
                        .unwrap_or(false);
                    let msg = match &owner {
                        Some(owner) => i18n::tf(
                            "log.relay.port_in_use",
                            &[
                                ("port", &listen_port.to_string()),
                                ("name", &owner.process_name),
                                ("pid", &owner.pid.to_string()),
                                ("error", &err.to_string()),
                            ],
                        ),
                        None => i18n::tf(
                            "log.relay.port_in_use_unknown",
                            &[
                                ("port", &listen_port.to_string()),
                                ("error", &err.to_string()),
                            ],
                        ),
                    };
                    self.logger.push(&msg);
                    return StartOutcome::PortInUse(PortConflict {
                        port: listen_port,
                        owner,
                        owner_is_self,
                    });
                }
                let msg = i18n::tf(
                    "log.relay.bind_failed",
                    &[
                        ("port", &listen_port.to_string()),
                        ("error", &err.to_string()),
                    ],
                );
                self.logger.push(&msg);
                return StartOutcome::Failed;
            }
        };

        self.refresh_targets();
        match self.spawn_relay(recv_socket, listen_port, RelayMode::Fixed, None, None, None) {
            Ok(()) => {
                self.logger.push(i18n::tf(
                    "log.relay.started",
                    &[("port", &listen_port.to_string())],
                ));
                StartOutcome::Started
            }
            Err(_) => StartOutcome::Failed,
        }
    }

    pub fn start_fallback(
        &mut self,
        blocked_listen_port: u16,
        advertised_ip: std::net::Ipv4Addr,
        advertised_is_override: bool,
    ) -> Result<u16, String> {
        if self.is_running() {
            return Err(i18n::t("log.relay.already_running").to_string());
        }

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], 0));
        let recv_socket = std::net::UdpSocket::bind(bind_addr).map_err(|err| {
            i18n::tf(
                "log.relay.fallback_bind_failed",
                &[("error", &err.to_string())],
            )
        })?;
        let ephemeral_port = recv_socket
            .local_addr()
            .map_err(|err| {
                i18n::tf(
                    "log.relay.fallback_port_read_failed",
                    &[("error", &err.to_string())],
                )
            })?
            .port();

        let discovery: SharedDiscoveryState = Arc::new(DiscoveryState::new());
        if let Some(ctx) = slot_ctx(&self.repaint_ctx) {
            discovery.set_repaint_ctx(Some(ctx));
        }
        let oscquery = OscQueryService::start(
            ephemeral_port,
            advertised_ip,
            !advertised_is_override,
            Arc::clone(&discovery),
            self.logger.clone(),
        )?;
        let http_port = oscquery.http_port();

        self.refresh_targets();
        self.spawn_relay(
            recv_socket,
            ephemeral_port,
            RelayMode::OscQueryFallback,
            Some(discovery),
            Some(oscquery),
            Some((blocked_listen_port, advertised_ip)),
        )?;

        self.logger.push(i18n::tf(
            "log.relay.fallback_started",
            &[
                ("udp", &ephemeral_port.to_string()),
                ("http", &http_port.to_string()),
                ("ip", &advertised_ip.to_string()),
            ],
        ));
        Ok(ephemeral_port)
    }

    fn spawn_relay(
        &mut self,
        recv_socket: std::net::UdpSocket,
        effective_port: u16,
        mode: RelayMode,
        discovery: Option<SharedDiscoveryState>,
        oscquery: Option<OscQueryService>,
        blocked: Option<(u16, std::net::Ipv4Addr)>,
    ) -> Result<(), String> {
        let send_v4 =
            std::net::UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0))).map_err(|err| {
                let msg = i18n::tf(
                    "log.relay.send_socket_failed",
                    &[("error", &err.to_string())],
                );
                self.logger.push(&msg);
                msg
            })?;

        let send_v6 = std::net::UdpSocket::bind("[::]:0").ok();

        // Tokio's from_std sockets must be non-blocking. Otherwise the
        // first receive can block the runtime thread in the kernel after
        // a packet arrives, preventing both later packets and stop signals.
        for socket in std::iter::once(&recv_socket)
            .chain(std::iter::once(&send_v4))
            .chain(send_v6.iter())
        {
            if let Err(err) = socket.set_nonblocking(true) {
                let msg = i18n::tf("log.relay.sockets_failed", &[("error", &err.to_string())]);
                self.logger.push(&msg);
                return Err(msg);
            }
        }

        let (stop_tx, stop_rx) = oneshot::channel();
        let targets_rx = self.targets_tx.subscribe();
        let is_active = Arc::new(AtomicBool::new(true));
        let active_flag = Arc::clone(&is_active);
        let stats = self.stats.clone();
        let logger = self.logger.clone();
        let repaint_ctx = Arc::clone(&self.repaint_ctx);
        let loop_discovery = discovery.clone();

        // The relay is a single task, so it runs on a current-thread
        // runtime owned by a dedicated thread.
        let handle = std::thread::Builder::new()
            .name("osc-relay".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        logger.push(i18n::tf(
                            "log.relay.runtime_failed",
                            &[("error", &err.to_string())],
                        ));
                        active_flag.store(false, Ordering::SeqCst);
                        return;
                    }
                };
                runtime.block_on(async move {
                    let converted = UdpSocket::from_std(recv_socket)
                        .and_then(|recv| UdpSocket::from_std(send_v4).map(|send| (recv, send)));
                    match converted {
                        Ok((recv_socket, send_v4)) => {
                            let send_v6 =
                                send_v6.and_then(|socket| UdpSocket::from_std(socket).ok());
                            relay_loop(
                                recv_socket,
                                send_v4,
                                send_v6,
                                targets_rx,
                                stop_rx,
                                stats,
                                logger.clone(),
                                repaint_ctx,
                                loop_discovery,
                                blocked,
                            )
                            .await;
                        }
                        Err(err) => {
                            logger.push(i18n::tf(
                                "log.relay.sockets_failed",
                                &[("error", &err.to_string())],
                            ));
                        }
                    }
                    active_flag.store(false, Ordering::SeqCst);
                });
            })
            .map_err(|err| {
                let msg = i18n::tf(
                    "log.relay.thread_spawn_failed",
                    &[("error", &err.to_string())],
                );
                self.logger.push(&msg);
                msg
            })?;

        self.running = Some(RunningRelay {
            listen_port: effective_port,
            mode,
            stop_tx: Some(stop_tx),
            is_active,
            discovery,
            oscquery,
            handle,
        });

        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(mut running) = self.running.take() {
            if let Some(tx) = running.stop_tx.take() {
                let _ = tx.send(());
            }
            match running.mode {
                RelayMode::Fixed => {
                    self.logger.push(i18n::tf(
                        "log.relay.stopped",
                        &[("port", &running.listen_port.to_string())],
                    ));
                }
                RelayMode::OscQueryFallback => {
                    self.logger.push(i18n::tf(
                        "log.relay.stopped_fallback",
                        &[("port", &running.listen_port.to_string())],
                    ));
                }
            }
            // Dropping the service unregisters mDNS (goodbye) and stops HTTP.
            drop(running.oscquery.take());
            // Wait briefly for the worker to actually exit and release
            // the listen socket, so an immediate restart (Retry fixed
            // port) does not bind against the old worker. The worker
            // only ever waits on the stop signal and the socket, so it
            // exits at once; the deadline is a safety net, after which
            // the handle is detached as before.
            let handle = running.handle;
            let deadline = Instant::now() + Duration::from_secs(1);
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                self.logger.push(i18n::t("log.relay.thread_slow_stop"));
            }
        }
    }
}

impl Drop for RelayController {
    fn drop(&mut self) {
        if let Some(mut running) = self.running.take() {
            if let Some(tx) = running.stop_tx.take() {
                let _ = tx.send(());
            }
        }
        // The taken `running` drops at the end of the block above, and
        // that is the rest of the teardown: the OSCQuery service
        // unregisters (mDNS goodbye, HTTP stop) as its field drops. The
        // worker handle is detached on purpose — unlike stop(), Drop
        // must not block on a join; the worker exits on the stop signal
        // just sent, and on process exit the OS closes its sockets.
    }
}

fn is_own_process_name(process_name: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(file_name) = exe.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if process_name.eq_ignore_ascii_case(file_name) {
        return true;
    }
    let without_ext = file_name.strip_suffix(".exe").unwrap_or(file_name);
    process_name.eq_ignore_ascii_case(without_ext)
}

/// Fills in `resolved_ip` for targets named by host name, using std
/// resolution. Literal addresses were already parsed by
/// `RelayTarget::new` and are left alone. Returns one message per
/// failure; the caller decides whether to log them (the resolver
/// thread drops them when its list was already replaced). A target
/// that fails keeps `resolved_ip: None`; the relay loop skips such
/// targets until a later target rebuild resolves them. When both
/// address families come back, IPv4 wins: a name like "localhost"
/// can resolve to ::1 first, which IPv4-only listeners never hear.
fn resolve_target_ips(targets: &mut [RelayTarget]) -> Vec<String> {
    use std::net::ToSocketAddrs;

    let mut errors = Vec::new();
    for target in targets.iter_mut() {
        if target.resolved_ip.is_some() || target.host.is_empty() || target.port == 0 {
            continue;
        }
        match (target.host.as_str(), target.port).to_socket_addrs() {
            Ok(addrs) => {
                let mut first: Option<SocketAddr> = None;
                let mut picked: Option<SocketAddr> = None;
                for addr in addrs {
                    if first.is_none() {
                        first = Some(addr);
                    }
                    if addr.is_ipv4() {
                        picked = Some(addr);
                        break;
                    }
                }
                match picked.or(first) {
                    Some(addr) => target.resolved_ip = Some(addr),
                    None => errors.push(i18n::tf(
                        "log.relay.resolve_none",
                        &[
                            ("name", &target.name),
                            ("host", &target.host),
                            ("port", &target.port.to_string()),
                        ],
                    )),
                }
            }
            Err(err) => {
                errors.push(i18n::tf(
                    "log.relay.resolve_failed",
                    &[
                        ("name", &target.name),
                        ("host", &target.host),
                        ("port", &target.port.to_string()),
                        ("error", &err.to_string()),
                    ],
                ));
            }
        }
    }
    errors
}

/// Builds a minimal OSC 1.0 message: an address pattern and a type
/// tag string for zero arguments, each NUL-terminated and padded to
/// a multiple of 4 bytes.
pub fn osc_message_no_args(address: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(address.len() + 8);
    out.extend_from_slice(address.as_bytes());
    out.push(0);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    // The type tag string for no arguments is just ",".
    out.push(b',');
    out.push(0);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

/// Sends one OSC "/ping" test packet to a destination from an
/// ephemeral port, so it works whether or not the relay is running
/// and never touches the listen port. The host is resolved with the
/// same std path as target building. UDP is fire-and-forget: the log
/// says the packet was sent, never that it arrived.
pub fn send_test_packet(name: &str, host: &str, port: u16, logger: &Logger) {
    if host.trim().is_empty() || port == 0 {
        logger.push(i18n::tf("log.relay.test_not_sent", &[("name", name)]));
        return;
    }
    let mut targets = [RelayTarget::new(
        name.to_string(),
        host.to_string(),
        port,
        true,
    )];
    // A resolve failure is reported here directly: this is a one-shot
    // user action, so the concrete error is the result.
    for error in resolve_target_ips(&mut targets) {
        logger.push(error);
    }
    let Some(addr) = targets[0].resolved_ip else {
        return;
    };
    let bind: SocketAddr = if addr.is_ipv6() {
        "[::]:0".parse().expect("static v6 bind address")
    } else {
        "0.0.0.0:0".parse().expect("static v4 bind address")
    };
    let packet = osc_message_no_args("/ping");
    match std::net::UdpSocket::bind(bind) {
        Ok(socket) => match socket.send_to(&packet, addr) {
            Ok(_) => logger.push(i18n::tf(
                "log.relay.test_sent",
                &[("name", name), ("addr", &addr.to_string())],
            )),
            Err(err) => logger.push(i18n::tf(
                "log.relay.test_failed",
                &[
                    ("name", name),
                    ("addr", &addr.to_string()),
                    ("error", &err.to_string()),
                ],
            )),
        },
        Err(err) => logger.push(i18n::tf(
            "log.relay.test_socket_failed",
            &[("name", name), ("error", &err.to_string())],
        )),
    }
}

pub(crate) fn is_local_host(host: &str, local_ip: std::net::Ipv4Addr) -> bool {
    let trimmed = host.trim().trim_matches(|c| c == '[' || c == ']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match trimmed.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified() || ip == IpAddr::V4(local_ip),
        Err(_) => false,
    }
}

/// True (at most once per `interval` per destination) when an error
/// for this destination may be logged again. `last` holds the time of
/// the last logged error for one destination, in a list parallel to
/// the cached targets.
fn err_log_due(last: &mut Option<Instant>, now: Instant, interval: Duration) -> bool {
    match *last {
        Some(last_time) if now.duration_since(last_time) < interval => false,
        _ => {
            *last = Some(now);
            true
        }
    }
}

/// The per-target send decisions that do not depend on the
/// packet, computed once when the target list changes instead of
/// on every packet: whether the target passes the basic checks
/// (enabled, a port, a host), and whether the fallback
/// blocked-port rule skips it — that one parses the host string,
/// which is the expensive part to repeat per packet.
fn send_decisions(
    targets: &[RelayTarget],
    blocked: Option<(u16, std::net::Ipv4Addr)>,
) -> Vec<(bool, bool)> {
    targets
        .iter()
        .map(|target| {
            let basic = target.enabled && target.port != 0 && !target.host.is_empty();
            let blocked_skip = basic
                && match blocked {
                    Some((blocked_port, local_ip)) => {
                        target.port == blocked_port && is_local_host(&target.host, local_ip)
                    }
                    None => false,
                };
            (basic, blocked_skip)
        })
        .collect()
}

/// How often the relay asks for a repaint while packets are
/// arriving, so the received count stays current. Once per second
/// is enough for a counter display.
const TRAFFIC_REPAINT_INTERVAL: Duration = Duration::from_secs(1);

#[allow(clippy::too_many_arguments)]
async fn relay_loop(
    recv_socket: UdpSocket,
    send_v4: UdpSocket,
    send_v6: Option<UdpSocket>,
    mut targets_rx: watch::Receiver<Vec<RelayTarget>>,
    mut stop_rx: oneshot::Receiver<()>,
    stats: RelayStats,
    logger: Logger,
    repaint_ctx: RepaintCtxSlot,
    discovery: Option<SharedDiscoveryState>,
    blocked: Option<(u16, std::net::Ipv4Addr)>,
) {
    let mut buf = vec![0u8; 65_535];
    let mut cached_targets = targets_rx.borrow_and_update().clone();
    let mut decisions = send_decisions(&cached_targets, blocked);
    let mut last_repaint = Instant::now() - TRAFFIC_REPAINT_INTERVAL;
    // Send/resolve error log throttle, per destination, by index
    // into the cached targets.
    let mut last_err_log: Vec<Option<Instant>> = vec![None; cached_targets.len()];
    let mut warned_blocked: HashSet<String> = HashSet::new();
    let mut receiving_marked = false;

    loop {
        tokio::select! {
            _ = &mut stop_rx => {
                break;
            }
            recv_res = recv_socket.recv_from(&mut buf) => {
                match recv_res {
                    Ok((len, _src)) => {
                        stats.rx_packets.fetch_add(1, Ordering::Relaxed);
                        if !receiving_marked {
                            receiving_marked = true;
                            if let Some(ref state) = discovery {
                                state.set_receiving();
                            }
                        }
                        if targets_rx.has_changed().unwrap_or(false) {
                            cached_targets = targets_rx.borrow_and_update().clone();
                            decisions = send_decisions(&cached_targets, blocked);
                            last_err_log = vec![None; cached_targets.len()];
                        }

                        let packet = &buf[..len];
                        for (index, (target, &(basic, blocked_skip))) in
                            cached_targets.iter().zip(decisions.iter()).enumerate()
                        {
                            if !basic {
                                continue;
                            }

                            if blocked_skip {
                                if !warned_blocked.contains(target.name.as_str()) {
                                    warned_blocked.insert(target.name.clone());
                                    logger.push(i18n::tf(
                                        "log.relay.skip_blocked",
                                        &[
                                            ("name", &target.name),
                                            ("host", &target.host),
                                            ("port", &target.port.to_string()),
                                        ],
                                    ));
                                }
                                continue;
                            }

                            // Host names are resolved by the controller
                            // when targets are built, never on the packet
                            // path. A target with no cached address yet
                            // (resolution pending or failed) is skipped.
                            if target.resolved_ip.is_none() {
                                continue;
                            }

                            let send_res = match target.resolved_ip {
                                Some(SocketAddr::V4(addr)) => send_v4.send_to(packet, addr).await,
                                Some(SocketAddr::V6(addr)) => {
                                    if let Some(ref s6) = send_v6 {
                                        s6.send_to(packet, addr).await
                                    } else {
                                        Err(std::io::Error::new(
                                            ErrorKind::AddrNotAvailable,
                                            "IPv6 socket is unavailable",
                                        ))
                                    }
                                }
                                None => continue,
                            };

                            match send_res {
                                Ok(_) => {
                                    stats.tx_packets.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(err) => {
                                    // The cached address is kept: dropping
                                    // it here would need a re-resolution,
                                    // which only happens when the controller
                                    // rebuilds targets (config change or
                                    // relay start).
                                    if err_log_due(
                                        &mut last_err_log[index],
                                        Instant::now(),
                                        Duration::from_secs(5),
                                    ) {
                                        logger.push(i18n::tf(
                                            "log.relay.send_failed",
                                            &[
                                                ("name", &target.name),
                                                ("host", &target.host),
                                                ("port", &target.port.to_string()),
                                                ("error", &err.to_string()),
                                            ],
                                        ));
                                    }
                                }
                            }
                        }

                        // The slot is read only when a repaint
                        // is due (at most once a second): it holds
                        // the current window's context, or none
                        // while backgrounded, in which case the
                        // counters simply wait for the next window.
                        if last_repaint.elapsed() >= TRAFFIC_REPAINT_INTERVAL {
                            last_repaint = Instant::now();
                            if let Some(ctx) = slot_ctx(&repaint_ctx) {
                                ctx.request_repaint();
                            }
                        }
                    }
                    Err(err) => {
                        // Ignore WSAECONNRESET on Windows when a target port has no listener.
                        if matches!(
                            err.kind(),
                            ErrorKind::ConnectionReset
                                | ErrorKind::ConnectionAborted
                                | ErrorKind::Interrupted
                                | ErrorKind::WouldBlock
                        ) {
                            continue;
                        }
                        logger.push(i18n::tf(
                            "log.relay.udp_recv_error",
                            &[("error", &err.to_string())],
                        ));
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_the_repaint_ctx_empties_the_shared_slot() {
        // The background transition clears the context so the
        // dead window's context is freed: the worker thread reads
        // this same slot, so the clear must reach it — a clone
        // handed out at relay start would keep the context (and
        // its font atlas) alive for the relay's whole run.
        let mut controller = RelayController::new(Logger::new(), Some(egui::Context::default()));
        assert!(slot_ctx(&controller.repaint_ctx).is_some());

        controller.set_repaint_ctx(None);
        assert!(slot_ctx(&controller.repaint_ctx).is_none());

        controller.set_repaint_ctx(Some(egui::Context::default()));
        assert!(slot_ctx(&controller.repaint_ctx).is_some());
    }

    #[test]
    fn targets_updated_before_relay_starts_are_available_to_later_subscribers() {
        let controller = RelayController::new(Logger::new(), None);
        let targets = vec![RelayTarget::new(
            "sink".to_string(),
            "127.0.0.1".to_string(),
            9002,
            true,
        )];

        controller.update_targets(targets.clone());

        assert_eq!(controller.targets_tx.borrow().clone(), targets);
        let receiver = controller.targets_tx.subscribe();
        assert_eq!(receiver.borrow().clone(), targets);
    }

    #[test]
    fn rapid_target_updates_resolve_the_newest_list() {
        let controller = RelayController::new(Logger::new(), None);
        // A burst of edits, as when a host name is typed: each call
        // queues a resolution, and the resident worker must end up
        // applying the newest list, resolved.
        for port in [9000, 9001, 9002] {
            controller.update_targets(vec![RelayTarget::new(
                "host".to_string(),
                "localhost".to_string(),
                port,
                true,
            )]);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            {
                let current = controller.targets_tx.borrow();
                if current.len() == 1 && current[0].port == 9002 && current[0].resolved_ip.is_some()
                {
                    return;
                }
            }
            assert!(
                Instant::now() < deadline,
                "the newest target list was not resolved in time"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn relay_forwards_repeated_packets_and_stops_cleanly_after_receiving() {
        let sink = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind UDP sink");
        sink.set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set sink timeout");
        let sink_port = sink.local_addr().expect("read sink address").port();

        let port_probe = std::net::UdpSocket::bind("127.0.0.1:0").expect("probe relay port");
        let listen_port = port_probe.local_addr().expect("read probe address").port();
        drop(port_probe);

        let mut relay = RelayController::new(Logger::new(), None);
        relay.update_targets(vec![RelayTarget::new(
            "sink".to_string(),
            "127.0.0.1".to_string(),
            sink_port,
            true,
        )]);
        assert!(matches!(relay.start(listen_port), StartOutcome::Started));

        let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind packet sender");
        let destination = SocketAddr::from(([127, 0, 0, 1], listen_port));
        let payloads: [&[u8]; 3] = [b"first packet", b"second packet", b"third packet"];
        for payload in payloads {
            sender.send_to(payload, destination).expect("send to relay");
            let mut received = [0_u8; 64];
            let (len, _) = sink
                .recv_from(&mut received)
                .expect("receive forwarded packet");
            assert_eq!(&received[..len], payload);
        }

        relay.stop();
        assert!(
            std::net::UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], listen_port))).is_ok(),
            "relay must release its UDP port after stopping"
        );
    }

    #[test]
    fn resolve_fills_localhost_and_keeps_literals() {
        let mut targets = vec![
            RelayTarget::new("host".to_string(), "localhost".to_string(), 9000, true),
            RelayTarget::new("literal".to_string(), "192.0.2.1".to_string(), 9000, true),
        ];
        assert!(targets[0].resolved_ip.is_none());
        let errors = resolve_target_ips(&mut targets);
        assert!(errors.is_empty(), "errors: {errors:?}");
        let addr = targets[0].resolved_ip.expect("localhost must resolve");
        assert!(addr.ip().is_loopback());
        // IPv4 is preferred when both families are returned.
        assert!(addr.is_ipv4());
        assert_eq!(addr.port(), 9000);
        assert_eq!(
            targets[1].resolved_ip,
            Some(SocketAddr::from(([192, 0, 2, 1], 9000)))
        );
    }

    #[test]
    fn resolve_failure_keeps_none() {
        // A label over 63 characters is not a valid DNS name (RFC
        // 1035), so resolution fails locally on any resolver —
        // including wildcard resolvers that answer every well-formed
        // name.
        let bad_host = format!("{}.example.com", "a".repeat(64));
        let mut targets = vec![RelayTarget::new("bad".to_string(), bad_host, 9000, true)];
        let errors = resolve_target_ips(&mut targets);
        assert!(targets[0].resolved_ip.is_none());
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn osc_message_pads_address_and_type_tags() {
        // "/ping" is 5 bytes: +NUL, padded to 8. Type tags "," + NUL,
        // padded to 4.
        assert_eq!(osc_message_no_args("/ping"), b"/ping\0\0\0,\0\0\0".to_vec());
        // "/a" is 2 bytes: +NUL, padded to 4.
        assert_eq!(osc_message_no_args("/a"), b"/a\0\0,\0\0\0".to_vec());
        // An address already a multiple of 4 still gets its NUL and a
        // full 4 bytes of padding.
        let msg = osc_message_no_args("/avatar/change");
        assert_eq!(msg.len(), 20);
        assert_eq!(&msg[..14], b"/avatar/change");
        assert_eq!(&msg[14..16], b"\0\0");
        assert_eq!(&msg[16..], b",\0\0\0");
    }

    #[test]
    fn err_log_due_throttles_per_destination() {
        let interval = Duration::from_secs(5);
        let start = Instant::now();
        let mut last = None;
        assert!(err_log_due(&mut last, start, interval));
        assert!(!err_log_due(
            &mut last,
            start + Duration::from_secs(4),
            interval
        ));
        // A suppressed attempt does not move the window.
        assert!(err_log_due(
            &mut last,
            start + Duration::from_secs(5),
            interval
        ));
        assert!(!err_log_due(
            &mut last,
            start + Duration::from_secs(9),
            interval
        ));
        // A destination that has not logged yet is due at once.
        let mut other = None;
        assert!(err_log_due(&mut other, start, interval));
    }

    #[test]
    fn local_host_detection() {
        let lan = std::net::Ipv4Addr::new(192, 168, 1, 10);
        assert!(is_local_host("127.0.0.1", lan));
        assert!(is_local_host("localhost", lan));
        assert!(is_local_host("LOCALHOST", lan));
        assert!(is_local_host("0.0.0.0", lan));
        assert!(is_local_host("::1", lan));
        assert!(is_local_host("192.168.1.10", lan));
        assert!(!is_local_host("192.168.1.20", lan));
        assert!(!is_local_host("example.com", lan));
    }
}
