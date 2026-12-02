use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::app_state::{
    display_advertised_ip, effective_folder, format_missing_preset_ids, format_preset_app_id,
    index_after_removal,
    missing_preset_app_ids, move_destination, move_destination_to_folder, prune_profile_app_id,
    restore_deleted, selected_entry_ids, start_on_launch_ids,
};
use crate::config::{
    self, AppConfig, DestinationConfig, TriggerAction, VrchatArgs, VrchatProfile, VrchatSettings,
};
use crate::launcher::Launcher;
use crate::logger::Logger;
use crate::platform;
use crate::relay::{PortConflict, RelayController, RelayMode, RelayTarget, StartOutcome};
use crate::tray::TrayIcon;
use crate::vrchat;
use crate::watcher::{HmdStatus, HmdWatcher};

/// Launcher tracking id for VRChat itself. Registered apps use small
/// sequential ids, so u64::MAX can never collide with one.
const VRCHAT_ENTRY_ID: u64 = u64::MAX;

/// Runtime text buffers for the numeric fields of one VrchatArgs.
/// String fields and toggles edit the args directly; numbers go
/// through buffers so a half-typed value does not fight the user.
/// The editor is the live copy of the args while it exists; it is
/// written back to the config structs when the config is assembled.
struct VrchatArgsEditor {
    args: VrchatArgs,
    fps_text: String,
    profile_text: String,
    osc_in_text: String,
    osc_out_text: String,
    width_text: String,
    height_text: String,
}

impl VrchatArgsEditor {
    fn from_args(args: VrchatArgs) -> Self {
        Self {
            fps_text: args.fps.map(|v| v.to_string()).unwrap_or_default(),
            profile_text: args.profile.map(|v| v.to_string()).unwrap_or_default(),
            osc_in_text: args.osc_in_port.to_string(),
            osc_out_text: args.osc_out_port.to_string(),
            width_text: args.screen_width.map(|v| v.to_string()).unwrap_or_default(),
            height_text: args.screen_height.map(|v| v.to_string()).unwrap_or_default(),
            args,
        }
    }

    /// Parses the numeric buffers back into the args. A port buffer
    /// that does not parse as a nonzero port keeps the last value.
    fn sync_numbers(&mut self) {
        self.args.fps = parse_opt_u32(&self.fps_text);
        self.args.profile = parse_opt_u32(&self.profile_text);
        if let Ok(p) = self.osc_in_text.trim().parse::<u16>() {
            if p > 0 {
                self.args.osc_in_port = p;
            }
        }
        if let Ok(p) = self.osc_out_text.trim().parse::<u16>() {
            if p > 0 {
                self.args.osc_out_port = p;
            }
        }
        self.args.screen_width = parse_opt_u32(&self.width_text);
        self.args.screen_height = parse_opt_u32(&self.height_text);
    }

    /// Labels of the numeric fields whose buffer does not parse.
    /// Such a field is ignored when the arguments are built (an
    /// optional field falls back to unset; a port keeps its last
    /// value), so the editor marks it instead of letting the text
    /// and the effective value diverge silently.
    fn invalid_number_fields(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if !opt_u32_text_valid(&self.fps_text) {
            out.push("FPS cap");
        }
        if !opt_u32_text_valid(&self.profile_text) {
            out.push("Client profile");
        }
        // The port fields only take part when custom OSC ports are
        // on; while off they are disabled and unused, so an old
        // invalid buffer there is not worth a note.
        if self.args.osc_override && !port_text_valid(&self.osc_in_text) {
            out.push("VRChat receive port");
        }
        if self.args.osc_override && !port_text_valid(&self.osc_out_text) {
            out.push("VRChat send port");
        }
        if !opt_u32_text_valid(&self.width_text) {
            out.push("Screen width");
        }
        if !opt_u32_text_valid(&self.height_text) {
            out.push("Screen height");
        }
        out
    }
}

fn parse_opt_u32(text: &str) -> Option<u32> {
    text.trim().parse::<u32>().ok()
}

/// The relay values the VRChat OSC options are checked against
/// while editing: a custom send port that differs from the listen
/// port, or a send address that is not this computer, means the
/// relay receives nothing, which otherwise fails silently.
/// `local_ip` is resolved only when an editor on screen has custom
/// OSC ports on; it is None otherwise and the check cannot fire.
struct OscCheckContext {
    listen_port: u16,
    local_ip: Option<std::net::Ipv4Addr>,
}

/// An optional number field is valid blank (unset) or a plain
/// unsigned number. Anything else — full-width digits, units, a
/// sign — does not parse and the field is ignored.
fn opt_u32_text_valid(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.is_empty() || trimmed.parse::<u32>().is_ok()
}

/// A port field must hold a nonzero port number; anything else
/// keeps the last value instead of the typed one.
fn port_text_valid(text: &str) -> bool {
    text.trim()
        .parse::<u16>()
        .is_ok_and(|p| p > 0)
}

pub(crate) struct DestinationEntry {
    pub(crate) id: u64,
    pub(crate) config: DestinationConfig,
    port_text: String,
    working_dir_text: String,
    // Runtime state for bulk start/stop. Never saved to config.json.
    pub(crate) selected: bool,
}

impl DestinationEntry {
    pub(crate) fn from_config(id: u64, config: DestinationConfig) -> Self {
        let port_text = config.port.to_string();
        let working_dir_text = config.working_dir.clone().unwrap_or_default();
        Self {
            id,
            config,
            port_text,
            working_dir_text,
            selected: false,
        }
    }

    fn to_relay_target(&self) -> RelayTarget {
        RelayTarget::new(
            self.config.name.clone(),
            self.config.host.clone(),
            self.config.port,
            self.config.enabled,
        )
    }
}

pub struct OscRelayApp {
    config_path: PathBuf,
    listen_port: u16,
    listen_port_text: String,
    watch_interval_ms: u64,
    destinations: Vec<DestinationEntry>,
    next_id: u64,
    relay: RelayController,
    launcher: Launcher,
    watcher: HmdWatcher,
    last_hmd_connected: bool,
    last_steamvr_running: bool,
    logger: Logger,
    last_row_rects: Vec<(u64, egui::Rect)>,
    auto_oscquery_fallback: bool,
    advertised_address_override: String,
    // The advertised address resolved from the override, cached.
    // Resolving the automatic address probes the routing table
    // through a UDP socket, and the panel renders every frame, so
    // the value is resolved at startup, when the override field
    // loses focus, and at relay start — never per frame. Only the
    // GUI warnings read it; the fallback start resolves fresh for
    // its own run.
    cached_advertised_ip: std::net::Ipv4Addr,
    auto_start_relay: bool,
    stop_apps_on_exit: bool,
    start_on_login: bool,
    minimize_to_tray: bool,
    // Tray icon thread, present only while minimize_to_tray is on and
    // the icon was created. Runtime state only.
    tray: Option<TrayIcon>,
    // Set by the tray thread when the user picks Exit in the tray menu,
    // so the close handler knows this close is a real exit.
    allow_exit: Arc<AtomicBool>,
    pending_conflict: Option<PortConflict>,
    fallback_ephemeral_port: Option<u16>,
    folders: Vec<String>,
    new_folder_text: String,
    // Runtime state for folder rename edit mode. Never saved to config.json.
    renaming_folder: Option<String>,
    rename_buffer: String,
    // When set, the config is written once this time is reached. Every
    // change pushes the deadline out, so typing does not save per key.
    save_deadline: Option<Instant>,
    // The most recently deleted app and its index, for "Undo delete".
    // Runtime state only. Never saved to config.json.
    deleted_snapshot: Option<(DestinationConfig, usize)>,
    launch_actions_pending: bool,
    // Start-on-launch apps still waiting to be started. Drained one per
    // frame so a slow launch cannot stall the UI for the rest of them.
    pending_launch_ids: std::collections::VecDeque<u64>,
    // Apps of a launched profile still waiting to be started, with
    // the profile's log context. Drained one per frame through the
    // same staggering as the start-on-launch queue, so a profile
    // with several shell-association apps cannot stall the UI.
    pending_profile_start_ids: std::collections::VecDeque<(String, String)>,
    // (host, port) of the destinations the relay target list was last
    // built from. Edits that cannot change forwarding (names, files,
    // arguments, folders, order) leave the list alone, so a hostname
    // destination keeps its resolved address instead of dropping
    // packets until a rebuild re-resolves it.
    synced_target_keys: Vec<(String, u16)>,
    // The "minimized to tray" log notice is shown once per run.
    tray_hide_notice_logged: bool,
    // When the current relay run started and how many packets had
    // been received by then; drives the one-time no-packets hint.
    relay_start_mark: Option<(Instant, u64)>,
    relay_rx_hint_done: bool,
    // VRChat launching (SPEC 2.8): the manual setup's exe override
    // and argument editor. The editor holds the live manual args.
    vrchat_exe_override: String,
    vrchat_editor: VrchatArgsEditor,
    // The exe the next launch will use, from the last detection
    // (startup, override edit, or launch). None means the steam://
    // protocol fallback.
    detected_vrchat_exe: Option<PathBuf>,
    // Whether the override path names no existing file, from the
    // same detection. Cached with it: the panel renders every frame
    // and must not stat the path per frame (an override on a network
    // share or a spun-down disk would stall the UI on every mouse
    // move).
    vrchat_override_missing: bool,
    last_vrchat_running: bool,
    // VRChat launch profiles (SPEC 2.9) and their runtime UI state.
    vrchat_profiles: Vec<VrchatProfile>,
    selected_profile: Option<usize>,
    profile_editor: Option<VrchatArgsEditor>,
    renaming_profile: Option<usize>,
    profile_rename_buffer: String,
}

enum PendingFolderAction {
    Rename { old: String, new: String },
    Delete(String),
    StartAll(String),
    StopAll(String),
}

enum PendingProfileAction {
    New,
    Select(usize),
    Launch(usize),
    Duplicate(usize),
    Delete(usize),
    SetDefault(usize),
    RenameStart(usize),
    RenameOk(usize),
}

impl OscRelayApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);

        let logger = Logger::new();
        logger.set_egui_ctx(cc.egui_ctx.clone());

        let mut loaded = config::load_config();
        if let Some(warning) = &loaded.warning {
            logger.push(warning.clone());
        }

        // Profiles reference apps by id; configs written before
        // profiles existed have none, so assign them now and save
        // once at startup (the debounced save below).
        let ids_assigned = loaded.config.assign_missing_ids();
        // A hand-edited config can mark several profiles default;
        // only the first may stay default (the panel launches the
        // first, so keeping the rest would mislead).
        let defaults_normalized = loaded.config.normalize_profile_defaults();
        let vrchat_settings = std::mem::take(&mut loaded.config.vrchat);
        let vrchat_profiles = std::mem::take(&mut loaded.config.vrchat_profiles);
        let detected_vrchat_exe = vrchat::detect_vrchat_exe(&vrchat_settings.exe_path_override);
        let vrchat_override_missing = {
            let trimmed = vrchat_settings.exe_path_override.trim();
            !trimmed.is_empty() && !Path::new(trimmed).is_file()
        };

        let auto_oscquery_fallback = loaded.config.auto_oscquery_fallback;
        let advertised_address_override = loaded.config.advertised_address_override.clone();
        let cached_advertised_ip =
            crate::oscquery::resolve_advertised(&advertised_address_override).ip;
        let auto_start_relay = loaded.config.auto_start_relay;
        let stop_apps_on_exit = loaded.config.stop_apps_on_exit;
        let start_on_login = loaded.config.start_on_login;
        let minimize_to_tray = loaded.config.minimize_to_tray;
        let folders = loaded.config.folders.clone();

        // Keep the Run registry value pointing at this exe. Done before
        // the first frame; it is a single registry read (and a write
        // only when the exe moved), and failures only log.
        platform::reconcile_start_on_login(start_on_login, &logger);

        let mut next_id = 1_u64;
        let destinations: Vec<DestinationEntry> = loaded
            .config
            .destinations
            .into_iter()
            .map(|cfg| {
                let id = next_id;
                next_id += 1;
                DestinationEntry::from_config(id, cfg)
            })
            .collect();

        let relay = RelayController::new(logger.clone(), Some(cc.egui_ctx.clone()));
        let targets: Vec<RelayTarget> = destinations
            .iter()
            .filter(|d| d.config.use_osc && d.config.enabled)
            .map(DestinationEntry::to_relay_target)
            .collect();
        let synced_target_keys: Vec<(String, u16)> = targets
            .iter()
            .map(|t| (t.host.clone(), t.port))
            .collect();
        relay.update_targets(targets);

        let watcher = HmdWatcher::start(
            loaded.config.watch_interval_ms,
            logger.clone(),
            Some(cc.egui_ctx.clone()),
        );

        let mut app = Self {
            config_path: loaded.path,
            listen_port: loaded.config.listen_port,
            listen_port_text: loaded.config.listen_port.to_string(),
            watch_interval_ms: loaded.config.watch_interval_ms,
            destinations,
            next_id,
            relay,
            launcher: Launcher::default(),
            watcher,
            last_hmd_connected: false,
            last_steamvr_running: false,
            logger,
            last_row_rects: Vec::new(),
            auto_oscquery_fallback,
            advertised_address_override,
            cached_advertised_ip,
            auto_start_relay,
            stop_apps_on_exit,
            start_on_login,
            minimize_to_tray,
            tray: None,
            allow_exit: Arc::new(AtomicBool::new(false)),
            pending_conflict: None,
            fallback_ephemeral_port: None,
            folders,
            new_folder_text: String::new(),
            renaming_folder: None,
            rename_buffer: String::new(),
            save_deadline: None,
            deleted_snapshot: None,
            launch_actions_pending: true,
            pending_launch_ids: std::collections::VecDeque::new(),
            pending_profile_start_ids: std::collections::VecDeque::new(),
            synced_target_keys,
            tray_hide_notice_logged: false,
            relay_start_mark: None,
            relay_rx_hint_done: false,
            vrchat_exe_override: vrchat_settings.exe_path_override.clone(),
            vrchat_editor: VrchatArgsEditor::from_args(vrchat_settings.args.clone()),
            detected_vrchat_exe,
            vrchat_override_missing,
            last_vrchat_running: false,
            vrchat_profiles,
            selected_profile: None,
            profile_editor: None,
            renaming_profile: None,
            profile_rename_buffer: String::new(),
        };

        if ids_assigned > 0 || defaults_normalized {
            app.mark_config_dirty();
        }

        if app.destinations.is_empty() {
            app.logger.push(
                "No apps registered. Use \"Add App\" or drag and drop a file to register one, then press \"Start Relay\" to forward OSC to it",
            );
        }

        if app.minimize_to_tray {
            app.tray = TrayIcon::spawn(cc.egui_ctx.clone(), Arc::clone(&app.allow_exit));
            if app.tray.is_none() {
                app.logger
                    .push("Minimize to tray is on, but the tray icon could not be created");
            }
        }
        app
    }

    /// Queues every app flagged "Start on launch", in list order. The
    /// queue drains one app per frame in update(), so a slow launch
    /// (shell association especially) cannot stall the UI for the
    /// remaining apps.
    fn queue_launch_apps(&mut self) {
        self.pending_launch_ids = start_on_launch_ids(&self.destinations).into();
    }

    /// Starts the next queued start-on-launch app that is not already
    /// running. Each outcome is logged by the launcher. Returns true
    /// while more apps are still queued.
    fn start_next_launch_app(&mut self) -> bool {
        let Some(id) = self.pending_launch_ids.pop_front() else {
            return false;
        };
        if !self.launcher.is_running(id) {
            if let Some(entry) = self.destinations.iter().find(|d| d.id == id) {
                self.launcher
                    .start(entry.id, &entry.config, self.listen_port, &self.logger);
            }
        }
        !self.pending_launch_ids.is_empty()
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn next_available_port(&self) -> u16 {
        let mut port = 9001_u16;
        for _ in 0..1000 {
            let used = port == self.listen_port
                || self.destinations.iter().any(|d| d.config.port == port);
            if !used {
                return port;
            }
            port = port.saturating_add(1);
            if port == 0 {
                port = 9001;
            }
        }
        9001
    }

    fn sync_relay_targets(&mut self) {
        // Rebuild only when the forwarding-relevant fields changed:
        // which apps take part (Use OSC / Relay toggles) and where
        // they point (host, port). Any other edit keeps the current
        // list, including its resolved addresses.
        let keys: Vec<(String, u16)> = self
            .destinations
            .iter()
            .filter(|d| d.config.use_osc && d.config.enabled)
            .map(|d| (d.config.host.clone(), d.config.port))
            .collect();
        if keys == self.synced_target_keys {
            return;
        }
        self.synced_target_keys = keys;
        let targets = self
            .destinations
            .iter()
            .filter(|d| d.config.use_osc && d.config.enabled)
            .map(DestinationEntry::to_relay_target)
            .collect();
        self.relay.update_targets(targets);
    }

    /// Assembles the full config from the live state. The VRChat
    /// argument editors hold the live args, so they are read here;
    /// profile app lists are pruned to apps that still exist, so a
    /// deleted app leaves its profiles when the config is saved
    /// (the runtime lists are not mutated, so an undo in the same
    /// run still restores the reference if it is saved after).
    fn config_snapshot(&self) -> AppConfig {
        let mut profiles = self.vrchat_profiles.clone();
        if let (Some(idx), Some(editor)) = (self.selected_profile, &self.profile_editor) {
            if let Some(profile) = profiles.get_mut(idx) {
                profile.args = editor.args.clone();
            }
        }
        for profile in &mut profiles {
            profile
                .app_ids
                .retain(|id| self.destinations.iter().any(|d| &d.config.id == id));
        }
        AppConfig {
            listen_port: self.listen_port,
            watch_interval_ms: self.watch_interval_ms,
            auto_oscquery_fallback: self.auto_oscquery_fallback,
            advertised_address_override: self.advertised_address_override.clone(),
            auto_start_relay: self.auto_start_relay,
            stop_apps_on_exit: self.stop_apps_on_exit,
            start_on_login: self.start_on_login,
            minimize_to_tray: self.minimize_to_tray,
            folders: self.folders.clone(),
            destinations: self.destinations.iter().map(|d| d.config.clone()).collect(),
            vrchat: VrchatSettings {
                exe_path_override: self.vrchat_exe_override.clone(),
                args: self.vrchat_editor.args.clone(),
            },
            vrchat_profiles: profiles,
        }
    }

    fn save_current_config(&self) {
        let cfg = self.config_snapshot();
        if let Err(err) = config::save_config(&self.config_path, &cfg) {
            self.logger.push(err);
        }
    }

    /// Schedules a config save 500 ms after the last change.
    fn mark_config_dirty(&mut self) {
        self.save_deadline = Some(Instant::now() + Duration::from_millis(500));
    }

    /// Writes the config now if a save is pending.
    fn flush_config_save(&mut self) {
        if self.save_deadline.take().is_some() {
            self.save_current_config();
        }
    }

    /// Runs a folder operation through AppConfig so the GUI and the tested
    /// helpers share one implementation. On success the folder list and the
    /// destinations' folder fields are written back.
    fn apply_folder_op(&mut self, op: impl FnOnce(&mut AppConfig) -> bool) -> bool {
        let mut cfg = self.config_snapshot();
        cfg.folders = std::mem::take(&mut self.folders);
        cfg.destinations = self.destinations.iter().map(|d| d.config.clone()).collect();
        let ok = op(&mut cfg);
        if ok {
            self.folders = cfg.folders;
            for (entry, updated) in self.destinations.iter_mut().zip(cfg.destinations) {
                entry.config.folder = updated.folder;
            }
        } else {
            self.folders = cfg.folders;
        }
        ok
    }

    /// The address the GUI's warnings work from: the override text
    /// itself when it parses as IPv4 (so an edit that has not lost
    /// focus yet still shows its own value), otherwise the cached
    /// resolution. Display only; the fallback start resolves fresh
    /// and logs an invalid override once.
    fn effective_advertised_ip(&self) -> std::net::Ipv4Addr {
        display_advertised_ip(&self.advertised_address_override, self.cached_advertised_ip)
    }

    /// Re-resolves the cached advertised address. The refresh points
    /// are startup, the override field losing focus, a relay start,
    /// and a fallback start (which stores its own fresh resolution);
    /// resolving can probe the network, so it never runs per frame
    /// or per keystroke.
    fn refresh_advertised_ip(&mut self) {
        self.cached_advertised_ip =
            crate::oscquery::resolve_advertised(&self.advertised_address_override).ip;
    }

    fn destination_points_at_listen_port(
        &self,
        cfg: &DestinationConfig,
        local_ip: std::net::Ipv4Addr,
    ) -> bool {
        if !cfg.use_osc || cfg.port != self.listen_port {
            return false;
        }
        // Same local-host test the relay loop applies when it skips
        // destinations in fallback mode, so the apps named in the
        // fallback warnings are exactly the apps that will be skipped.
        points_at_local_host(&cfg.host, local_ip)
    }

    /// New entries start with Use OSC off, so a relay can be running
    /// with nothing to forward to. Say so once per start instead of
    /// leaving the user to guess why no app receives anything.
    fn log_no_relay_targets_hint(&self) {
        let has_targets = self
            .destinations
            .iter()
            .any(|d| d.config.use_osc && d.config.enabled);
        if !has_targets {
            self.logger.push(
                "Relay is running, but no app can receive OSC: enable \"Use OSC\" and \"Relay\" on an app to forward packets to it",
            );
        }
    }

    fn start_relay_flow(&mut self) {
        self.refresh_advertised_ip();
        match self.relay.start(self.listen_port) {
            StartOutcome::Started => {
                self.pending_conflict = None;
                self.fallback_ephemeral_port = None;
                self.log_no_relay_targets_hint();
            }
            StartOutcome::PortInUse(conflict) => {
                if conflict.owner_is_self {
                    self.logger.push(
                        "Listen port is held by another VRC Ignition instance; not starting OSCQuery fallback",
                    );
                } else if self.auto_oscquery_fallback {
                    self.start_fallback_flow();
                } else {
                    self.pending_conflict = Some(conflict);
                }
            }
            StartOutcome::Failed => {
                self.logger.push("Failed to start relay");
            }
        }
    }

    /// Relay start at app launch, used when auto_start_relay is on.
    /// Unlike a manual start it never leaves a pending conflict prompt:
    /// when the port is taken and the fallback would need confirmation,
    /// the auto-start is skipped and the relay stays stopped.
    fn start_relay_on_launch(&mut self) {
        match self.relay.start(self.listen_port) {
            StartOutcome::Started => {
                self.logger.push("Relay auto-start: started on launch");
                self.log_no_relay_targets_hint();
            }
            StartOutcome::PortInUse(conflict) => {
                if conflict.owner_is_self {
                    self.logger.push(
                        "Relay auto-start skipped: listen port is held by another VRC Ignition instance",
                    );
                } else if self.auto_oscquery_fallback {
                    self.logger.push(
                        "Relay auto-start: listen port is in use, continuing with OSCQuery fallback",
                    );
                    self.start_fallback_flow();
                } else {
                    self.logger.push(
                        "Relay auto-start skipped: listen port is in use and OSCQuery fallback needs confirmation",
                    );
                }
            }
            StartOutcome::Failed => {
                self.logger.push("Relay auto-start failed");
            }
        }
    }

    fn start_fallback_flow(&mut self) {
        let resolved = crate::oscquery::resolve_advertised(&self.advertised_address_override);
        // The fallback start is one of the cache's refresh points:
        // store this fresh resolution so later warnings read the
        // address this run actually advertises.
        self.cached_advertised_ip = resolved.ip;
        if let Some(text) = &resolved.invalid {
            self.logger.push(format!(
                "Advertised address override \"{text}\" is not a valid IPv4 address; using the automatic address for this fallback"
            ));
        }
        let advertised_ip = resolved.ip;
        match self
            .relay
            .start_fallback(self.listen_port, advertised_ip, resolved.is_override)
        {
            Ok(ephemeral) => {
                self.fallback_ephemeral_port = Some(ephemeral);
                self.pending_conflict = None;
                self.log_no_relay_targets_hint();
                let local_ip = advertised_ip;
                let names: Vec<String> = self
                    .destinations
                    .iter()
                    .filter(|d| self.destination_points_at_listen_port(&d.config, local_ip))
                    .map(|d| d.config.name.clone())
                    .collect();
                for name in names {
                    self.logger.push(format!(
                        "App {name} points at listen port {}; it is skipped while OSCQuery fallback is active (duplicate delivery)",
                        self.listen_port
                    ));
                }
            }
            Err(msg) => {
                self.logger.push(msg);
            }
        }
    }

    /// "Add App" button: on Windows, pick a file in the native dialog and
    /// register it (canceling adds nothing); elsewhere, add a blank entry
    /// as before.
    fn add_app_from_dialog(&mut self) {
        if let Some(path) = pick_file_dialog() {
            let cfg = destination_from_file(&path, self.next_available_port());
            self.add_destination(cfg);
            return;
        }
        #[cfg(not(windows))]
        self.add_destination(DestinationConfig {
            port: self.next_available_port(),
            ..Default::default()
        });
    }

    fn add_destination(&mut self, mut cfg: DestinationConfig) {
        if cfg.port == 0 {
            cfg.port = self.next_available_port();
        }
        if cfg.id.trim().is_empty() {
            let mut existing: Vec<DestinationConfig> =
                self.destinations.iter().map(|d| d.config.clone()).collect();
            // The undo snapshot keeps its id; do not hand that id to
            // a new app, or a later undo would restore a duplicate.
            if let Some((snapshot, _)) = &self.deleted_snapshot {
                existing.push(snapshot.clone());
            }
            cfg.id = config::fresh_destination_id(&existing);
        }
        let id = self.alloc_id();
        self.destinations.push(DestinationEntry::from_config(id, cfg));
        self.sync_relay_targets();
        self.mark_config_dirty();
    }

    /// Re-runs the VRChat launch-target detection and refreshes the
    /// cached override-missing flag with it. Called at startup, when
    /// the override is edited, and at each launch — never per frame.
    fn refresh_vrchat_detection(&mut self) {
        self.detected_vrchat_exe = vrchat::detect_vrchat_exe(&self.vrchat_exe_override);
        let trimmed = self.vrchat_exe_override.trim();
        self.vrchat_override_missing =
            !trimmed.is_empty() && !Path::new(trimmed).is_file();
    }

    /// Launches VRChat with one argument setup. When VRChat is
    /// already running (whoever started it), the launch is skipped:
    /// options cannot be applied to a running instance. A tracked
    /// launch uses the detected exe; when no exe was found, the
    /// steam:// protocol is used and the launch is not tracked.
    fn launch_vrchat_with(&mut self, args: &VrchatArgs, context: &str) {
        if self.watcher.status().vrchat_running {
            self.logger.push(format!(
                "{context}: VRChat is already running; launch skipped (launch options do not apply to a running instance)"
            ));
            return;
        }
        let arg_vec = vrchat::build_vrchat_args(args);
        // Redetect in case VRChat was installed or moved since the
        // last detection.
        self.refresh_vrchat_detection();
        match &self.detected_vrchat_exe {
            Some(exe) => {
                let exe_str = exe.to_string_lossy().to_string();
                self.launcher
                    .start_vrchat(VRCHAT_ENTRY_ID, &exe_str, &arg_vec, &self.logger);
            }
            None => {
                let url = vrchat::steam_launch_url(&arg_vec);
                match vrchat::open_steam_url(&url) {
                    Ok(()) => self.logger.push(format!(
                        "{context}: VRChat.exe was not found, so VRChat was launched through Steam. This launch is not tracked: use VRChat's own exit to close it"
                    )),
                    Err(err) => self.logger
                        .push(format!("{context}: failed to launch VRChat: {err}")),
                }
            }
        }
    }

    /// Launches one preset: queues its apps (skipping ones already
    /// running), then launches VRChat with the preset's arguments.
    /// The launch is logged under the preset's name, and start-set
    /// ids that no longer name an app are logged as skipped.
    /// The apps start one per frame through the same queue as the
    /// start-on-launch apps, so a preset with several
    /// shell-association apps cannot stall the UI; VRChat launches
    /// right away, in parallel with the queued starts.
    fn launch_profile(&mut self, idx: usize) {
        let Some(profile) = self.vrchat_profiles.get(idx).cloned() else {
            return;
        };
        // The editor holds the selected profile's live args.
        let args = if self.selected_profile == Some(idx) {
            self.profile_editor
                .as_ref()
                .map(|editor| editor.args.clone())
                .unwrap_or_else(|| profile.args.clone())
        } else {
            profile.args.clone()
        };
        let context = format!("Preset {}", profile.name);
        self.logger.push(format!("{context}: launching"));
        // Start-set ids that no longer name an app are logged, not
        // dropped silently: they can linger between an app's removal
        // and the next save, or come from a hand-edited config.
        let existing_ids: Vec<String> = self
            .destinations
            .iter()
            .map(|d| d.config.id.clone())
            .collect();
        let missing = missing_preset_app_ids(&profile.app_ids, &existing_ids);
        if !missing.is_empty() {
            // When a missing id is the app the undo snapshot holds,
            // name it: the id alone cannot be traced back to an app
            // that is no longer on screen.
            let deleted = self
                .deleted_snapshot
                .as_ref()
                .map(|(cfg, _)| (cfg.id.as_str(), cfg.name.as_str()));
            self.logger.push(format!(
                "{context}: {} app(s) in its start set no longer exist and were skipped: {}",
                missing.len(),
                format_missing_preset_ids(&missing, deleted)
            ));
        }
        for app_id in &profile.app_ids {
            if let Some(entry) = self.destinations.iter().find(|d| &d.config.id == app_id) {
                self.pending_profile_start_ids
                    .push_back((entry.config.id.clone(), context.clone()));
            }
        }
        if self.watcher.status().vrchat_running {
            self.logger.push(format!(
                "{context}: its apps are starting; VRChat launch skipped because VRChat is already running (launch options do not apply to a running instance)"
            ));
            return;
        }
        self.launch_vrchat_with(&args, &context);
    }

    /// Starts the next queued preset app that is not already
    /// running. Returns true while more apps are still queued.
    fn start_next_profile_app(&mut self) -> bool {
        let Some((app_id, context)) = self.pending_profile_start_ids.pop_front() else {
            return false;
        };
        // Look up by config id, not the queued runtime id: an app
        // deleted and restored through undo before its frame comes
        // back with a new runtime id and must still start.
        let current_id = self
            .destinations
            .iter()
            .find(|d| d.config.id == app_id)
            .map(|d| d.id);
        if let Some(entry_id) = current_id {
            self.apply_trigger_action(entry_id, TriggerAction::Start, Some(&context));
        } else {
            // The app was removed after the preset launch queued it
            // (the queue drains one app per frame). Say so instead of
            // letting the start vanish silently; when the undo
            // snapshot holds that app, name it as well. The rendering
            // is shared with the missing start-set log through
            // format_preset_app_id.
            let deleted = self
                .deleted_snapshot
                .as_ref()
                .map(|(cfg, _)| (cfg.id.as_str(), cfg.name.as_str()));
            let hint = format_preset_app_id(&app_id, deleted);
            self.logger.push(format!(
                "{context}: app {hint} in its start set was removed before it could be started"
            ));
        }
        !self.pending_profile_start_ids.is_empty()
    }

    fn apply_profile_action(&mut self, action: PendingProfileAction) {
        match action {
            PendingProfileAction::New => {
                let name = format!("Preset {}", self.vrchat_profiles.len() + 1);
                self.vrchat_profiles.push(VrchatProfile {
                    name,
                    args: self.vrchat_editor.args.clone(),
                    app_ids: Vec::new(),
                    is_default: false,
                });
                let idx = self.vrchat_profiles.len() - 1;
                self.select_profile(Some(idx));
                self.mark_config_dirty();
            }
            PendingProfileAction::Select(idx) => {
                self.select_profile(Some(idx));
            }
            PendingProfileAction::Launch(idx) => {
                self.launch_profile(idx);
            }
            PendingProfileAction::Duplicate(idx) => {
                if let Some(mut copy) = self.vrchat_profiles.get(idx).cloned() {
                    // The editor holds the selected profile's live args.
                    if self.selected_profile == Some(idx) {
                        if let Some(editor) = &self.profile_editor {
                            copy.args = editor.args.clone();
                        }
                    }
                    copy.name = format!("{} copy", copy.name);
                    copy.is_default = false;
                    self.vrchat_profiles.push(copy);
                    let new_idx = self.vrchat_profiles.len() - 1;
                    self.select_profile(Some(new_idx));
                    self.mark_config_dirty();
                }
            }
            PendingProfileAction::Delete(idx) => {
                if idx < self.vrchat_profiles.len() {
                    // Sync the editor into the selected profile while
                    // the indexes are still valid, then remove and
                    // rebuild the selection without another write-back
                    // (indexes shift in the removal).
                    if let (Some(sel), Some(editor)) =
                        (self.selected_profile, &self.profile_editor)
                    {
                        if let Some(profile) = self.vrchat_profiles.get_mut(sel) {
                            profile.args = editor.args.clone();
                        }
                    }
                    let removed = self.vrchat_profiles.remove(idx);
                    self.logger.push(format!("Preset {} deleted", removed.name));
                    self.selected_profile = index_after_removal(self.selected_profile, idx);
                    // The rename target shifts with the list too:
                    // without this, deleting an earlier preset while
                    // renaming a later one renames the wrong preset.
                    self.renaming_profile = index_after_removal(self.renaming_profile, idx);
                    self.profile_editor = self
                        .selected_profile
                        .and_then(|i| self.vrchat_profiles.get(i))
                        .map(|profile| VrchatArgsEditor::from_args(profile.args.clone()));
                    self.mark_config_dirty();
                }
            }
            PendingProfileAction::SetDefault(idx) => {
                for (i, profile) in self.vrchat_profiles.iter_mut().enumerate() {
                    profile.is_default = i == idx;
                }
                self.mark_config_dirty();
            }
            PendingProfileAction::RenameStart(idx) => {
                if let Some(profile) = self.vrchat_profiles.get(idx) {
                    self.profile_rename_buffer = profile.name.clone();
                    self.renaming_profile = Some(idx);
                }
            }
            PendingProfileAction::RenameOk(idx) => {
                let new_name = self.profile_rename_buffer.trim().to_string();
                if new_name.is_empty() {
                    // Stay in edit mode so the name can be fixed,
                    // like folder rename.
                    self.logger
                        .push("Preset rename rejected: the name is empty".to_string());
                } else if let Some(profile) = self.vrchat_profiles.get_mut(idx) {
                    profile.name = new_name;
                    self.renaming_profile = None;
                    self.mark_config_dirty();
                }
            }
        }
    }

    /// Selects a profile and rebuilds its argument editor from the
    /// stored args. Any unsaved editor state of the previous
    /// selection is already in the config snapshot path, so callers
    /// sync before switching (the editor writes back on change).
    fn select_profile(&mut self, idx: Option<usize>) {
        // Write the outgoing editor's args back before switching.
        if let (Some(old), Some(editor)) = (self.selected_profile, &self.profile_editor) {
            if let Some(profile) = self.vrchat_profiles.get_mut(old) {
                profile.args = editor.args.clone();
            }
        }
        self.selected_profile = idx;
        self.profile_editor = idx
            .and_then(|i| self.vrchat_profiles.get(i))
            .map(|profile| VrchatArgsEditor::from_args(profile.args.clone()));
    }

    fn handle_dropped_files(
        &mut self,
        dropped_files: Vec<egui::DroppedFile>,
        pointer_pos: Option<egui::Pos2>,
        row_rects: &[(u64, egui::Rect)],
    ) {
        let mut changed = false;
        let target_id = pointer_pos.and_then(|pos| {
            row_rects
                .iter()
                .find(|(_, rect)| rect.contains(pos))
                .map(|(id, _)| *id)
        });

        for file in dropped_files {
            let Some(path) = file.path else {
                continue;
            };
            let path_str = path.to_string_lossy().to_string();
            let stem = app_name_from_path(&path);

            if let Some(id) = target_id {
                if let Some(entry) = self.destinations.iter_mut().find(|d| d.id == id) {
                    retarget_entry_file(entry, &path);
                    self.logger.push(format!(
                        "[{}] Registered file: {path_str}",
                        entry.config.name
                    ));
                    changed = true;
                    continue;
                }
            }

            let cfg = destination_from_file(&path, self.next_available_port());
            let id = self.alloc_id();
            self.destinations.push(DestinationEntry::from_config(id, cfg));
            self.logger.push(format!("[{stem}] Added app: {path_str}"));
            changed = true;
        }

        if changed {
            self.sync_relay_targets();
            self.mark_config_dirty();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_destination_entries(
        &mut self,
        ui: &mut egui::Ui,
        idxs: &[usize],
        hovered_row_id: Option<u64>,
        config_dirty: &mut bool,
        start_idx: &mut Option<usize>,
        stop_idx: &mut Option<usize>,
        remove_idx: &mut Option<usize>,
        move_up_idx: &mut Option<usize>,
        move_down_idx: &mut Option<usize>,
        test_idx: &mut Option<usize>,
        current_row_rects: &mut Vec<(u64, egui::Rect)>,
    ) {
        for &idx in idxs {
            let entry_id = self.destinations[idx].id;
            let is_proc_running = self.launcher.is_running(entry_id);
            let is_drop_hovered = hovered_row_id == Some(entry_id);
            // Reorder acts on the whole list, not the visible section.
            let can_move_up = idx > 0;
            let can_move_down = idx + 1 < self.destinations.len();
            let entry = &mut self.destinations[idx];
            let (actions, rect) = show_destination(
                ui,
                entry,
                &self.folders,
                is_proc_running,
                is_drop_hovered,
                can_move_up,
                can_move_down,
            );
            if actions.changed {
                *config_dirty = true;
            }
            if actions.start {
                *start_idx = Some(idx);
            }
            if actions.stop {
                *stop_idx = Some(idx);
            }
            if actions.remove {
                *remove_idx = Some(idx);
            }
            if actions.move_up {
                *move_up_idx = Some(idx);
            }
            if actions.move_down {
                *move_down_idx = Some(idx);
            }
            if actions.test_packet {
                *test_idx = Some(idx);
            }
            current_row_rects.push((entry_id, rect));
            ui.add_space(4.0);
        }
    }

    /// Applies a Start/Stop to one app. `context` names the event
    /// behind an automatic (trigger) action; when it is set, a skipped
    /// action is logged with its reason, so a trigger that did nothing
    /// is visible instead of silent. Manual actions pass None: the
    /// user clicked the button and sees the result directly.
    fn apply_trigger_action(
        &mut self,
        entry_id: u64,
        action: TriggerAction,
        context: Option<&str>,
    ) {
        let Some(entry) = self.destinations.iter().find(|d| d.id == entry_id) else {
            return;
        };
        match action {
            TriggerAction::None => {}
            TriggerAction::Start => {
                if !self.launcher.is_running(entry.id) {
                    self.launcher
                        .start(entry.id, &entry.config, self.listen_port, &self.logger);
                } else if let Some(context) = context {
                    self.logger.push(format!(
                        "[{}] {context}: start skipped (already running)",
                        entry.config.name
                    ));
                }
            }
            TriggerAction::Stop => {
                if self.launcher.is_running(entry.id) {
                    self.launcher
                        .stop(entry.id, &entry.config.name, &self.logger);
                } else if let Some(context) = context {
                    // "Not running" alone reads as if the app were
                    // closed; it may well be running, just not started
                    // by this launcher (which is why it is not stopped).
                    self.logger.push(format!(
                        "[{}] {context}: stop skipped (not started by this launcher)",
                        entry.config.name
                    ));
                }
            }
        }
    }

    fn handle_trigger_transition(
        &mut self,
        was_active: bool,
        is_active: bool,
        rise_label: &str,
        fall_label: &str,
        on_rise: impl Fn(&DestinationConfig) -> TriggerAction,
        on_fall: impl Fn(&DestinationConfig) -> TriggerAction,
    ) {
        let (action_of, label): (&dyn Fn(&DestinationConfig) -> TriggerAction, &str) =
            if !was_active && is_active {
                (&on_rise, rise_label)
            } else if was_active && !is_active {
                (&on_fall, fall_label)
            } else {
                return;
            };
        let ids: Vec<u64> = self.destinations.iter().map(|d| d.id).collect();
        for id in ids {
            let Some(entry) = self.destinations.iter().find(|d| d.id == id) else {
                continue;
            };
            let action = action_of(&entry.config);
            self.apply_trigger_action(id, action, Some(label));
        }
    }

    fn show_top_panel(&mut self, ctx: &egui::Context, hmd_status: HmdStatus) {
        let is_relay_running = self.relay.is_running();
        let relay_mode = self.relay.mode();
        let discovery_stage = self.relay.discovery_stage();

        egui::TopBottomPanel::top("top_controls").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Listen Port:");
                let port_resp = ui.add_enabled(
                    !is_relay_running,
                    egui::TextEdit::singleline(&mut self.listen_port_text).desired_width(64.0),
                );
                let port_resp = port_resp.on_hover_text(
                    "VRChat sends OSC to this port (default 9001). The relay listens here and forwards packets to the apps below. VRChat itself receives OSC on port 9000",
                );
                if port_resp.changed() {
                    if let Ok(p) = self.listen_port_text.trim().parse::<u16>() {
                        if p > 0 {
                            self.listen_port = p;
                            self.mark_config_dirty();
                        }
                    }
                }
                if port_resp.lost_focus() {
                    self.listen_port_text = self.listen_port.to_string();
                    if let Some(hint) = config::stale_listen_port_hint(self.listen_port) {
                        self.logger.push(hint);
                    }
                }

                if is_relay_running {
                    if ui.button("Stop Relay").clicked() {
                        self.relay.stop();
                        self.fallback_ephemeral_port = None;
                    }
                    if relay_mode == Some(RelayMode::OscQueryFallback) {
                        let ephemeral = self
                            .fallback_ephemeral_port
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| "?".to_string());
                        ui.colored_label(
                            egui::Color32::from_rgb(80, 200, 120),
                            format!("Running (OSCQuery fallback, UDP {ephemeral})"),
                        );
                        if let Some(stage) = discovery_stage {
                            ui.label(stage.to_string());
                        }
                        if ui.button("Retry fixed port").clicked() {
                            self.relay.stop();
                            self.fallback_ephemeral_port = None;
                            self.start_relay_flow();
                        }
                    } else {
                        ui.colored_label(egui::Color32::from_rgb(80, 200, 120), "Running");
                    }
                } else {
                    if ui.button("Start Relay").clicked() {
                        self.start_relay_flow();
                    }
                    ui.colored_label(egui::Color32::GRAY, "Stopped");
                }

                ui.separator();
                ui.label(format!("RX: {}", self.relay.stats().rx()));
                ui.label(format!("TX: {}", self.relay.stats().tx()));

                ui.separator();
                ui.label("HMD:");
                if hmd_status.hmd_connected {
                    let text = match hmd_status.method {
                        Some(method) => format!("Connected ({method})"),
                        None => "Connected".to_string(),
                    };
                    ui.colored_label(egui::Color32::from_rgb(80, 200, 120), text);
                } else {
                    ui.colored_label(egui::Color32::GRAY, "Not connected");
                }

                ui.separator();
                ui.label("SteamVR:");
                if hmd_status.steamvr_running {
                    ui.colored_label(egui::Color32::from_rgb(80, 200, 120), "Running");
                } else {
                    ui.colored_label(egui::Color32::GRAY, "Not running");
                }

                ui.separator();
                ui.label("VRChat:");
                if hmd_status.vrchat_running {
                    ui.colored_label(egui::Color32::from_rgb(80, 200, 120), "Running");
                } else {
                    ui.colored_label(egui::Color32::GRAY, "Not running");
                }
            });

            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut self.auto_start_relay, "Start relay automatically on launch")
                    .on_hover_text("Start the relay when the app launches")
                    .changed()
                {
                    self.mark_config_dirty();
                }
            });

            egui::CollapsingHeader::new("Advanced settings")
                .id_salt("advanced_settings")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .checkbox(
                                &mut self.auto_oscquery_fallback,
                                "Auto OSCQuery fallback",
                            )
                            .on_hover_text(
                                "Start OSCQuery fallback without asking when the listen port is in use",
                            )
                            .changed()
                        {
                            self.mark_config_dirty();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Advertised address override:");
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.advertised_address_override)
                                .desired_width(120.0)
                                .hint_text("Automatic"),
                        );
                        let resp = resp.on_hover_text(
                            "The IPv4 address the OSCQuery fallback advertises to VRChat (mDNS and HOST_INFO). Blank means automatic detection. Set it only when the automatic address is wrong, for example with several network adapters or a VPN. A wrong value breaks discovery silently: VRChat will not find this app",
                        );
                        if resp.changed() {
                            self.mark_config_dirty();
                        }
                        if resp.lost_focus() {
                            self.refresh_advertised_ip();
                        }
                    });
                });

            ui.horizontal(|ui| {
                if ui
                    .checkbox(
                        &mut self.stop_apps_on_exit,
                        "Stop launched apps when VRC Ignition exits",
                    )
                    .on_hover_text(
                        "Stop every app this launcher started when the app itself exits, including VRChat when this launcher started it. Off: launched apps keep running",
                    )
                    .changed()
                {
                    self.mark_config_dirty();
                }
                #[cfg(windows)]
                {
                    ui.separator();
                    let login_resp = ui
                        .checkbox(&mut self.start_on_login, "Start on Windows login")
                        .on_hover_text(
                            "Register VRC Ignition in the per-user Run key so it starts when you sign in",
                        );
                    if login_resp.changed() {
                        match platform::set_start_on_login(self.start_on_login) {
                            Ok(()) => {
                                self.logger.push(if self.start_on_login {
                                    "Start on Windows login: registered in the Run key"
                                } else {
                                    "Start on Windows login: removed from the Run key"
                                });
                                self.mark_config_dirty();
                            }
                            Err(err) => {
                                // The registry does not match the checkbox;
                                // put the flag back so the UI stays true.
                                self.start_on_login = !self.start_on_login;
                                self.logger.push(format!(
                                    "Start on Windows login: setting not applied: {err}"
                                ));
                            }
                        }
                    }
                    ui.separator();
                    let tray_resp = ui
                        .checkbox(&mut self.minimize_to_tray, "Minimize to tray on close")
                        .on_hover_text(
                            "Closing the window hides it to the notification area; use the tray icon's Exit to quit",
                        );
                    if tray_resp.changed() {
                        self.mark_config_dirty();
                        if self.minimize_to_tray {
                            if self.tray.is_none() {
                                self.tray = TrayIcon::spawn(
                                    ctx.clone(),
                                    Arc::clone(&self.allow_exit),
                                );
                                if self.tray.is_none() {
                                    self.logger.push(
                                        "Tray icon could not be created; closing the window will exit",
                                    );
                                }
                            }
                        } else if let Some(tray) = self.tray.take() {
                            tray.shutdown();
                        }
                    }
                }
            });

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Config: {}", self.config_path.display()))
                        .weak()
                        .small(),
                );
                #[cfg(windows)]
                if ui
                    .button("Open folder")
                    .on_hover_text("Open the folder containing the config file in Explorer")
                    .clicked()
                {
                    if let Err(err) = platform::open_folder_of(&self.config_path) {
                        self.logger.push(err);
                    }
                }
            });

            if let Some(conflict) = self.pending_conflict.clone() {
                ui.horizontal_wrapped(|ui| {
                    let owner_text = match &conflict.owner {
                        Some(owner) => {
                            format!("{} (PID {})", owner.process_name, owner.pid)
                        }
                        None => {
                            "no process (possibly a Windows excluded port range)".to_string()
                        }
                    };
                    let mut text = format!(
                        "Listen port {} is in use by {owner_text}. VRChat will also send to that app. Use OSCQuery fallback instead? Or close that app, or change Listen Port above and press Start Relay again",
                        conflict.port
                    );
                    let local_ip = self.effective_advertised_ip();
                    let has_port_destination = self.destinations.iter().any(|d| {
                        self.destination_points_at_listen_port(&d.config, local_ip)
                    });
                    if has_port_destination {
                        text.push_str(&format!(
                            " Note: app(s) on port {} will be skipped in fallback mode.",
                            conflict.port
                        ));
                    }
                    ui.colored_label(egui::Color32::from_rgb(230, 200, 90), text);
                    if ui.button("Use OSCQuery fallback").clicked() {
                        self.start_fallback_flow();
                    }
                    if ui.button("Dismiss").clicked() {
                        self.pending_conflict = None;
                    }
                });
            }
            ui.add_space(4.0);
        });
    }

    fn show_log_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("log_panel")
            .resizable(true)
            .default_height(160.0)
            .min_height(80.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.strong("Log");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Clear").clicked() {
                            self.logger.clear();
                        }
                        if ui
                            .button("Copy")
                            .on_hover_text("Copy the whole log to the clipboard")
                            .clicked()
                        {
                            ui.ctx().copy_text(self.logger.text());
                        }
                    });
                });
                ui.separator();

                // Only the visible rows are built (and only their
                // lines cloned), instead of laying out the full
                // 500-line buffer every frame.
                let logger = self.logger.clone();
                let row_count = logger.line_count();
                let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
                ui.push_id("log_scroll", |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show_rows(ui, row_height, row_count, |ui, row_range| {
                            for line in logger.lines_in_range(row_range) {
                                ui.monospace(line);
                            }
                        });
                });
            });
    }

    /// The VRChat section at the top of the central panel: status,
    /// launch buttons, the exe path, the custom launch options, and
    /// the launch profiles. Button presses are deferred through the
    /// pending flags and actions, like the rest of the panel.
    #[allow(clippy::too_many_arguments)]
    fn show_vrchat_panel(
        &mut self,
        ui: &mut egui::Ui,
        hmd_status: HmdStatus,
        config_dirty: &mut bool,
        profile_actions: &mut Vec<PendingProfileAction>,
        launch_manual: &mut bool,
        stop_vrchat: &mut bool,
        launch_default_profile: &mut bool,
    ) {
        let tracked = self.launcher.is_running(VRCHAT_ENTRY_ID);
        ui.horizontal(|ui| {
            ui.strong("VRChat");
            if hmd_status.vrchat_running {
                ui.colored_label(egui::Color32::from_rgb(80, 200, 120), "Running");
                if !tracked {
                    ui.label(egui::RichText::new("(not started by this launcher)").weak());
                }
            } else {
                ui.colored_label(egui::Color32::GRAY, "Not running");
            }
            if ui
                .button("Launch VRChat")
                .on_hover_text("Start VRChat with the custom launch options below")
                .clicked()
            {
                *launch_manual = true;
            }
            if ui
                .add_enabled(tracked, egui::Button::new("Stop VRChat"))
                .on_hover_text(
                    "Stop the VRChat this launcher started. A VRChat started any other way is closed from VRChat itself",
                )
                .clicked()
            {
                *stop_vrchat = true;
            }
            if self.vrchat_profiles.iter().any(|p| p.is_default) {
                if ui
                    .button("Launch default preset")
                    .on_hover_text("Start the default preset's apps and VRChat with its options")
                    .clicked()
                {
                    *launch_default_profile = true;
                }
            }
        });

        ui.horizontal(|ui| {
            ui.label("VRChat launcher");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.vrchat_exe_override)
                    .desired_width(430.0)
                    .hint_text("Auto-detected from Steam"),
            );
            let resp = resp.on_hover_text(
                "Path to the file that starts VRChat. Blank means auto-detection through the Steam install (registry and library folders). Detection prefers launch.exe, the Easy Anti-Cheat bootstrapper Steam itself runs; a path naming VRChat.exe uses the launch.exe in its folder when one is there, because VRChat.exe started directly runs in offline testing mode. A path that does not exist falls back to auto-detection",
            );
            if resp.changed() {
                *config_dirty = true;
            }
            if resp.lost_focus() {
                self.refresh_vrchat_detection();
            }
            if ui.button("Browse").clicked() {
                if let Some(path) = pick_file_dialog() {
                    self.vrchat_exe_override = path.to_string_lossy().to_string();
                    self.refresh_vrchat_detection();
                    *config_dirty = true;
                }
            }
        });
        let override_missing = self.vrchat_override_missing;
        match &self.detected_vrchat_exe {
            Some(exe) => {
                let mut text = format!("Launch target: {}", exe.display());
                if override_missing {
                    text.push_str(" (the path above was not found, so the detected one is used)");
                }
                ui.label(egui::RichText::new(text).weak().small());
            }
            None => {
                let mut text = "Launch target: Steam (no VRChat install found; launches through the steam:// protocol and is not tracked)".to_string();
                if override_missing {
                    text.push_str(" The path above was not found either");
                }
                ui.label(egui::RichText::new(text).weak().small());
            }
        }

        // The OSC mismatch check needs this machine's LAN address,
        // but only when an editor on screen can actually mismatch.
        let osc_check = OscCheckContext {
            listen_port: self.listen_port,
            local_ip: if self.vrchat_editor.args.osc_override
                || self
                    .profile_editor
                    .as_ref()
                    .is_some_and(|e| e.args.osc_override)
            {
                Some(self.effective_advertised_ip())
            } else {
                None
            },
        };

        egui::CollapsingHeader::new("Custom launch options")
            .id_salt("vrchat_custom_options")
            .default_open(false)
            .show(ui, |ui| {
                if show_vrchat_args_editor(ui, &mut self.vrchat_editor, "custom", &osc_check) {
                    *config_dirty = true;
                }
            });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.strong("Launch presets");
            if ui
                .button("New preset")
                .on_hover_text(
                    "Create a preset from the current custom launch options, then pick the apps it starts",
                )
                .clicked()
            {
                profile_actions.push(PendingProfileAction::New);
            }
        });
        ui.label(
            egui::RichText::new(
                "A preset is a copy of the launch options at creation time. Later changes to the custom setup or to a preset do not affect each other.",
            )
            .weak()
            .small(),
        );
        if self.vrchat_profiles.is_empty() {
            ui.label(
                egui::RichText::new(
                    "No presets. A preset saves a set of launch options plus the apps to start together with VRChat.",
                )
                .weak(),
            );
        }
        for idx in 0..self.vrchat_profiles.len() {
            let selected = self.selected_profile == Some(idx);
            let is_default = self.vrchat_profiles[idx].is_default;
            ui.horizontal(|ui| {
                if self.renaming_profile == Some(idx) {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile_rename_buffer)
                            .desired_width(160.0),
                    );
                    if ui.button("OK").clicked() {
                        profile_actions.push(PendingProfileAction::RenameOk(idx));
                    }
                    if ui.button("Cancel").clicked() {
                        self.renaming_profile = None;
                    }
                } else {
                    let mut label = self.vrchat_profiles[idx].name.clone();
                    if is_default {
                        label.push_str(" (default)");
                    }
                    if ui
                        .selectable_label(selected, label)
                        .on_hover_text("Select this preset to edit its options and apps")
                        .clicked()
                    {
                        profile_actions.push(PendingProfileAction::Select(idx));
                    }
                    if ui.button("Launch").clicked() {
                        profile_actions.push(PendingProfileAction::Launch(idx));
                    }
                    if !is_default {
                        if ui.button("Set default").clicked() {
                            profile_actions.push(PendingProfileAction::SetDefault(idx));
                        }
                    }
                    if ui.button("Duplicate").clicked() {
                        profile_actions.push(PendingProfileAction::Duplicate(idx));
                    }
                    if ui.button("Rename").clicked() {
                        profile_actions.push(PendingProfileAction::RenameStart(idx));
                    }
                    if ui.button("Delete").clicked() {
                        profile_actions.push(PendingProfileAction::Delete(idx));
                    }
                }
            });
            if selected {
                ui.indent(("profile_body", idx), |ui| {
                    if let Some(editor) = &mut self.profile_editor {
                        if show_vrchat_args_editor(ui, editor, "profile", &osc_check) {
                            *config_dirty = true;
                        }
                    }
                    ui.add_space(2.0);
                    ui.label("Apps to start with this preset:");
                    if self.destinations.is_empty() {
                        ui.label(egui::RichText::new("No apps registered.").weak());
                    }
                    for dest_idx in 0..self.destinations.len() {
                        let dest_id = self.destinations[dest_idx].config.id.clone();
                        let dest_name = self.destinations[dest_idx].config.name.clone();
                        let profile = &mut self.vrchat_profiles[idx];
                        let mut checked = profile.app_ids.iter().any(|id| id == &dest_id);
                        if ui.checkbox(&mut checked, dest_name).changed() {
                            if checked {
                                profile.app_ids.push(dest_id);
                            } else {
                                profile.app_ids.retain(|id| id != &dest_id);
                            }
                            *config_dirty = true;
                        }
                    }
                });
            }
        }
        ui.separator();
    }
}

impl eframe::App for OscRelayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // With minimize-to-tray on, a window close hides the window
        // instead of exiting. A close the tray menu asked for (Exit)
        // sets allow_exit first, so it goes through as a real exit.
        // Without a tray icon there would be no way back, so the close
        // only hides when the icon exists.
        if ctx.input(|i| i.viewport().close_requested())
            && self.minimize_to_tray
            && self.tray.is_some()
            && !self.allow_exit.load(Ordering::SeqCst)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            if !self.tray_hide_notice_logged {
                self.tray_hide_notice_logged = true;
                self.logger.push(
                    "Minimized to tray. Double-click the tray icon to show the window again, or use Exit in the tray menu to quit",
                );
            }
        }

        // Launch actions (relay auto-start, start-on-launch apps) run
        // from the first frame on, not in new(): starting apps can be
        // slow (shell association launches especially), and the window
        // should paint first. The apps start one per frame, after the
        // relay, so it is already listening when apps that read the OSC
        // ports from their arguments start.
        if self.launch_actions_pending {
            self.launch_actions_pending = false;
            if self.auto_start_relay {
                self.start_relay_on_launch();
            }
            self.queue_launch_apps();
        }
        if self.start_next_launch_app() {
            ctx.request_repaint();
        }
        if self.start_next_profile_app() {
            ctx.request_repaint();
        }

        self.launcher.poll_exits(&self.logger);

        // Debounced config save: write once changes settle, and schedule
        // a frame so the write happens even when nothing else repaints.
        if let Some(deadline) = self.save_deadline {
            if Instant::now() >= deadline {
                self.flush_config_save();
            } else {
                ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
            }
        }

        let hmd_status = self.watcher.status();

        self.handle_trigger_transition(
            self.last_hmd_connected,
            hmd_status.hmd_connected,
            "HMD connect",
            "HMD disconnect",
            |c| c.on_hmd_connect,
            |c| c.on_hmd_disconnect,
        );
        self.last_hmd_connected = hmd_status.hmd_connected;

        self.handle_trigger_transition(
            self.last_steamvr_running,
            hmd_status.steamvr_running,
            "SteamVR start",
            "SteamVR stop",
            |c| c.on_steamvr_start,
            |c| c.on_steamvr_stop,
        );
        self.last_steamvr_running = hmd_status.steamvr_running;

        self.handle_trigger_transition(
            self.last_vrchat_running,
            hmd_status.vrchat_running,
            "VRChat start",
            "VRChat exit",
            |c| c.on_vrchat_start,
            |c| c.on_vrchat_stop,
        );
        self.last_vrchat_running = hmd_status.vrchat_running;

        // One hint per relay run when nothing arrives for a while:
        // the usual cause is OSC being off in VRChat, which otherwise
        // looks like a relay that silently does nothing.
        if self.relay.is_running() {
            match self.relay_start_mark {
                None => {
                    self.relay_start_mark =
                        Some((Instant::now(), self.relay.stats().rx()));
                    self.relay_rx_hint_done = false;
                }
                Some((started, rx_at_start)) => {
                    if !self.relay_rx_hint_done {
                        let elapsed = started.elapsed();
                        if elapsed >= Duration::from_secs(30) {
                            if self.relay.stats().rx() == rx_at_start {
                                self.logger.push(
                                    "No OSC packets received yet. If VRChat is running, check that OSC is enabled in VRChat (Action Menu > Options > OSC)",
                                );
                            }
                            self.relay_rx_hint_done = true;
                        } else {
                            ctx.request_repaint_after(Duration::from_secs(30) - elapsed);
                        }
                    }
                }
            }
        } else {
            self.relay_start_mark = None;
        }


        // The relay needs no timer: incoming packets and discovery
        // stage changes request repaints themselves, and the conflict
        // banner is static. Running apps are the one state that only
        // this frame loop can observe (process exits), so poll for
        // those at a slow rate.
        if self.launcher.has_running() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        let is_hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let pointer_pos = ctx.input(|i| {
            i.pointer
                .interact_pos()
                .or_else(|| i.pointer.hover_pos())
                .or_else(|| i.pointer.latest_pos())
        });
        let hovered_row_id = if is_hovering_files {
            pointer_pos.and_then(|pos| {
                self.last_row_rects
                    .iter()
                    .find(|(_, rect)| rect.contains(pos))
                    .map(|(id, _)| *id)
            })
        } else {
            None
        };

        self.show_top_panel(ctx, hmd_status);

        self.show_log_panel(ctx);

        let mut config_dirty = false;
        let mut profile_actions: Vec<PendingProfileAction> = Vec::new();
        let mut launch_manual = false;
        let mut stop_vrchat = false;
        let mut launch_default_profile = false;
        let mut remove_idx: Option<usize> = None;
        let mut start_idx: Option<usize> = None;
        let mut stop_idx: Option<usize> = None;
        let mut move_up_idx: Option<usize> = None;
        let mut move_down_idx: Option<usize> = None;
        let mut test_idx: Option<usize> = None;
        let mut undo_delete = false;
        let mut folder_actions: Vec<PendingFolderAction> = Vec::new();
        let mut pending_drop: Option<(u64, Option<String>)> = None;
        let mut start_selected = false;
        let mut stop_selected = false;
        let mut select_all = false;
        let mut clear_selection = false;
        let mut cancel_rename = false;
        let mut current_row_rects = Vec::with_capacity(self.destinations.len());

        egui::CentralPanel::default().show(ctx, |ui| {
            // One scroll area for the whole central panel: the VRChat
            // section, the list headers, and the app list scroll together,
            // so at short window heights the list is not squeezed to
            // nothing by the sections above it. The list keeps its
            // push_id so its widgets keep their ids.
            egui::ScrollArea::vertical()
                .id_salt("central_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                self.show_vrchat_panel(
                    ui,
                    hmd_status,
                    &mut config_dirty,
                    &mut profile_actions,
                    &mut launch_manual,
                    &mut stop_vrchat,
                    &mut launch_default_profile,
                );
                ui.horizontal(|ui| {
                    ui.strong("Apps");
                    if ui.button("Add App").clicked() {
                        self.add_app_from_dialog();
                    }
                    if self.deleted_snapshot.is_some() {
                        if ui
                            .button("Undo delete")
                            .on_hover_text("Restore the last deleted app")
                            .clicked()
                        {
                            undo_delete = true;
                        }
                    }
                    if is_hovering_files {
                        ui.colored_label(
                            egui::Color32::from_rgb(90, 170, 255),
                            "Drop on a row to set the file / drop on empty area to add new",
                        );
                    } else {
                        ui.label(egui::RichText::new("Drag & drop a file to register").weak());
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Folder");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_folder_text)
                            .desired_width(120.0)
                            .hint_text("Folder name"),
                    );
                    if ui.button("Create Folder").clicked() {
                        let name = self.new_folder_text.trim().to_string();
                        if self.apply_folder_op(|cfg| cfg.add_folder(&name)) {
                            self.new_folder_text.clear();
                            config_dirty = true;
                        } else {
                            self.logger
                                .push("Folder not added: name is empty or already exists");
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("Start selected").clicked() {
                        start_selected = true;
                    }
                    if ui.button("Stop selected").clicked() {
                        stop_selected = true;
                    }
                    ui.separator();
                    if ui.button("Select all").clicked() {
                        select_all = true;
                    }
                    if ui.button("Clear selection").clicked() {
                        clear_selection = true;
                    }
                });
                ui.separator();

                ui.push_id("dest_scroll", |ui| {
                        if self.destinations.is_empty() {
                            ui.add_space(12.0);
                            ui.label(
                                egui::RichText::new(
                                    "No apps. Click \"Add App\" or drop a file.",
                                )
                                .weak(),
                            );
                            return;
                        }

                        // Sections in display order: each folder in
                        // config order, then ungrouped destinations.
                        // With no folders, one flat section keeps the
                        // previous layout.
                        let mut sections: Vec<(Option<String>, Vec<usize>)> = Vec::new();
                        if self.folders.is_empty() {
                            sections.push((None, (0..self.destinations.len()).collect()));
                        } else {
                            for folder in &self.folders {
                                let idxs: Vec<usize> = self
                                    .destinations
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, d)| {
                                        effective_folder(&self.folders, &d.config)
                                            == Some(folder.as_str())
                                    })
                                    .map(|(i, _)| i)
                                    .collect();
                                sections.push((Some(folder.clone()), idxs));
                            }
                            let ungrouped: Vec<usize> = self
                                .destinations
                                .iter()
                                .enumerate()
                                .filter(|(_, d)| effective_folder(&self.folders, &d.config).is_none())
                                .map(|(i, _)| i)
                                .collect();
                            if !ungrouped.is_empty() {
                                sections.push((None, ungrouped));
                            }
                        }

                        for (section_folder, idxs) in &sections {
                            match section_folder {
                                Some(name) => {
                                    let section = egui::CollapsingHeader::new(name.clone())
                                        .id_salt(("folder_section", name.clone()))
                                        .default_open(true)
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                if self.renaming_folder.as_deref()
                                                    == Some(name.as_str())
                                                {
                                                    ui.add(
                                                        egui::TextEdit::singleline(
                                                            &mut self.rename_buffer,
                                                        )
                                                        .desired_width(120.0),
                                                    );
                                                    if ui.button("OK").clicked() {
                                                        folder_actions.push(
                                                            PendingFolderAction::Rename {
                                                                old: name.clone(),
                                                                new: self
                                                                    .rename_buffer
                                                                    .clone(),
                                                            },
                                                        );
                                                    }
                                                    if ui.button("Cancel").clicked() {
                                                        cancel_rename = true;
                                                    }
                                                } else {
                                                    if ui.button("Rename").clicked() {
                                                        self.renaming_folder =
                                                            Some(name.clone());
                                                        self.rename_buffer = name.clone();
                                                    }
                                                    if ui.button("Delete folder").clicked() {
                                                        folder_actions.push(
                                                            PendingFolderAction::Delete(
                                                                name.clone(),
                                                            ),
                                                        );
                                                    }
                                                    ui.separator();
                                                    if ui.button("Start all").clicked() {
                                                        folder_actions.push(
                                                            PendingFolderAction::StartAll(
                                                                name.clone(),
                                                            ),
                                                        );
                                                    }
                                                    if ui.button("Stop all").clicked() {
                                                        folder_actions.push(
                                                            PendingFolderAction::StopAll(
                                                                name.clone(),
                                                            ),
                                                        );
                                                    }
                                                }
                                            });
                                            ui.separator();
                                            self.show_destination_entries(
                                                ui,
                                                idxs,
                                                hovered_row_id,
                                                &mut config_dirty,
                                                &mut start_idx,
                                                &mut stop_idx,
                                                &mut remove_idx,
                                                &mut move_up_idx,
                                                &mut move_down_idx,
                                                &mut test_idx,
                                                &mut current_row_rects,
                                            );
                                        });
                                    let mut rect = section.header_response.rect;
                                    if let Some(body) = &section.body_response {
                                        rect = rect.union(body.rect);
                                    }
                                    if let Some(dragged_id) =
                                        section_drop(ui, rect, pointer_pos)
                                    {
                                        pending_drop = Some((dragged_id, Some(name.clone())));
                                    }
                                }
                                None => {
                                    if self.folders.is_empty() {
                                        self.show_destination_entries(
                                            ui,
                                            idxs,
                                            hovered_row_id,
                                            &mut config_dirty,
                                            &mut start_idx,
                                            &mut stop_idx,
                                            &mut remove_idx,
                                            &mut move_up_idx,
                                            &mut move_down_idx,
                                            &mut test_idx,
                                            &mut current_row_rects,
                                        );
                                    } else {
                                        let section = egui::CollapsingHeader::new("Ungrouped")
                                            .id_salt("ungrouped_section")
                                            .default_open(true)
                                            .show(ui, |ui| {
                                                self.show_destination_entries(
                                                    ui,
                                                    idxs,
                                                    hovered_row_id,
                                                    &mut config_dirty,
                                                    &mut start_idx,
                                                    &mut stop_idx,
                                                    &mut remove_idx,
                                                    &mut move_up_idx,
                                                    &mut move_down_idx,
                                                    &mut test_idx,
                                                    &mut current_row_rects,
                                                );
                                            });
                                        let mut rect = section.header_response.rect;
                                        if let Some(body) = &section.body_response {
                                            rect = rect.union(body.rect);
                                        }
                                        if let Some(dragged_id) =
                                            section_drop(ui, rect, pointer_pos)
                                        {
                                            pending_drop = Some((dragged_id, None));
                                        }
                                    }
                                }
                            }
                            ui.add_space(4.0);
                        }
                });
            });
        });

        self.last_row_rects = current_row_rects;

        for action in profile_actions {
            self.apply_profile_action(action);
        }
        if launch_manual {
            let args = self.vrchat_editor.args.clone();
            self.launch_vrchat_with(&args, "VRChat launch");
        }
        if stop_vrchat {
            self.launcher.stop(VRCHAT_ENTRY_ID, "VRChat", &self.logger);
        }
        if launch_default_profile {
            match self.vrchat_profiles.iter().position(|p| p.is_default) {
                Some(idx) => self.launch_profile(idx),
                None => self.logger.push(
                    "Launch default preset: no default preset is set, so nothing was launched",
                ),
            }
        }

        if let Some(idx) = start_idx {
            let entry = &self.destinations[idx];
            self.launcher
                .start(entry.id, &entry.config, self.listen_port, &self.logger);
        }
        if let Some(idx) = stop_idx {
            let entry = &self.destinations[idx];
            self.launcher
                .stop(entry.id, &entry.config.name, &self.logger);
        }
        if let Some(idx) = test_idx {
            let entry = &self.destinations[idx];
            crate::relay::send_test_packet(
                &entry.config.name,
                &entry.config.host,
                entry.config.port,
                &self.logger,
            );
        }
        if let Some(idx) = remove_idx {
            let entry = self.destinations.remove(idx);
            if self.launcher.is_running(entry.id) {
                self.launcher
                    .stop(entry.id, &entry.config.name, &self.logger);
            }
            // Keep the deleted app so "Undo delete" can restore it. A
            // second delete replaces the snapshot; the replaced app
            // can no longer be restored, so its profile references
            // end here, in the runtime lists too. Without this they
            // would linger until the next save pruned them, and a
            // new app handed the freed id in between would silently
            // join the replaced app's presets.
            if let Some((replaced, _)) =
                self.deleted_snapshot.replace((entry.config.clone(), idx))
            {
                prune_profile_app_id(&mut self.vrchat_profiles, &replaced.id);
            }
            config_dirty = true;
        }

        if undo_delete {
            if let Some((cfg, index)) = self.deleted_snapshot.take() {
                let id = self.alloc_id();
                let name = cfg.name.clone();
                restore_deleted(&mut self.destinations, cfg, index, id);
                self.logger.push(format!("[{name}] Restored deleted app"));
                config_dirty = true;
            }
        }

        // The index comes from this frame's render; a delete handled
        // above may have shrunk the list since, so look the entry up
        // instead of indexing directly.
        if let Some(id) = move_up_idx.and_then(|idx| self.destinations.get(idx).map(|e| e.id)) {
            if move_destination(&mut self.destinations, id, -1) {
                config_dirty = true;
            }
        }
        if let Some(id) = move_down_idx.and_then(|idx| self.destinations.get(idx).map(|e| e.id)) {
            if move_destination(&mut self.destinations, id, 1) {
                config_dirty = true;
            }
        }

        if cancel_rename {
            self.renaming_folder = None;
        }

        if select_all {
            for entry in &mut self.destinations {
                entry.selected = true;
            }
        }
        if clear_selection {
            for entry in &mut self.destinations {
                entry.selected = false;
            }
        }
        if start_selected {
            let mut count = 0;
            for id in selected_entry_ids(&self.destinations) {
                let was_running = self.launcher.is_running(id);
                self.apply_trigger_action(id, TriggerAction::Start, None);
                if !was_running && self.launcher.is_running(id) {
                    count += 1;
                }
            }
            self.logger.push(format!("Started {count} selected app(s)"));
        }
        if stop_selected {
            let mut count = 0;
            for id in selected_entry_ids(&self.destinations) {
                let was_running = self.launcher.is_running(id);
                self.apply_trigger_action(id, TriggerAction::Stop, None);
                if was_running && !self.launcher.is_running(id) {
                    count += 1;
                }
            }
            self.logger.push(format!("Stopped {count} selected app(s)"));
        }

        for action in folder_actions {
            match action {
                PendingFolderAction::Rename { old, new } => {
                    if new.trim() == old {
                        // Unchanged name: just leave edit mode, this is
                        // not a rejection.
                        if self.renaming_folder.as_deref() == Some(old.as_str()) {
                            self.renaming_folder = None;
                        }
                    } else if self.apply_folder_op(|cfg| cfg.rename_folder(&old, &new)) {
                        if self.renaming_folder.as_deref() == Some(old.as_str()) {
                            self.renaming_folder = None;
                        }
                        config_dirty = true;
                    } else {
                        // Stay in edit mode so the name can be fixed.
                        self.logger.push(format!(
                            "Folder rename rejected: \"{new}\" is empty or already used"
                        ));
                    }
                }
                PendingFolderAction::Delete(name) => {
                    if self.apply_folder_op(|cfg| cfg.remove_folder(&name)) {
                        if self.renaming_folder.as_deref() == Some(name.as_str()) {
                            self.renaming_folder = None;
                        }
                        config_dirty = true;
                    }
                }
                PendingFolderAction::StartAll(name) => {
                    let ids: Vec<u64> = self
                        .destinations
                        .iter()
                        .filter(|d| d.config.folder == name)
                        .map(|d| d.id)
                        .collect();
                    for id in ids {
                        self.apply_trigger_action(id, TriggerAction::Start, None);
                    }
                }
                PendingFolderAction::StopAll(name) => {
                    let ids: Vec<u64> = self
                        .destinations
                        .iter()
                        .filter(|d| d.config.folder == name)
                        .map(|d| d.id)
                        .collect();
                    for id in ids {
                        self.apply_trigger_action(id, TriggerAction::Stop, None);
                    }
                }
            }
        }

        if let Some((dragged_id, target)) = pending_drop {
            let folders_snapshot = self.folders.clone();
            if move_destination_to_folder(
                &mut self.destinations,
                &folders_snapshot,
                dragged_id,
                target.as_deref(),
            ) {
                config_dirty = true;
            }
        }

        if config_dirty {
            self.sync_relay_targets();
            self.mark_config_dirty();
        }

        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            let rects = self.last_row_rects.clone();
            self.handle_dropped_files(dropped, pointer_pos, &rects);
        }

        // If a change during this frame set the save deadline, make sure
        // a frame happens when it comes due.
        if let Some(deadline) = self.save_deadline {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Stop the relay explicitly so the OSCQuery goodbye goes out
        // here, not only when the controller drops after on_exit.
        self.relay.stop();
        if self.stop_apps_on_exit {
            self.launcher.stop_all(&self.logger);
        }
        if let Some(tray) = self.tray.take() {
            tray.shutdown();
        }
        // Do not lose changes still waiting out the save debounce.
        self.flush_config_save();
    }
}

/// The launch-option controls for one VrchatArgs, shared by the
/// custom setup and the preset editor. Every control maps to one
/// documented VRChat launch option (SPEC 2.8). Returns true when
/// anything changed. A numeric field whose text does not parse is
/// shown in red and named in a note below the controls: it is
/// ignored when the arguments are built, instead of the text and
/// the effective value diverging silently.
fn show_vrchat_args_editor(
    ui: &mut egui::Ui,
    editor: &mut VrchatArgsEditor,
    id_prefix: &str,
    osc_check: &OscCheckContext,
) -> bool {
    let mut changed = false;
    let invalid_color = egui::Color32::from_rgb(255, 110, 110);
    let field_color = |valid: bool| -> Option<egui::Color32> {
        if valid {
            None
        } else {
            Some(invalid_color)
        }
    };
    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.desktop_mode, "Desktop mode")
            .on_hover_text("Forces desktop mode (--no-vr)")
            .changed()
        {
            changed = true;
        }
        ui.separator();
        ui.label("FPS cap");
        let fps_color = field_color(opt_u32_text_valid(&editor.fps_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.fps_text)
                .desired_width(48.0)
                .hint_text("Default")
                .text_color_opt(fps_color),
        );
        let resp = resp.on_hover_text(
            "--fps=X overrides the FPS cap. 0 removes the cap in desktop mode. Blank uses VRChat's default (90 on desktop, the headset's refresh rate in VR)",
        );
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
        ui.separator();
        ui.label("Client profile");
        let profile_color = field_color(opt_u32_text_valid(&editor.profile_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.profile_text)
                .desired_width(32.0)
                .hint_text("0")
                .text_color_opt(profile_color),
        );
        let resp = resp.on_hover_text(
            "--profile=X launches with a different user profile, each with its own credentials. 0 is the default profile",
        );
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.osc_override, "Custom OSC ports")
            .on_hover_text(
                "--osc=inPort:outIP:outPort changes where VRChat listens for OSC and where it sends OSC to",
            )
            .changed()
        {
            changed = true;
        }
        ui.add_enabled_ui(editor.args.osc_override, |ui| {
            ui.label("VRChat receives on port");
            let osc_in_color = field_color(port_text_valid(&editor.osc_in_text));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut editor.osc_in_text)
                    .desired_width(56.0)
                    .text_color_opt(osc_in_color),
            );
            if resp.changed() {
                editor.sync_numbers();
                changed = true;
            }
            if resp.lost_focus() {
                // An unparsable port keeps the last value; show that
                // value again instead of the ignored text (the same
                // reformatting the listen port field does).
                editor.osc_in_text = editor.args.osc_in_port.to_string();
            }
            ui.label("VRChat sends to");
            if ui
                .add(
                    egui::TextEdit::singleline(&mut editor.args.osc_out_ip)
                        .desired_width(104.0),
                )
                .changed()
            {
                changed = true;
            }
            ui.label("port");
            let osc_out_color = field_color(port_text_valid(&editor.osc_out_text));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut editor.osc_out_text)
                    .desired_width(56.0)
                    .text_color_opt(osc_out_color),
            );
            if resp.changed() {
                editor.sync_numbers();
                changed = true;
            }
            if resp.lost_focus() {
                editor.osc_out_text = editor.args.osc_out_port.to_string();
            }
        });
    });

    ui.horizontal(|ui| {
        ui.label("Process priority");
        if priority_combo(ui, &format!("{id_prefix}_process_priority"), &mut editor.args.process_priority) {
            changed = true;
        }
        ui.separator();
        ui.label("Main thread priority");
        if priority_combo(
            ui,
            &format!("{id_prefix}_main_thread_priority"),
            &mut editor.args.main_thread_priority,
        ) {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.debug_gui, "Debug GUI")
            .on_hover_text("Enables the debug menu shortcuts (--enable-debug-gui)")
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(&mut editor.args.sdk_log_levels, "SDK log levels")
            .on_hover_text(
                "Enables a large amount of additional logging (--enable-sdk-log-levels). Logs get very large and performance may drop; do not leave it on",
            )
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(&mut editor.args.udon_debug_logging, "Udon debug logging")
            .on_hover_text(
                "Enables Udon heap and stack dumps (--enable-udon-debug-logging). Logs can get large in Udon worlds; do not leave it on",
            )
            .changed()
        {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label("MIDI device");
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.midi_device)
                .desired_width(150.0)
                .hint_text("Optional"),
        );
        let resp = resp.on_hover_text(
            "--midi=deviceName makes VRChat search for a connected MIDI device whose name contains this text (partial match, case-insensitive)",
        );
        if resp.changed() {
            changed = true;
        }
        ui.separator();
        if ui
            .checkbox(&mut editor.args.watch_worlds, "Watch worlds")
            .on_hover_text(
                "Watches the SDK world build folder and joins new local worlds automatically (--watch-worlds)",
            )
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(&mut editor.args.watch_avatars, "Watch avatars")
            .on_hover_text(
                "Watches the SDK test avatar folder and switches to updated test avatars automatically (--watch-avatars)",
            )
            .changed()
        {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label("Screen width");
        let width_color = field_color(opt_u32_text_valid(&editor.width_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.width_text)
                .desired_width(56.0)
                .hint_text("Default")
                .text_color_opt(width_color),
        );
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
        ui.label("Screen height");
        let height_color = field_color(opt_u32_text_valid(&editor.height_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.height_text)
                .desired_width(56.0)
                .hint_text("Default")
                .text_color_opt(height_color),
        );
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
        ui.label("Fullscreen");
        if fullscreen_combo(ui, &format!("{id_prefix}_fullscreen"), &mut editor.args.fullscreen) {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label("World");
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.world_link)
                .desired_width(430.0)
                .hint_text("vrchat://launch?id=wrld_... or a world ID"),
        );
        let resp = resp.on_hover_text(
            "Join this world on launch. A full vrchat://launch link is used as pasted; a bare world ID (wrld_...) is wrapped into one; a vrchat.com launch URL copied from the website is converted into one",
        );
        if resp.changed() {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label("Extra");
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.extra_args)
                .desired_width(430.0)
                .hint_text("Extra launch options (free text)"),
        );
        let resp = resp.on_hover_text(
            "Any other launch options, written out in full. Split the Windows way (double quotes group words), like app arguments",
        );
        if resp.changed() {
            changed = true;
        }
    });

    let invalid = editor.invalid_number_fields();
    if !invalid.is_empty() {
        ui.colored_label(
            invalid_color,
            format!(
                "Invalid number in {}: the field is ignored",
                invalid.join(", ")
            ),
        );
    }

    // With custom OSC ports, VRChat sends to the configured address;
    // unless that is this computer at the relay's listen port, the
    // relay receives nothing and the failure is silent. Say so here,
    // where the mismatch is being typed.
    if editor.args.osc_override {
        if let Some(local_ip) = osc_check.local_ip {
            let out_ip = editor.args.osc_out_ip.trim();
            if editor.args.osc_out_port != osc_check.listen_port
                || !points_at_local_host(out_ip, local_ip)
            {
                ui.colored_label(
                    egui::Color32::from_rgb(230, 170, 60),
                    format!(
                        "VRChat sends OSC to {out_ip}:{}, but the relay listens on port {}: the relay will receive nothing unless the send port matches the listen port and the address is this computer",
                        editor.args.osc_out_port, osc_check.listen_port
                    ),
                );
            }
        }
    }

    changed
}

fn priority_combo(ui: &mut egui::Ui, salt: &str, value: &mut Option<i32>) -> bool {
    let mut changed = false;
    let text = match value {
        None => "Default".to_string(),
        Some(v) => v.to_string(),
    };
    let resp = egui::ComboBox::from_id_salt(salt)
        .selected_text(text)
        .width(84.0)
        .show_ui(ui, |ui| {
            if ui.selectable_value(value, None, "Default").changed() {
                changed = true;
            }
            for v in -2..=2_i32 {
                if ui.selectable_value(value, Some(v), v.to_string()).changed() {
                    changed = true;
                }
            }
        });
    resp.response.on_hover_text(
        "Priority level from -2 (lowest) to 2 (highest). Setting priorities by hand can degrade performance or make the system unresponsive; leave at Default unless you know you need it",
    );
    changed
}

fn fullscreen_combo(ui: &mut egui::Ui, salt: &str, value: &mut Option<bool>) -> bool {
    let mut changed = false;
    let text = match value {
        None => "Default",
        Some(true) => "Fullscreen",
        Some(false) => "Windowed",
    };
    egui::ComboBox::from_id_salt(salt)
        .selected_text(text)
        .width(96.0)
        .show_ui(ui, |ui| {
            if ui.selectable_value(value, None, "Default").changed() {
                changed = true;
            }
            if ui.selectable_value(value, Some(true), "Fullscreen").changed() {
                changed = true;
            }
            if ui.selectable_value(value, Some(false), "Windowed").changed() {
                changed = true;
            }
        });
    changed
}

#[derive(Default)]
struct DestinationUiActions {
    changed: bool,
    start: bool,
    stop: bool,
    remove: bool,
    move_up: bool,
    move_down: bool,
    test_packet: bool,
}

/// Renders one destination row. Changes and button presses are reported
/// through the returned actions so the caller can act after the UI pass.
#[allow(clippy::too_many_arguments)]
fn show_destination(
    ui: &mut egui::Ui,
    entry: &mut DestinationEntry,
    folders: &[String],
    is_proc_running: bool,
    is_drop_hovered: bool,
    can_move_up: bool,
    can_move_down: bool,
) -> (DestinationUiActions, egui::Rect) {
    let mut actions = DestinationUiActions::default();

    let mut frame = egui::Frame::group(ui.style());
    if is_drop_hovered {
        frame = frame.stroke(egui::Stroke::new(
            2.0_f32,
            egui::Color32::from_rgb(90, 170, 255),
        ));
    }

    let resp = frame.show(ui, |ui| {
        // Fill the available width so the box grows and shrinks with the
        // window instead of staying at its content width.
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let use_osc = entry.config.use_osc;
            ui.checkbox(&mut entry.selected, "")
                .on_hover_text("Select for bulk start/stop");

            ui.label("Name");
            // The name field takes the space left over by the fixed-size
            // controls that follow it on this row.
            let tail_reserve = if use_osc { 710.0 } else { 532.0 };
            let name_width = (ui.available_width() - tail_reserve).max(120.0);
            if ui
                .add(egui::TextEdit::singleline(&mut entry.config.name).desired_width(name_width))
                .changed()
            {
                actions.changed = true;
            }

            if ui
                .checkbox(&mut entry.config.use_osc, "Use OSC")
                .on_hover_text("Include this app as an OSC relay destination")
                .changed()
            {
                actions.changed = true;
            }

            if use_osc {
                if ui
                    .checkbox(&mut entry.config.enabled, "Relay")
                    .on_hover_text("Enable/disable this app as a relay destination")
                    .changed()
                {
                    actions.changed = true;
                }
            }

            ui.add_enabled_ui(use_osc, |ui| {
                ui.label("Host");
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut entry.config.host)
                            .desired_width(110.0),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
            });

            ui.label("Port");
            let port_resp = ui.add_enabled(
                use_osc,
                egui::TextEdit::singleline(&mut entry.port_text).desired_width(56.0),
            );
            let port_resp = port_resp.on_hover_text(
                "The port this app receives OSC on. The relay sends forwarded packets here — this is the app's own port, not a VRChat port (VRChat sends to the listen port above and receives on 9000)",
            );
            if port_resp.changed() {
                if let Ok(p) = entry.port_text.trim().parse::<u16>() {
                    if p > 0 {
                        entry.config.port = p;
                        actions.changed = true;
                    }
                }
            }
            if port_resp.lost_focus() {
                entry.port_text = entry.config.port.to_string();
            }

            if use_osc {
                if ui
                    .button("Send test packet")
                    .on_hover_text(
                        "Send one OSC /ping packet to this app's host and port to check the address is reachable",
                    )
                    .clicked()
                {
                    actions.test_packet = true;
                }
            }

            ui.separator();

            if is_proc_running {
                ui.colored_label(egui::Color32::from_rgb(80, 200, 120), "Running");
                if ui.button("Stop").clicked() {
                    actions.stop = true;
                }
            } else {
                ui.colored_label(egui::Color32::GRAY, "Stopped");
                if ui.button("Start").clicked() {
                    actions.start = true;
                }
            }

            if ui.button("Remove").clicked() {
                actions.remove = true;
            }

            // Grip handle at the right end of the row. Only this area
            // starts a drag; the payload is the destination id.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(14.0, 20.0), egui::Sense::drag());
                response.dnd_set_drag_payload(entry.id);
                let response = response
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text("Drag to move to a folder");
                if response.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                let color = ui.visuals().weak_text_color();
                let painter = ui.painter();
                for dx in [-2.5_f32, 2.5] {
                    for dy in [-5.0_f32, 0.0, 5.0] {
                        let center = rect.center() + egui::vec2(dx, dy);
                        painter.circle_filled(center, 1.6, color);
                    }
                }
            });
        });

        ui.horizontal(|ui| {
            ui.label("File");
            // The path field takes the space left over by the Browse
            // button and the Args and Working Dir controls that follow
            // it on this row.
            let file_width = (ui.available_width() - 516.0).max(140.0);
            if ui
                .add(
                    egui::TextEdit::singleline(&mut entry.config.exe_path)
                        .desired_width(file_width)
                        .hint_text("file path (drop supported)"),
                )
                .changed()
            {
                actions.changed = true;
            }

            if ui
                .button("Browse")
                .on_hover_text("Pick a file to replace this app's file")
                .clicked()
            {
                if let Some(path) = pick_file_dialog() {
                    retarget_entry_file(entry, &path);
                    actions.changed = true;
                }
            }

            ui.label("Args");
            let args_resp = ui.add(
                egui::TextEdit::singleline(&mut entry.config.args_template)
                    .desired_width(170.0)
                    .hint_text("{RcvIp} {RcvPort}"),
            );
            let args_resp = args_resp.on_hover_text(
                "Placeholders replaced at launch: {RcvIp} and {RcvPort} are this app's OSC receive address, {SrcIp} and {SrcPort} are the relay's listen address, and {host} and {port} are legacy aliases of {RcvIp} and {RcvPort}",
            );
            if args_resp.changed() {
                actions.changed = true;
            }

            ui.label("Working Dir");
            if ui
                .add(
                    egui::TextEdit::singleline(&mut entry.working_dir_text)
                        .desired_width(150.0)
                        .hint_text("Optional"),
                )
                .changed()
            {
                let trimmed = entry.working_dir_text.trim();
                entry.config.working_dir = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                actions.changed = true;
            }
        });

        let summary = automation_summary(&entry.config);
        let header = if summary.is_empty() {
            // Name the feature while nothing is set yet, so the
            // collapsed section is not a bare "Automation".
            "Automation (auto start/stop on HMD, SteamVR and VRChat events)".to_string()
        } else {
            format!("Automation: {summary}")
        };
        let mut automation_changed = false;
        let mut move_up = false;
        let mut move_down = false;
        egui::CollapsingHeader::new(header)
            .id_salt((entry.id, "automation"))
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Order");
                    if ui
                        .add_enabled(can_move_up, egui::Button::new("Up"))
                        .on_hover_text("Move this app up in the list")
                        .clicked()
                    {
                        move_up = true;
                    }
                    if ui
                        .add_enabled(can_move_down, egui::Button::new("Down"))
                        .on_hover_text("Move this app down in the list")
                        .clicked()
                    {
                        move_down = true;
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut entry.config.start_on_launch, "Start on launch")
                        .on_hover_text("Start this app when VRC Ignition launches")
                        .changed()
                    {
                        automation_changed = true;
                    }
                });
                ui.add_space(2.0);
                egui::Grid::new((entry.id, "automation_grid"))
                    .num_columns(3)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("");
                        ui.label("On connect / start");
                        ui.label("On disconnect / stop");
                        ui.end_row();

                        ui.label("HMD");
                        if trigger_combo_cell(
                            ui,
                            (entry.id, "hmd_connect"),
                            &mut entry.config.on_hmd_connect,
                        ) {
                            automation_changed = true;
                        }
                        if trigger_combo_cell(
                            ui,
                            (entry.id, "hmd_disconnect"),
                            &mut entry.config.on_hmd_disconnect,
                        ) {
                            automation_changed = true;
                        }
                        ui.end_row();

                        ui.label("SteamVR");
                        if trigger_combo_cell(
                            ui,
                            (entry.id, "steamvr_start"),
                            &mut entry.config.on_steamvr_start,
                        ) {
                            automation_changed = true;
                        }
                        if trigger_combo_cell(
                            ui,
                            (entry.id, "steamvr_stop"),
                            &mut entry.config.on_steamvr_stop,
                        ) {
                            automation_changed = true;
                        }
                        ui.end_row();

                        ui.label("VRChat");
                        if trigger_combo_cell(
                            ui,
                            (entry.id, "vrchat_start"),
                            &mut entry.config.on_vrchat_start,
                        ) {
                            automation_changed = true;
                        }
                        if trigger_combo_cell(
                            ui,
                            (entry.id, "vrchat_stop"),
                            &mut entry.config.on_vrchat_stop,
                        ) {
                            automation_changed = true;
                        }
                        ui.end_row();
                    });
            });
        if automation_changed {
            actions.changed = true;
        }
        actions.move_up = move_up;
        actions.move_down = move_down;

        ui.horizontal(|ui| {
            ui.label("Folder");
            let mut selected =
                if !entry.config.folder.is_empty() && folders.iter().any(|f| f == &entry.config.folder) {
                    entry.config.folder.clone()
                } else {
                    String::new()
                };
            let selected_text = if selected.is_empty() {
                "Ungrouped".to_string()
            } else {
                selected.clone()
            };
            let mut picked = false;
            egui::ComboBox::from_id_salt((entry.id, "folder"))
                .selected_text(selected_text)
                .width(140.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_value(&mut selected, String::new(), "Ungrouped")
                        .changed()
                    {
                        picked = true;
                    }
                    for folder in folders {
                        if ui
                            .selectable_value(&mut selected, folder.clone(), folder.as_str())
                            .changed()
                        {
                            picked = true;
                        }
                    }
                });
            if picked {
                entry.config.folder = selected;
                actions.changed = true;
            }
        });
    });

    (actions, resp.response.rect)
}

fn trigger_combo_cell(
    ui: &mut egui::Ui,
    id_salt: (u64, &'static str),
    action: &mut TriggerAction,
) -> bool {
    let mut changed = false;
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(action.label())
        .width(72.0)
        .show_ui(ui, |ui| {
            for option in [
                TriggerAction::None,
                TriggerAction::Start,
                TriggerAction::Stop,
            ] {
                if ui
                    .selectable_value(action, option, option.label())
                    .changed()
                {
                    changed = true;
                }
            }
        });
    changed
}

/// Compact summary of the non-None trigger actions, shown in the
/// Automation header while the subsection is collapsed.
fn automation_summary(cfg: &DestinationConfig) -> String {
    let mut parts = Vec::new();
    if cfg.start_on_launch {
        parts.push("Start on launch".to_string());
    }
    for (label, action) in [
        ("HMD connect", cfg.on_hmd_connect),
        ("HMD disconnect", cfg.on_hmd_disconnect),
        ("SteamVR start", cfg.on_steamvr_start),
        ("SteamVR stop", cfg.on_steamvr_stop),
        ("VRChat start", cfg.on_vrchat_start),
        ("VRChat stop", cfg.on_vrchat_stop),
    ] {
        if action != TriggerAction::None {
            parts.push(format!("{label} {}", action.label()));
        }
    }
    parts.join(", ")
}

/// Drop handling for one folder section while a grip drag is in progress.
/// Highlights the section when the pointer is over it and returns the
/// dragged destination id on the frame the pointer is released over it.
fn section_drop(ui: &egui::Ui, rect: egui::Rect, pointer_pos: Option<egui::Pos2>) -> Option<u64> {
    let payload = egui::DragAndDrop::payload::<u64>(ui.ctx())?;
    let pos = pointer_pos?;
    if !rect.contains(pos) {
        return None;
    }
    ui.painter().rect_stroke(
        rect,
        4.0_f32,
        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(90, 170, 255)),
    );
    if ui.ctx().input(|i| i.pointer.any_released()) {
        Some(*payload)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_name_from_path_uses_file_stem() {
        assert_eq!(
            app_name_from_path(Path::new("C:/tools/My Tool.exe")),
            "My Tool"
        );
        assert_eq!(app_name_from_path(Path::new("/opt/apps/run.py")), "run");
        assert_eq!(
            app_name_from_path(Path::new("archive.tar.gz")),
            "archive.tar"
        );
        // No extension: the whole file name is the stem.
        assert_eq!(app_name_from_path(Path::new("launcher")), "launcher");
        // Trailing dot: stem still wins.
        assert_eq!(app_name_from_path(Path::new("tool.")), "tool");
    }

    #[test]
    fn untouched_name_covers_defaults_and_current_file_stem() {
        assert!(name_is_untouched("", "C:/tools/foo.exe"));
        assert!(name_is_untouched("  ", "C:/tools/foo.exe"));
        assert!(name_is_untouched("App", "C:/tools/foo.exe"));
        assert!(name_is_untouched("Destination", "C:/tools/foo.exe"));
        // The name still matches the file it points at.
        assert!(name_is_untouched("foo", "C:/tools/foo.exe"));
        assert!(name_is_untouched("My Tool", "C:/tools/My Tool.exe"));
        // A name the user typed, or one matching a different file.
        assert!(!name_is_untouched("Custom", "C:/tools/foo.exe"));
        assert!(!name_is_untouched("foo", "C:/tools/bar.exe"));
        // No current file: a non-default name cannot be a file stem.
        assert!(!name_is_untouched("foo", ""));
    }

    #[test]
    fn retarget_renames_untouched_entry_and_keeps_custom_name() {
        let mut entry = DestinationEntry::from_config(
            1,
            DestinationConfig {
                name: "foo".to_string(),
                exe_path: "C:/tools/foo.exe".to_string(),
                ..Default::default()
            },
        );
        retarget_entry_file(&mut entry, Path::new("C:/other/bar.py"));
        assert_eq!(entry.config.exe_path, "C:/other/bar.py");
        assert_eq!(entry.config.name, "bar");

        let mut entry = DestinationEntry::from_config(
            2,
            DestinationConfig {
                name: "My Launcher".to_string(),
                exe_path: "C:/tools/foo.exe".to_string(),
                ..Default::default()
            },
        );
        retarget_entry_file(&mut entry, Path::new("C:/other/bar.py"));
        assert_eq!(entry.config.exe_path, "C:/other/bar.py");
        assert_eq!(entry.config.name, "My Launcher");
    }

    #[test]
    fn destination_from_file_sets_name_path_and_defaults() {
        let cfg = destination_from_file(Path::new("C:/tools/My Tool.exe"), 9007);
        assert_eq!(cfg.name, "My Tool");
        assert_eq!(cfg.exe_path, "C:/tools/My Tool.exe");
        assert_eq!(cfg.port, 9007);
        assert!(!cfg.use_osc);
    }

    #[test]
    fn points_at_local_host_matches_relay_skip_test() {
        let lan = std::net::Ipv4Addr::new(192, 168, 1, 10);
        assert!(points_at_local_host("127.0.0.1", lan));
        assert!(points_at_local_host("localhost", lan));
        assert!(points_at_local_host("LOCALHOST", lan));
        assert!(points_at_local_host("0.0.0.0", lan));
        assert!(points_at_local_host("::1", lan));
        assert!(points_at_local_host("[::1]", lan));
        assert!(points_at_local_host("192.168.1.10", lan));
        assert!(!points_at_local_host("192.168.1.20", lan));
        assert!(!points_at_local_host("example.com", lan));
    }

    #[test]
    fn automation_summary_lists_only_set_actions() {
        let mut cfg = DestinationConfig::default();
        assert_eq!(automation_summary(&cfg), "");
        cfg.on_hmd_connect = TriggerAction::Start;
        cfg.on_steamvr_stop = TriggerAction::Start;
        assert_eq!(
            automation_summary(&cfg),
            "HMD connect Start, SteamVR stop Start"
        );
        cfg.start_on_launch = true;
        assert_eq!(
            automation_summary(&cfg),
            "Start on launch, HMD connect Start, SteamVR stop Start"
        );
        cfg.on_vrchat_start = TriggerAction::Start;
        cfg.on_vrchat_stop = TriggerAction::Stop;
        assert_eq!(
            automation_summary(&cfg),
            "Start on launch, HMD connect Start, SteamVR stop Start, VRChat start Start, VRChat stop Stop"
        );
    }
}

/// Whether a destination host refers to this machine: a loopback or
/// unspecified address, "localhost", or this machine's LAN address.
/// Mirrors the relay loop's local-host test for the fallback skip.
fn points_at_local_host(host: &str, local_ip: std::net::Ipv4Addr) -> bool {
    use std::net::IpAddr;
    let trimmed = host.trim().trim_matches(|c| c == '[' || c == ']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match trimmed.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified() || ip == IpAddr::V4(local_ip),
        Err(_) => false,
    }
}

/// Display name for an app registered from a file: the file stem, or the
/// full file name when the stem is empty.
fn app_name_from_path(path: &Path) -> String {
    if let Some(stem) = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return stem.to_string();
    }
    if let Some(name) = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    "App".to_string()
}

/// Whether an entry's name was left as the software set it, rather
/// than typed by the user: empty, a default name ("App", or the
/// pre-revision-7 "Destination"), or the stem of the file the entry
/// currently points at. Untouched names follow the file when it is
/// replaced; a name the user chose is kept.
fn name_is_untouched(name: &str, current_exe_path: &str) -> bool {
    let name = name.trim();
    if name.is_empty() || name == "App" || name == "Destination" {
        return true;
    }
    !current_exe_path.is_empty() && name == app_name_from_path(Path::new(current_exe_path))
}

/// Points an entry at a new file (file drop or the Browse button),
/// renaming it after the new file when its name is untouched.
fn retarget_entry_file(entry: &mut DestinationEntry, path: &Path) {
    if name_is_untouched(&entry.config.name, &entry.config.exe_path) {
        entry.config.name = app_name_from_path(path);
    }
    entry.config.exe_path = path.to_string_lossy().to_string();
}

/// A new entry for a picked or dropped file, named after the file.
fn destination_from_file(path: &Path, port: u16) -> DestinationConfig {
    DestinationConfig {
        name: app_name_from_path(path),
        exe_path: path.to_string_lossy().to_string(),
        port,
        ..Default::default()
    }
}

/// Native open-file dialog (all files). Windows only; returns None on
/// other platforms and when the user cancels.
#[cfg(windows)]
fn pick_file_dialog() -> Option<PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OPENFILENAMEW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST,
    };

    let mut buffer = vec![0u16; 32768];
    let filter: Vec<u16> = "All Files (*.*)\0*.*\0\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let len = buffer
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(buffer.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

#[cfg(not(windows))]
fn pick_file_dialog() -> Option<PathBuf> {
    None
}

fn setup_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\YuGothR.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
        r"C:\Windows\Fonts\BIZ-UDGothicR.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/fonts-japanese-gothic.ttf",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "jp_font".to_owned(),
                egui::FontData::from_owned(bytes).into(),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("jp_font".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("jp_font".to_owned());
            ctx.set_fonts(fonts);
            break;
        }
    }
}
