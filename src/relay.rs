use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::net::UdpSocket;
use tokio::runtime::Runtime;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::logger::Logger;
use crate::oscquery::{
    advertised_ipv4, DiscoveryStage, DiscoveryState, OscQueryService, SharedDiscoveryState,
};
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

struct RunningRelay {
    listen_port: u16,
    mode: RelayMode,
    stop_tx: Option<oneshot::Sender<()>>,
    is_active: Arc<AtomicBool>,
    discovery: Option<SharedDiscoveryState>,
    oscquery: Option<OscQueryService>,
    _handle: JoinHandle<()>,
}

pub struct RelayController {
    runtime: Runtime,
    targets_tx: watch::Sender<Vec<RelayTarget>>,
    stats: RelayStats,
    logger: Logger,
    repaint_ctx: Option<egui::Context>,
    running: Option<RunningRelay>,
}

impl RelayController {
    pub fn new(logger: Logger, repaint_ctx: Option<egui::Context>) -> Self {
        let runtime = Runtime::new().expect("Failed to initialize tokio runtime");
        let (targets_tx, _) = watch::channel(Vec::new());
        Self {
            runtime,
            targets_tx,
            stats: RelayStats::default(),
            logger,
            repaint_ctx,
            running: None,
        }
    }

    pub fn stats(&self) -> &RelayStats {
        &self.stats
    }

    pub fn update_targets(&self, targets: Vec<RelayTarget>) {
        let _ = self.targets_tx.send(targets);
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
            let msg = "Listen port must be between 1 and 65535".to_string();
            self.logger.push(&msg);
            return StartOutcome::Failed;
        }

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], listen_port));
        let recv_socket = match self.runtime.block_on(UdpSocket::bind(bind_addr)) {
            Ok(socket) => socket,
            Err(err) => {
                if err.kind() == ErrorKind::AddrInUse {
                    let owner = udp_port_owner(listen_port);
                    let owner_is_self = owner
                        .as_ref()
                        .map(|o| is_own_process_name(&o.process_name))
                        .unwrap_or(false);
                    let msg = match &owner {
                        Some(owner) => format!(
                            "Listen port {listen_port} is already in use by {} (PID {}): {err}",
                            owner.process_name, owner.pid
                        ),
                        None => format!(
                            "Listen port {listen_port} is already in use (no owning process found; possibly a Windows excluded port range): {err}"
                        ),
                    };
                    self.logger.push(&msg);
                    return StartOutcome::PortInUse(PortConflict {
                        port: listen_port,
                        owner,
                        owner_is_self,
                    });
                }
                let msg = format!("Failed to bind listen port {listen_port}: {err}");
                self.logger.push(&msg);
                return StartOutcome::Failed;
            }
        };

        match self.spawn_relay(recv_socket, listen_port, RelayMode::Fixed, None, None, None) {
            Ok(()) => {
                self.logger
                    .push(format!("Relay started (UDP port {listen_port})"));
                StartOutcome::Started
            }
            Err(_) => StartOutcome::Failed,
        }
    }

    pub fn start_fallback(&mut self, blocked_listen_port: u16) -> Result<u16, String> {
        if self.is_running() {
            return Err("Relay is already running".to_string());
        }

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], 0));
        let recv_socket = self
            .runtime
            .block_on(UdpSocket::bind(bind_addr))
            .map_err(|err| format!("Failed to bind fallback UDP port: {err}"))?;
        let ephemeral_port = recv_socket
            .local_addr()
            .map_err(|err| format!("Failed to read fallback UDP port: {err}"))?
            .port();

        let discovery: SharedDiscoveryState = Arc::new(DiscoveryState::new());
        let oscquery = OscQueryService::start(ephemeral_port, Arc::clone(&discovery))?;
        let http_port = oscquery.http_port();
        let advertised_ip = advertised_ipv4();

        self.spawn_relay(
            recv_socket,
            ephemeral_port,
            RelayMode::OscQueryFallback,
            Some(discovery),
            Some(oscquery),
            Some((blocked_listen_port, advertised_ip)),
        )?;

        self.logger.push(format!(
            "Relay started (OSCQuery fallback, UDP port {ephemeral_port}, HTTP port {})",
            http_port
        ));
        Ok(ephemeral_port)
    }

    fn spawn_relay(
        &mut self,
        recv_socket: UdpSocket,
        effective_port: u16,
        mode: RelayMode,
        discovery: Option<SharedDiscoveryState>,
        oscquery: Option<OscQueryService>,
        blocked: Option<(u16, std::net::Ipv4Addr)>,
    ) -> Result<(), String> {
        let send_v4 = self
            .runtime
            .block_on(UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0))))
            .map_err(|err| {
                let msg = format!("Failed to initialize send socket: {err}");
                self.logger.push(&msg);
                msg
            })?;

        let send_v6 = self
            .runtime
            .block_on(UdpSocket::bind("[::]:0"))
            .ok();

        let (stop_tx, stop_rx) = oneshot::channel();
        let targets_rx = self.targets_tx.subscribe();
        let is_active = Arc::new(AtomicBool::new(true));
        let active_flag = Arc::clone(&is_active);
        let stats = self.stats.clone();
        let logger = self.logger.clone();
        let repaint_ctx = self.repaint_ctx.clone();
        let loop_discovery = discovery.clone();

        let handle = self.runtime.spawn(async move {
            relay_loop(
                recv_socket,
                send_v4,
                send_v6,
                targets_rx,
                stop_rx,
                stats,
                logger,
                repaint_ctx,
                loop_discovery,
                blocked,
            )
            .await;
            active_flag.store(false, Ordering::SeqCst);
        });

        self.running = Some(RunningRelay {
            listen_port: effective_port,
            mode,
            stop_tx: Some(stop_tx),
            is_active,
            discovery,
            oscquery,
            _handle: handle,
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
                    self.logger
                        .push(format!("Relay stopped (port {})", running.listen_port));
                }
                RelayMode::OscQueryFallback => {
                    self.logger.push(format!(
                        "Relay stopped (OSCQuery fallback, UDP port {})",
                        running.listen_port
                    ));
                }
            }
            // Dropping the service unregisters mDNS (goodbye) and stops HTTP.
            drop(running.oscquery.take());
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

#[cfg(test)]
mod tests {
    use super::*;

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

fn is_local_host(host: &str, local_ip: std::net::Ipv4Addr) -> bool {
    let trimmed = host.trim().trim_matches(|c| c == '[' || c == ']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match trimmed.parse::<IpAddr>() {
        Ok(ip) => {
            ip.is_loopback() || ip.is_unspecified() || ip == IpAddr::V4(local_ip)
        }
        Err(_) => false,
    }
}

#[allow(clippy::too_many_arguments)]
async fn relay_loop(
    recv_socket: UdpSocket,
    send_v4: UdpSocket,
    send_v6: Option<UdpSocket>,
    mut targets_rx: watch::Receiver<Vec<RelayTarget>>,
    mut stop_rx: oneshot::Receiver<()>,
    stats: RelayStats,
    logger: Logger,
    repaint_ctx: Option<egui::Context>,
    discovery: Option<SharedDiscoveryState>,
    blocked: Option<(u16, std::net::Ipv4Addr)>,
) {
    let mut buf = vec![0u8; 65_535];
    let mut cached_targets = targets_rx.borrow_and_update().clone();
    let mut last_repaint = Instant::now() - Duration::from_secs(1);
    let mut last_send_err_log = Instant::now() - Duration::from_secs(10);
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
                        }

                        let packet = &buf[..len];
                        for target in &cached_targets {
                            if !target.enabled || target.port == 0 || target.host.is_empty() {
                                continue;
                            }

                            if let Some((blocked_port, local_ip)) = blocked {
                                if target.port == blocked_port
                                    && is_local_host(&target.host, local_ip)
                                {
                                    if warned_blocked.insert(target.name.clone()) {
                                        logger.push(format!(
                                            "Skipping destination {} ({}:{}) in OSCQuery fallback mode: it points at the listen port and would receive every packet twice",
                                            target.name, target.host, target.port
                                        ));
                                    }
                                    continue;
                                }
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
                                None => {
                                    send_v4
                                        .send_to(packet, (target.host.as_str(), target.port))
                                        .await
                                }
                            };

                            match send_res {
                                Ok(_) => {
                                    stats.tx_packets.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(err) => {
                                    if last_send_err_log.elapsed() >= Duration::from_secs(5) {
                                        last_send_err_log = Instant::now();
                                        logger.push(format!(
                                            "[{}] Send failed ({}:{}): {err}",
                                            target.name, target.host, target.port
                                        ));
                                    }
                                }
                            }
                        }

                        if let Some(ref ctx) = repaint_ctx {
                            if last_repaint.elapsed() >= Duration::from_millis(100) {
                                last_repaint = Instant::now();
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
                        logger.push(format!("UDP receive error: {err}"));
                        break;
                    }
                }
            }
        }
    }
}
