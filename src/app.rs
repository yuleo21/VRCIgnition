use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::app_state::{
    effective_folder, move_destination, move_destination_to_folder, restore_deleted,
    selected_entry_ids, start_on_launch_ids,
};
use crate::config::{self, AppConfig, DestinationConfig, TriggerAction};
use crate::launcher::Launcher;
use crate::logger::Logger;
use crate::platform;
use crate::relay::{PortConflict, RelayController, RelayMode, RelayTarget, StartOutcome};
use crate::tray::TrayIcon;
use crate::watcher::{HmdStatus, HmdWatcher};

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
}

enum PendingFolderAction {
    Rename { old: String, new: String },
    Delete(String),
    StartAll(String),
    StopAll(String),
}

impl OscRelayApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_fonts(&cc.egui_ctx);

        let logger = Logger::new();
        logger.set_egui_ctx(cc.egui_ctx.clone());

        let loaded = config::load_config();
        if let Some(warning) = loaded.warning {
            logger.push(warning);
        }

        let auto_oscquery_fallback = loaded.config.auto_oscquery_fallback;
        let advertised_address_override = loaded.config.advertised_address_override.clone();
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
            synced_target_keys,
            tray_hide_notice_logged: false,
            relay_start_mark: None,
            relay_rx_hint_done: false,
        };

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

    fn save_current_config(&self) {
        let cfg = AppConfig {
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
        };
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
        let mut cfg = AppConfig {
            listen_port: self.listen_port,
            watch_interval_ms: self.watch_interval_ms,
            auto_oscquery_fallback: self.auto_oscquery_fallback,
            advertised_address_override: self.advertised_address_override.clone(),
            auto_start_relay: self.auto_start_relay,
            stop_apps_on_exit: self.stop_apps_on_exit,
            start_on_login: self.start_on_login,
            minimize_to_tray: self.minimize_to_tray,
            folders: std::mem::take(&mut self.folders),
            destinations: self.destinations.iter().map(|d| d.config.clone()).collect(),
        };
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

    /// The address the OSCQuery fallback advertises: the override
    /// when it parses as IPv4, otherwise the automatic one. Silent;
    /// the fallback start logs an invalid override once.
    fn effective_advertised_ip(&self) -> std::net::Ipv4Addr {
        crate::oscquery::resolve_advertised(&self.advertised_address_override).ip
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
        match self.relay.start(self.listen_port) {
            StartOutcome::Started => {
                self.pending_conflict = None;
                self.fallback_ephemeral_port = None;
                self.log_no_relay_targets_hint();
            }
            StartOutcome::PortInUse(conflict) => {
                if conflict.owner_is_self {
                    self.logger.push(
                        "Listen port is held by another VRC Tool Switcher instance; not starting OSCQuery fallback",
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
                        "Relay auto-start skipped: listen port is held by another VRC Tool Switcher instance",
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
        let id = self.alloc_id();
        self.destinations.push(DestinationEntry::from_config(id, cfg));
        self.sync_relay_targets();
        self.mark_config_dirty();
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
                    });
                });

            ui.horizontal(|ui| {
                if ui
                    .checkbox(
                        &mut self.stop_apps_on_exit,
                        "Stop launched apps when VRC Tool Switcher exits",
                    )
                    .on_hover_text(
                        "Stop every app this launcher started when the app itself exits. Off: launched apps keep running",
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
                            "Register VRC Tool Switcher in the per-user Run key so it starts when you sign in",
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
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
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
            // second delete replaces the snapshot.
            self.deleted_snapshot = Some((entry.config.clone(), idx));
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
            "Automation (auto start/stop on HMD and SteamVR events)".to_string()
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
                        .on_hover_text("Start this app when VRC Tool Switcher launches")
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
