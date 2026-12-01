use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui;

use crate::config::{self, AppConfig, DestinationConfig, TriggerAction};
use crate::launcher::Launcher;
use crate::logger::Logger;
use crate::relay::{PortConflict, RelayController, RelayMode, RelayTarget, StartOutcome};
use crate::watcher::HmdWatcher;

struct DestinationEntry {
    id: u64,
    config: DestinationConfig,
    port_text: String,
    working_dir_text: String,
}

impl DestinationEntry {
    fn from_config(id: u64, config: DestinationConfig) -> Self {
        let port_text = config.port.to_string();
        let working_dir_text = config.working_dir.clone().unwrap_or_default();
        Self {
            id,
            config,
            port_text,
            working_dir_text,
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
    pending_conflict: Option<PortConflict>,
    fallback_ephemeral_port: Option<u16>,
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
        relay.update_targets(targets);

        let watcher = HmdWatcher::start(
            loaded.config.watch_interval_ms,
            logger.clone(),
            Some(cc.egui_ctx.clone()),
        );

        Self {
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
            pending_conflict: None,
            fallback_ephemeral_port: None,
        }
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

    fn sync_relay_targets(&self) {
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
            destinations: self.destinations.iter().map(|d| d.config.clone()).collect(),
        };
        if let Err(err) = config::save_config(&self.config_path, &cfg) {
            self.logger.push(err);
        }
    }

    fn destination_points_at_listen_port(&self, cfg: &DestinationConfig) -> bool {
        if !cfg.use_osc || cfg.port != self.listen_port {
            return false;
        }
        let host = cfg.host.trim();
        host == "127.0.0.1"
            || host.eq_ignore_ascii_case("localhost")
            || host == "0.0.0.0"
            || host == "::1"
    }

    fn start_relay_flow(&mut self) {
        match self.relay.start(self.listen_port) {
            StartOutcome::Started => {
                self.pending_conflict = None;
                self.fallback_ephemeral_port = None;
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
            StartOutcome::Failed => {}
        }
    }

    fn start_fallback_flow(&mut self) {
        match self.relay.start_fallback(self.listen_port) {
            Ok(ephemeral) => {
                self.fallback_ephemeral_port = Some(ephemeral);
                self.pending_conflict = None;
                let names: Vec<String> = self
                    .destinations
                    .iter()
                    .filter(|d| self.destination_points_at_listen_port(&d.config))
                    .map(|d| d.config.name.clone())
                    .collect();
                for name in names {
                    self.logger.push(format!(
                        "Destination {name} points at listen port {}; it is skipped while OSCQuery fallback is active (duplicate delivery)",
                        self.listen_port
                    ));
                }
            }
            Err(msg) => {
                self.logger.push(msg);
            }
        }
    }

    fn add_destination(&mut self, mut cfg: DestinationConfig) {
        if cfg.port == 0 {
            cfg.port = self.next_available_port();
        }
        let id = self.alloc_id();
        self.destinations.push(DestinationEntry::from_config(id, cfg));
        self.sync_relay_targets();
        self.save_current_config();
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
            let stem = path_stem_name(&path);

            if let Some(id) = target_id {
                if let Some(entry) = self.destinations.iter_mut().find(|d| d.id == id) {
                    entry.config.exe_path = path_str.clone();
                    if entry.config.name.trim().is_empty() || entry.config.name == "Destination" {
                        entry.config.name = stem;
                    }
                    self.logger.push(format!(
                        "[{}] Registered file: {path_str}",
                        entry.config.name
                    ));
                    changed = true;
                    continue;
                }
            }

            let cfg = DestinationConfig {
                name: stem.clone(),
                host: "127.0.0.1".to_string(),
                port: self.next_available_port(),
                enabled: true,
                exe_path: path_str.clone(),
                args_template: String::new(),
                working_dir: None,
                ..Default::default()
            };
            let id = self.alloc_id();
            self.destinations.push(DestinationEntry::from_config(id, cfg));
            self.logger
                .push(format!("[{stem}] Added file as destination: {path_str}"));
            changed = true;
        }

        if changed {
            self.sync_relay_targets();
            self.save_current_config();
        }
    }

    fn apply_trigger_action(&mut self, entry_id: u64, action: TriggerAction) {
        let Some(entry) = self.destinations.iter().find(|d| d.id == entry_id) else {
            return;
        };
        match action {
            TriggerAction::None => {}
            TriggerAction::Start => {
                if !self.launcher.is_running(entry.id) {
                    self.launcher
                        .start(entry.id, &entry.config, self.listen_port, &self.logger);
                }
            }
            TriggerAction::Stop => {
                if self.launcher.is_running(entry.id) {
                    self.launcher
                        .stop(entry.id, &entry.config.name, &self.logger);
                }
            }
        }
    }

    fn handle_trigger_transition(
        &mut self,
        was_active: bool,
        is_active: bool,
        on_rise: impl Fn(&DestinationConfig) -> TriggerAction,
        on_fall: impl Fn(&DestinationConfig) -> TriggerAction,
    ) {
        let action_of: &dyn Fn(&DestinationConfig) -> TriggerAction =
            if !was_active && is_active {
                &on_rise
            } else if was_active && !is_active {
                &on_fall
            } else {
                return;
            };
        let ids: Vec<u64> = self.destinations.iter().map(|d| d.id).collect();
        for id in ids {
            let Some(entry) = self.destinations.iter().find(|d| d.id == id) else {
                continue;
            };
            let action = action_of(&entry.config);
            self.apply_trigger_action(id, action);
        }
    }
}

impl eframe::App for OscRelayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.launcher.poll_exits(&self.logger);
        let hmd_status = self.watcher.status();

        self.handle_trigger_transition(
            self.last_hmd_connected,
            hmd_status.hmd_connected,
            |c| c.on_hmd_connect,
            |c| c.on_hmd_disconnect,
        );
        self.last_hmd_connected = hmd_status.hmd_connected;

        self.handle_trigger_transition(
            self.last_steamvr_running,
            hmd_status.steamvr_running,
            |c| c.on_steamvr_start,
            |c| c.on_steamvr_stop,
        );
        self.last_steamvr_running = hmd_status.steamvr_running;

        let is_relay_running = self.relay.is_running();
        let relay_mode = self.relay.mode();
        let discovery_stage = self.relay.discovery_stage();

        if is_relay_running || self.launcher.has_running() || self.pending_conflict.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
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

        egui::TopBottomPanel::top("top_controls").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Listen Port:");
                let port_resp = ui.add_enabled(
                    !is_relay_running,
                    egui::TextEdit::singleline(&mut self.listen_port_text).desired_width(64.0),
                );
                if port_resp.changed() {
                    if let Ok(p) = self.listen_port_text.trim().parse::<u16>() {
                        if p > 0 {
                            self.listen_port = p;
                            self.save_current_config();
                        }
                    }
                }
                if port_resp.lost_focus() {
                    self.listen_port_text = self.listen_port.to_string();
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
                    .checkbox(&mut self.auto_oscquery_fallback, "Auto OSCQuery fallback")
                    .on_hover_text(
                        "Start OSCQuery fallback without asking when the listen port is in use",
                    )
                    .changed()
                {
                    self.save_current_config();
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
                        "Listen port {} is in use by {owner_text}. VRChat will also send to that app. Use OSCQuery fallback instead?",
                        conflict.port
                    );
                    let has_port_destination = self
                        .destinations
                        .iter()
                        .any(|d| self.destination_points_at_listen_port(&d.config));
                    if has_port_destination {
                        text.push_str(&format!(
                            " Note: destination(s) on port {} will be skipped in fallback mode.",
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
                    });
                });
                ui.separator();

                let lines = self.logger.snapshot();
                ui.push_id("log_scroll", |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &lines {
                                ui.monospace(line);
                            }
                        });
                });
            });

        let mut config_dirty = false;
        let mut remove_idx: Option<usize> = None;
        let mut start_idx: Option<usize> = None;
        let mut stop_idx: Option<usize> = None;
        let mut current_row_rects = Vec::with_capacity(self.destinations.len());

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Destinations");
                if ui.button("+ Add").clicked() {
                    self.add_destination(DestinationConfig {
                        port: self.next_available_port(),
                        ..Default::default()
                    });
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
            ui.separator();

            ui.push_id("dest_scroll", |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.destinations.is_empty() {
                            ui.add_space(12.0);
                            ui.label(
                                egui::RichText::new(
                                    "No destinations. Click \"+ Add\" or drop a file.",
                                )
                                .weak(),
                            );
                            return;
                        }

                        for (idx, entry) in self.destinations.iter_mut().enumerate() {
                            let is_proc_running = self.launcher.is_running(entry.id);
                            let is_drop_hovered = hovered_row_id == Some(entry.id);

                            let mut frame = egui::Frame::group(ui.style());
                            if is_drop_hovered {
                                frame = frame.stroke(egui::Stroke::new(
                                    2.0_f32,
                                    egui::Color32::from_rgb(90, 170, 255),
                                ));
                            }

                            let resp = frame.show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let use_osc = entry.config.use_osc;
                                    if ui
                                        .add_enabled(
                                            use_osc,
                                            egui::Checkbox::new(&mut entry.config.enabled, ""),
                                        )
                                        .on_hover_text("Enable/disable relay")
                                        .changed()
                                    {
                                        config_dirty = true;
                                    }

                                    ui.label("Name");
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(&mut entry.config.name)
                                                .desired_width(120.0),
                                        )
                                        .changed()
                                    {
                                        config_dirty = true;
                                    }

                                    if ui
                                        .checkbox(&mut entry.config.use_osc, "Use OSC")
                                        .on_hover_text(
                                            "Include this app as an OSC relay destination",
                                        )
                                        .changed()
                                    {
                                        config_dirty = true;
                                    }

                                    ui.add_enabled_ui(use_osc, |ui| {
                                        ui.label("Host");
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(
                                                    &mut entry.config.host,
                                                )
                                                .desired_width(110.0),
                                            )
                                            .changed()
                                        {
                                            config_dirty = true;
                                        }
                                    });

                                    ui.label("Port");
                                    let port_resp = ui.add_enabled(
                                        use_osc,
                                        egui::TextEdit::singleline(&mut entry.port_text)
                                            .desired_width(56.0),
                                    );
                                    if port_resp.changed() {
                                        if let Ok(p) = entry.port_text.trim().parse::<u16>() {
                                            if p > 0 {
                                                entry.config.port = p;
                                                config_dirty = true;
                                            }
                                        }
                                    }
                                    if port_resp.lost_focus() {
                                        entry.port_text = entry.config.port.to_string();
                                    }

                                    ui.separator();

                                    if is_proc_running {
                                        ui.colored_label(
                                            egui::Color32::from_rgb(80, 200, 120),
                                            "Running",
                                        );
                                        if ui.button("Stop").clicked() {
                                            stop_idx = Some(idx);
                                        }
                                    } else {
                                        ui.colored_label(egui::Color32::GRAY, "Stopped");
                                        if ui.button("Start").clicked() {
                                            start_idx = Some(idx);
                                        }
                                    }

                                    if ui.button("Remove").clicked() {
                                        remove_idx = Some(idx);
                                    }
                                });

                                ui.horizontal(|ui| {
                                    ui.label("File");
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(&mut entry.config.exe_path)
                                                .desired_width(240.0)
                                                .hint_text("file path (drop supported)"),
                                        )
                                        .changed()
                                    {
                                        config_dirty = true;
                                    }

                                    ui.label("Args");
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(
                                                &mut entry.config.args_template,
                                            )
                                            .desired_width(170.0)
                                            .hint_text("{host} {port} {RcvIp} {RcvPort} {SrcIp} {SrcPort}"),
                                        )
                                        .changed()
                                    {
                                        config_dirty = true;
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
                                        config_dirty = true;
                                    }
                                });

                                ui.horizontal_wrapped(|ui| {
                                    if trigger_combo(
                                        ui,
                                        (entry.id, "hmd_connect"),
                                        "HMD connect",
                                        &mut entry.config.on_hmd_connect,
                                    ) {
                                        config_dirty = true;
                                    }
                                    if trigger_combo(
                                        ui,
                                        (entry.id, "hmd_disconnect"),
                                        "HMD disconnect",
                                        &mut entry.config.on_hmd_disconnect,
                                    ) {
                                        config_dirty = true;
                                    }
                                    if trigger_combo(
                                        ui,
                                        (entry.id, "steamvr_start"),
                                        "SteamVR start",
                                        &mut entry.config.on_steamvr_start,
                                    ) {
                                        config_dirty = true;
                                    }
                                    if trigger_combo(
                                        ui,
                                        (entry.id, "steamvr_stop"),
                                        "SteamVR stop",
                                        &mut entry.config.on_steamvr_stop,
                                    ) {
                                        config_dirty = true;
                                    }
                                });
                            });

                            current_row_rects.push((entry.id, resp.response.rect));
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
        if let Some(idx) = remove_idx {
            let entry = self.destinations.remove(idx);
            if self.launcher.is_running(entry.id) {
                self.launcher
                    .stop(entry.id, &entry.config.name, &self.logger);
            }
            config_dirty = true;
        }

        if config_dirty {
            self.sync_relay_targets();
            self.save_current_config();
        }

        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            let rects = self.last_row_rects.clone();
            self.handle_dropped_files(dropped, pointer_pos, &rects);
        }
    }
}

fn trigger_combo(
    ui: &mut egui::Ui,
    id_salt: (u64, &'static str),
    label: &str,
    action: &mut TriggerAction,
) -> bool {
    ui.label(label);
    let mut changed = false;
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(action.label())
        .width(64.0)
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

fn path_stem_name(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("App")
        .to_string()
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
