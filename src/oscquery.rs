use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceInfo};

use crate::logger::Logger;

const APP_NAME: &str = crate::PRODUCT_NAME;
const MAX_REQUEST_BYTES: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryStage {
    WaitingForQuery,
    TreeFetched,
    Receiving,
}

impl fmt::Display for DiscoveryStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WaitingForQuery => write!(f, "{}", crate::i18n::t("stage.waiting")),
            Self::TreeFetched => write!(f, "{}", crate::i18n::t("stage.fetched")),
            Self::Receiving => write!(f, "{}", crate::i18n::t("stage.receiving")),
        }
    }
}

pub struct DiscoveryState {
    stage: Mutex<DiscoveryStage>,
    repaint_ctx: Mutex<Option<eframe::egui::Context>>,
}

impl DiscoveryState {
    pub fn new() -> Self {
        Self {
            stage: Mutex::new(DiscoveryStage::WaitingForQuery),
            repaint_ctx: Mutex::new(None),
        }
    }

    /// Gives stage changes a way to wake the UI, so the app does not
    /// need to poll the stage on a timer. None clears the target
    /// (background mode: the window is gone, and a retained context
    /// would keep its allocations alive).
    pub fn set_repaint_ctx(&self, ctx: Option<eframe::egui::Context>) {
        if let Ok(mut guard) = self.repaint_ctx.lock() {
            *guard = ctx;
        }
    }

    fn request_repaint(&self) {
        if let Ok(guard) = self.repaint_ctx.lock() {
            if let Some(ctx) = &*guard {
                ctx.request_repaint();
            }
        }
    }

    pub fn stage(&self) -> DiscoveryStage {
        self.stage
            .lock()
            .map(|guard| *guard)
            .unwrap_or(DiscoveryStage::WaitingForQuery)
    }

    pub fn set_tree_fetched(&self) {
        let changed = if let Ok(mut guard) = self.stage.lock() {
            if *guard == DiscoveryStage::WaitingForQuery {
                *guard = DiscoveryStage::TreeFetched;
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            self.request_repaint();
        }
    }

    pub fn set_receiving(&self) {
        let changed = if let Ok(mut guard) = self.stage.lock() {
            if *guard != DiscoveryStage::Receiving {
                *guard = DiscoveryStage::Receiving;
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            self.request_repaint();
        }
    }
}

pub type SharedDiscoveryState = Arc<DiscoveryState>;

pub struct OscQueryService {
    daemon: Option<ServiceDaemon>,
    fullnames: Vec<String>,
    http: Option<HttpServer>,
    http_port: u16,
}

struct HttpServer {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl HttpServer {
    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The server thread blocks in accept; a throwaway connection to
        // itself wakes it so it can see the stop flag.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl OscQueryService {
    pub fn http_port(&self) -> u16 {
        self.http_port
    }
}

pub fn advertised_ipv4() -> Ipv4Addr {
    let socket = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return Ipv4Addr::LOCALHOST,
    };
    if socket.connect("8.8.8.8:80").is_err() {
        return Ipv4Addr::LOCALHOST;
    }
    match socket.local_addr() {
        Ok(addr) => match addr.ip() {
            IpAddr::V4(ip) if !ip.is_unspecified() => ip,
            _ => Ipv4Addr::LOCALHOST,
        },
        Err(_) => Ipv4Addr::LOCALHOST,
    }
}

/// What the fallback should advertise, decided from the user's
/// override text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvertisedAddress {
    /// Blank override: use the automatically detected address.
    Automatic,
    /// The override parsed as an IPv4 address.
    Override(Ipv4Addr),
    /// Non-blank text that is not an IPv4 address. Carries the
    /// trimmed text so the caller can name it in an error log.
    Invalid(String),
}

pub fn advertised_address_choice(text: &str) -> AdvertisedAddress {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return AdvertisedAddress::Automatic;
    }
    match trimmed.parse::<Ipv4Addr>() {
        Ok(ip) => AdvertisedAddress::Override(ip),
        Err(_) => AdvertisedAddress::Invalid(trimmed.to_string()),
    }
}

/// The outcome of applying the override text: the address the
/// fallback advertises (the override when it parses, otherwise the
/// automatically detected one), whether that address came from the
/// override, and the offending text when the override was invalid so
/// the caller can log the error. The user's text is never rewritten.
pub struct AdvertisedResolution {
    pub ip: Ipv4Addr,
    pub is_override: bool,
    pub invalid: Option<String>,
}

pub fn resolve_advertised(text: &str) -> AdvertisedResolution {
    match advertised_address_choice(text) {
        AdvertisedAddress::Automatic => AdvertisedResolution {
            ip: advertised_ipv4(),
            is_override: false,
            invalid: None,
        },
        AdvertisedAddress::Override(ip) => AdvertisedResolution {
            ip,
            is_override: true,
            invalid: None,
        },
        AdvertisedAddress::Invalid(text) => AdvertisedResolution {
            ip: advertised_ipv4(),
            is_override: false,
            invalid: Some(text),
        },
    }
}

fn host_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "pc".to_string());
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-');
    if cleaned.is_empty() {
        "vrc-ignition".to_string()
    } else {
        cleaned.to_string()
    }
}

fn instance_name() -> &'static str {
    // Exactly APP_NAME, so the name in VRChat's discovery notification
    // reads cleanly. The single-instance guard prevents a second copy of
    // this app; a conflict rename by the mDNS layer is acceptable.
    APP_NAME
}

fn host_info_json_named(name: &str, udp_port: u16, ip: Ipv4Addr) -> serde_json::Value {
    serde_json::json!({
        "NAME": name,
        "OSC_IP": ip.to_string(),
        "OSC_PORT": udp_port,
        "OSC_TRANSPORT": "UDP",
        "EXTENSIONS": {
            "ACCESS": true,
            "VALUE": true,
            "RANGE": true,
            "TYPE": true,
            "DESCRIPTION": true
        }
    })
}

fn avatar_node_json() -> serde_json::Value {
    serde_json::json!({
        "DESCRIPTION": "Avatar parameters",
        "FULL_PATH": "/avatar",
        "ACCESS": 3,
        "CONTENTS": {
            "parameters": {
                "DESCRIPTION": "Avatar parameters",
                "FULL_PATH": "/avatar/parameters",
                "ACCESS": 3
            },
            "change": {
                "DESCRIPTION": "Avatar change",
                "FULL_PATH": "/avatar/change",
                "ACCESS": 3,
                "TYPE": "s"
            }
        }
    })
}

fn full_tree_json_named(name: &str) -> serde_json::Value {
    serde_json::json!({
        "DESCRIPTION": name,
        "FULL_PATH": "/",
        "ACCESS": 0,
        "CONTENTS": {
            "avatar": avatar_node_json()
        }
    })
}

fn start_http_server(
    udp_port: u16,
    ip: Ipv4Addr,
    state: SharedDiscoveryState,
    logger: Logger,
    name: &str,
) -> Result<HttpServer, String> {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|err| {
        crate::i18n::tf(
            "log.oscquery.http_start_failed",
            &[("error", &err.to_string())],
        )
    })?;
    let http_port = listener
        .local_addr()
        .map_err(|err| {
            crate::i18n::tf(
                "log.oscquery.http_port_failed",
                &[("error", &err.to_string())],
            )
        })?
        .port();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let name = name.to_string();
    let handle = thread::Builder::new()
        .name("oscquery-http".to_string())
        .spawn(move || {
            http_loop(listener, stop_flag, state, udp_port, ip, logger, &name);
        })
        .map_err(|err| {
            crate::i18n::tf(
                "log.oscquery.http_spawn_failed",
                &[("error", &err.to_string())],
            )
        })?;

    Ok(HttpServer {
        port: http_port,
        stop,
        handle: Some(handle),
    })
}

impl OscQueryService {
    pub fn start(
        udp_port: u16,
        ip: Ipv4Addr,
        addr_auto: bool,
        state: SharedDiscoveryState,
        logger: Logger,
    ) -> Result<Self, String> {
        // HTTP server for the OSCQuery tree.
        let mut http = start_http_server(udp_port, ip, state, logger, APP_NAME)?;
        let http_port = http.port;

        // mDNS advertisement for both services, with one shared instance name.
        let daemon = match ServiceDaemon::new() {
            Ok(d) => d,
            Err(err) => {
                http.stop_and_join();
                return Err(crate::i18n::tf(
                    "log.oscquery.mdns_daemon_failed",
                    &[("error", &err.to_string())],
                ));
            }
        };

        let instance = instance_name();
        let host = format!("{}.local.", host_name());
        let ip_str = ip.to_string();

        let mut fullnames: Vec<String> = Vec::new();
        let services = [
            ("_osc._udp.local.", udp_port),
            ("_oscjson._tcp.local.", http_port),
        ];
        for (ty_domain, port) in services {
            // mdns-sd uses a 120s TTL for host (SRV/A) records by default.
            // Its public API in 0.11 has no TTL setter; goodbye on unregister
            // still sends TTL=0 for every record.
            // With addr_auto the daemon adds every interface address
            // to the host records on top of `ip`. That is what the
            // automatic mode wants, but an explicit override must be
            // the only advertised address, so it turns addr_auto off.
            let info =
                match ServiceInfo::new(ty_domain, instance, &host, ip_str.as_str(), port, None) {
                    Ok(info) if addr_auto => info.enable_addr_auto(),
                    Ok(info) => info,
                    Err(err) => {
                        for name in &fullnames {
                            let _ = daemon.unregister(name);
                        }
                        let _ = daemon.shutdown();
                        http.stop_and_join();
                        return Err(crate::i18n::tf(
                            "log.oscquery.mdns_build_failed",
                            &[("error", &err.to_string())],
                        ));
                    }
                };
            let fullname = info.get_fullname().to_string();
            if let Err(err) = daemon.register(info) {
                for name in &fullnames {
                    let _ = daemon.unregister(name);
                }
                let _ = daemon.shutdown();
                http.stop_and_join();
                return Err(crate::i18n::tf(
                    "log.oscquery.mdns_register_failed",
                    &[("error", &err.to_string())],
                ));
            }
            fullnames.push(fullname);
        }

        Ok(Self {
            daemon: Some(daemon),
            fullnames,
            http: Some(http),
            http_port,
        })
    }
}

impl Drop for OscQueryService {
    fn drop(&mut self) {
        if let Some(mut http) = self.http.take() {
            http.stop_and_join();
        }
        if let Some(daemon) = self.daemon.take() {
            for name in &self.fullnames {
                let _ = daemon.unregister(name);
            }
            let _ = daemon.shutdown();
        }
    }
}

/// The three JSON response bodies, rendered once when the HTTP
/// server starts: the instance name, UDP port, and advertised IP are
/// fixed for the server's lifetime, so a request never rebuilds the
/// serde trees.
struct ResponseBodies {
    host_info: String,
    full_tree: String,
    avatar: String,
}

fn http_loop(
    listener: TcpListener,
    stop_flag: Arc<AtomicBool>,
    state: SharedDiscoveryState,
    udp_port: u16,
    ip: Ipv4Addr,
    logger: Logger,
    name: &str,
) {
    let bodies = ResponseBodies {
        host_info: host_info_json_named(name, udp_port, ip).to_string(),
        full_tree: full_tree_json_named(name).to_string(),
        avatar: avatar_node_json().to_string(),
    };
    let mut last_err_log: Option<Instant> = None;
    while !stop_flag.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                // A connection that arrives after the stop flag is set is
                // the wake-up connection from stop_and_join.
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                handle_http_connection(stream, &state, &bodies);
            }
            Err(err) => {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                if last_err_log.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
                    last_err_log = Some(Instant::now());
                    logger.push(crate::i18n::tf(
                        "log.oscquery.http_accept",
                        &[("error", &err.to_string())],
                    ));
                }
                // Avoid a tight loop if the error persists.
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn handle_http_connection(
    mut stream: std::net::TcpStream,
    state: &SharedDiscoveryState,
    bodies: &ResponseBodies,
) {
    // One overall deadline per connection: the per-read timeout alone
    // lets a sender that dribbles a byte at a time hold the (serial)
    // server — and the stop join behind it — for minutes.
    const CONNECTION_DEADLINE: Duration = Duration::from_secs(5);
    let started = Instant::now();
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    while buf.len() < MAX_REQUEST_BYTES && !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let remaining = CONNECTION_DEADLINE.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return;
        }
        let _ = stream.set_read_timeout(Some(remaining.min(Duration::from_secs(2))));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return,
        }
    }

    let request = String::from_utf8_lossy(&buf);
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/").to_string();
    if method != "GET" {
        write_response(&mut stream, 405, "Method Not Allowed", "{}");
        return;
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target.as_str(), ""),
    };

    let (status, reason, body): (u16, &str, &str) = if path == "/" && query.contains("HOST_INFO") {
        (200, "OK", &bodies.host_info)
    } else if path == "/" {
        (200, "OK", &bodies.full_tree)
    } else if path == "/avatar" {
        (200, "OK", &bodies.avatar)
    } else {
        (404, "Not Found", "{}")
    };

    if status == 200 {
        state.set_tree_fetched();
    }
    write_response(&mut stream, status, reason, body);
}

fn write_response(stream: &mut std::net::TcpStream, status: u16, reason: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_node_has_write_access_and_object_contents() {
        let node = avatar_node_json();
        assert_eq!(node["FULL_PATH"], "/avatar");
        assert_eq!(node["ACCESS"], 3);
        assert!(node["CONTENTS"].is_object());
    }

    #[test]
    fn advertised_choice_blank_is_automatic() {
        assert_eq!(advertised_address_choice(""), AdvertisedAddress::Automatic);
        assert_eq!(
            advertised_address_choice("  "),
            AdvertisedAddress::Automatic
        );
    }

    #[test]
    fn advertised_choice_valid_ipv4_is_override() {
        assert_eq!(
            advertised_address_choice("192.168.1.20"),
            AdvertisedAddress::Override(Ipv4Addr::new(192, 168, 1, 20))
        );
        // Surrounding whitespace is not part of the address.
        assert_eq!(
            advertised_address_choice(" 10.0.0.2 "),
            AdvertisedAddress::Override(Ipv4Addr::new(10, 0, 0, 2))
        );
    }

    #[test]
    fn advertised_choice_non_ipv4_is_invalid() {
        assert_eq!(
            advertised_address_choice("999.1.1.1"),
            AdvertisedAddress::Invalid("999.1.1.1".to_string())
        );
        assert_eq!(
            advertised_address_choice("example.com"),
            AdvertisedAddress::Invalid("example.com".to_string())
        );
        // IPv6 is not accepted: the fallback advertises IPv4 only.
        assert_eq!(
            advertised_address_choice("::1"),
            AdvertisedAddress::Invalid("::1".to_string())
        );
    }

    #[test]
    fn resolve_advertised_uses_override_without_error() {
        let resolved = resolve_advertised("192.168.1.20");
        assert_eq!(resolved.ip, Ipv4Addr::new(192, 168, 1, 20));
        assert!(resolved.is_override);
        assert_eq!(resolved.invalid, None);
    }

    #[test]
    fn resolve_advertised_blank_is_automatic() {
        let resolved = resolve_advertised("");
        assert!(!resolved.is_override);
        assert_eq!(resolved.invalid, None);
    }

    #[test]
    fn resolve_advertised_invalid_falls_back_and_reports() {
        let resolved = resolve_advertised("not-an-ip");
        assert!(!resolved.is_override);
        assert_eq!(resolved.invalid, Some("not-an-ip".to_string()));
    }

    #[test]
    fn advertised_name_is_app_name() {
        assert_eq!(instance_name(), APP_NAME);
        let info = host_info_json_named(APP_NAME, 49152, Ipv4Addr::LOCALHOST);
        assert_eq!(info["NAME"], APP_NAME);
    }

    #[test]
    fn host_info_has_required_keys() {
        let info = host_info_json_named(APP_NAME, 49152, Ipv4Addr::LOCALHOST);
        assert_eq!(info["NAME"], APP_NAME);
        assert_eq!(info["OSC_IP"], "127.0.0.1");
        assert_eq!(info["OSC_PORT"], 49152);
        assert_eq!(info["OSC_TRANSPORT"], "UDP");
        assert_eq!(info["EXTENSIONS"]["ACCESS"], true);
        assert_eq!(info["EXTENSIONS"]["TYPE"], true);
    }

    #[test]
    fn full_tree_contains_avatar() {
        let tree = full_tree_json_named(APP_NAME);
        assert_eq!(tree["FULL_PATH"], "/");
        assert_eq!(tree["CONTENTS"]["avatar"]["FULL_PATH"], "/avatar");
    }

    fn http_get(port: u16, target: &str) -> String {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        let request = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        stream.write_all(request.as_bytes()).expect("write");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read");
        response
    }

    #[test]
    fn http_endpoints_respond_and_advance_stage() {
        // Exercises the HTTP layer only; mDNS registration is covered by
        // real-machine checks (this test environment blocks multicast).
        let state: SharedDiscoveryState = Arc::new(DiscoveryState::new());
        let mut server = start_http_server(
            49_555,
            Ipv4Addr::LOCALHOST,
            Arc::clone(&state),
            Logger::new(),
            APP_NAME,
        )
        .expect("start http server");
        let port = server.port;
        assert!(port > 0);
        assert_eq!(state.stage(), DiscoveryStage::WaitingForQuery);

        let root = http_get(port, "/");
        assert!(root.starts_with("HTTP/1.1 200"), "root: {root}");
        assert!(root.contains("\"/avatar\""));

        let host_info = http_get(port, "/?HOST_INFO");
        assert!(
            host_info.starts_with("HTTP/1.1 200"),
            "host_info: {host_info}"
        );
        assert!(host_info.contains("\"OSC_PORT\":49555"));

        let avatar = http_get(port, "/avatar");
        assert!(avatar.starts_with("HTTP/1.1 200"), "avatar: {avatar}");
        assert!(avatar.contains("\"ACCESS\":3"));

        let missing = http_get(port, "/nope");
        assert!(missing.starts_with("HTTP/1.1 404"), "missing: {missing}");

        assert_eq!(state.stage(), DiscoveryStage::TreeFetched);
        state.set_receiving();
        assert_eq!(state.stage(), DiscoveryStage::Receiving);

        server.stop_and_join();
    }
}
