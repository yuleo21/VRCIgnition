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

struct RunningRelay {
    listen_port: u16,
    stop_tx: Option<oneshot::Sender<()>>,
    is_active: Arc<AtomicBool>,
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

    pub fn start(&mut self, listen_port: u16) -> Result<(), String> {
        if self.is_running() {
            return Ok(());
        }
        if listen_port == 0 {
            let msg = "Listen port must be between 1 and 65535".to_string();
            self.logger.push(&msg);
            return Err(msg);
        }

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], listen_port));
        let recv_socket = self
            .runtime
            .block_on(UdpSocket::bind(bind_addr))
            .map_err(|err| {
                let msg = if err.kind() == ErrorKind::AddrInUse {
                    format!(
                        "Listen port {listen_port} is already in use (check other apps): {err}"
                    )
                } else {
                    format!("Failed to bind listen port {listen_port}: {err}")
                };
                self.logger.push(&msg);
                msg
            })?;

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
            )
            .await;
            active_flag.store(false, Ordering::SeqCst);
        });

        self.running = Some(RunningRelay {
            listen_port,
            stop_tx: Some(stop_tx),
            is_active,
            _handle: handle,
        });

        self.logger
            .push(format!("Relay started (UDP port {listen_port})"));
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(mut running) = self.running.take() {
            if let Some(tx) = running.stop_tx.take() {
                let _ = tx.send(());
            }
            self.logger
                .push(format!("Relay stopped (port {})", running.listen_port));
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
) {
    let mut buf = vec![0u8; 65_535];
    let mut cached_targets = targets_rx.borrow_and_update().clone();
    let mut last_repaint = Instant::now() - Duration::from_secs(1);
    let mut last_send_err_log = Instant::now() - Duration::from_secs(10);

    loop {
        tokio::select! {
            _ = &mut stop_rx => {
                break;
            }
            recv_res = recv_socket.recv_from(&mut buf) => {
                match recv_res {
                    Ok((len, _src)) => {
                        stats.rx_packets.fetch_add(1, Ordering::Relaxed);
                        if targets_rx.has_changed().unwrap_or(false) {
                            cached_targets = targets_rx.borrow_and_update().clone();
                        }

                        let packet = &buf[..len];
                        for target in &cached_targets {
                            if !target.enabled || target.port == 0 || target.host.is_empty() {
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
