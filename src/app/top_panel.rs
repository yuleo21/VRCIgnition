//! The side card column's blocks (relay, settings, update)
//! and the log panel, drawn as OscRelayApp methods.

use super::*;

impl OscRelayApp {
    /// The left-hand card column of the two-column layout:
    /// the update banner when one is showing, the status row,
    /// then the VRChat controls, the relay, the launch presets
    /// and the settings, each in a card with the same titled
    /// heading.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn show_side_cards(
        &mut self,
        ui: &mut egui::Ui,
        hmd_status: &HmdStatus,
        config_dirty: &mut bool,
        profile_actions: &mut Vec<PendingProfileAction>,
        launch_manual: &mut bool,
        stop_vrchat: &mut bool,
        stop_vrchat_instance: &mut Option<u64>,
        show_vrchat_instance: &mut Option<u64>,
        launch_default_profile: &mut bool,
    ) {
        if self.update_banner_visible() {
            card(ui, None, |ui| {
                self.show_update_banner(ui);
            });
        }
        card(ui, None, |ui| {
            self.show_status_row(ui, hmd_status);
        });
        card(ui, Some("VRChat"), |ui| {
            self.show_vrchat_controls(
                ui,
                config_dirty,
                launch_manual,
                stop_vrchat,
                stop_vrchat_instance,
                show_vrchat_instance,
                launch_default_profile,
                profile_actions,
            );
        });
        card(ui, Some(i18n::t("card.relay")), |ui| {
            self.show_relay_controls(ui);
            self.show_conflict_banner(ui);
        });
        card(ui, Some(i18n::t("preset.title")), |ui| {
            self.show_launch_presets(ui, profile_actions);
        });
        card(ui, Some(i18n::t("card.settings")), |ui| {
            self.show_settings_controls(ui);
            self.show_update_controls(ui);
            self.show_quit_row(ui);
        });
    }

    /// Whether the update banner has anything to show, so
    /// the column only draws its card then.
    fn update_banner_visible(&self) -> bool {
        match &self.update_state {
            UpdateState::Available(info) => info.version != self.config.dismissed_update_version,
            UpdateState::Downloading { .. } | UpdateState::Launching => true,
            _ => false,
        }
    }

    /// The status row at the top of the side column: VRChat,
    /// SteamVR and HMD state in one place, in the order the
    /// automation events name them.
    fn show_status_row(&mut self, ui: &mut egui::Ui, hmd_status: &HmdStatus) {
        let tracked = self.launcher.vrchat_tracked();
        let stopping = self.launcher.vrchat_stopping();
        // While an instance is still starting (or queued), the
        // row says so: the watcher does not see VRChat as
        // running yet, and a plain not-running state would
        // contradict the instance block in the VRChat card.
        let any_starting = self
            .launcher
            .vrchat_instances()
            .iter()
            .any(|i| i.state == crate::launcher::VrchatInstanceState::Starting);
        let any_queued = !self.launcher.vrchat_deferred_launches().is_empty();
        ui.horizontal_wrapped(|ui| {
            ui.label("VRChat");
            if stopping {
                status_label(ui, Status::Stopping, i18n::t("common.stopping"));
            } else if hmd_status.vrchat_running {
                status_label(ui, Status::Running, i18n::t("common.running"));
                if !tracked {
                    ui.label(egui::RichText::new(i18n::t("vrchat.not_tracked")).weak());
                }
            } else if any_starting {
                status_label(ui, Status::Accent, i18n::t("vrchat.instance_starting"));
            } else if any_queued {
                status_label(ui, Status::Accent, i18n::t("vrchat.instance_queued"));
            } else {
                status_label(ui, Status::NotRunning, i18n::t("common.not_running"));
            }
            ui.separator();
            ui.label("SteamVR");
            if hmd_status.steamvr_running {
                status_label(ui, Status::Running, i18n::t("common.running"));
            } else {
                status_label(ui, Status::NotRunning, i18n::t("common.not_running"));
            }
            ui.separator();
            ui.label(i18n::t("top.hmd"));
            if hmd_status.hmd_connected {
                let text = match hmd_status.method {
                    Some(method) => {
                        i18n::tf("top.connected_method", &[("method", &method.to_string())])
                    }
                    None => i18n::t("common.connected").to_string(),
                };
                status_label(ui, Status::Connected, text);
            } else {
                status_label(ui, Status::NotConnected, i18n::t("common.not_connected"));
            }
        });
    }

    /// The relay block, stacked in short lines: the listen
    /// port with the start/stop button and state, then the
    /// packet counters. VRChat, SteamVR and HMD state live in
    /// the status row at the column's top.
    fn show_relay_controls(&mut self, ui: &mut egui::Ui) {
        let is_relay_running = self.relay.is_running();
        let relay_mode = self.relay.mode();
        let discovery_stage = self.relay.discovery_stage();

        ui.horizontal(|ui| {
            ui.label(i18n::t("top.listen_port"));
            let port_color = invalid_field_color(
                ui.visuals().dark_mode,
                port_text_valid(&self.listen_port_text),
            );
            let port_resp = ui.add_enabled(
                !is_relay_running,
                egui::TextEdit::singleline(&mut self.listen_port_text)
                    .desired_width(64.0)
                    .text_color_opt(port_color),
            );
            let port_resp = port_resp
                .on_hover_text(i18n::t("top.listen_port_hover"))
                .on_disabled_hover_text(i18n::t("top.listen_port_disabled_hover"));
            if port_resp.changed() {
                let normalized = crate::normalize_fullwidth_digits(&self.listen_port_text);
                if normalized != self.listen_port_text {
                    self.listen_port_text = normalized;
                }
                if let Ok(p) = self.listen_port_text.trim().parse::<u16>() {
                    if p > 0 {
                        self.config.listen_port = p;
                        self.mark_config_dirty();
                    }
                }
            }
            if port_resp.lost_focus() {
                // The text is not restored to the saved value:
                // invalid input stays in the field with its note
                // under it until it is fixed (only a valid value
                // is saved). The stale-port hint below is about
                // the saved value, so it still runs here.
                if let Some(hint) = config::stale_listen_port_hint(self.config.listen_port) {
                    self.logger.push(hint);
                }
            }

            if is_relay_running {
                if ui.button(i18n::t("top.stop_relay")).clicked() {
                    self.relay.stop();
                    self.fallback_ephemeral_port = None;
                }
                if relay_mode == Some(RelayMode::OscQueryFallback) {
                    let ephemeral = self
                        .fallback_ephemeral_port
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "?".to_string());
                    status_label(
                        ui,
                        Status::Running,
                        i18n::tf("top.running_fallback", &[("port", &ephemeral)]),
                    );
                } else {
                    status_label(ui, Status::Running, i18n::t("common.running"));
                }
            } else {
                // Starting with invalid port text would bind the
                // previously saved port while the field shows
                // something else; the button waits for a valid
                // value instead.
                let port_ok = port_text_valid(&self.listen_port_text);
                if ui
                    .add_enabled(port_ok, egui::Button::new(i18n::t("top.start_relay")))
                    .on_disabled_hover_text(i18n::t("common.port_invalid"))
                    .clicked()
                {
                    self.start_relay_flow();
                }
                status_label(ui, Status::Stopped, i18n::t("common.stopped"));
            }
        });

        // While the listen port text does not parse, say so
        // in words under the field, like the app rows do.
        if !port_text_valid(&self.listen_port_text) {
            ui.label(
                egui::RichText::new(i18n::t("common.port_invalid"))
                    .color(status_color(ui, Status::Error))
                    .small(),
            );
        }

        if is_relay_running && relay_mode == Some(RelayMode::OscQueryFallback) {
            ui.horizontal(|ui| {
                if let Some(stage) = discovery_stage {
                    ui.label(stage.to_string());
                }
                if ui.button(i18n::t("top.retry_fixed_port")).clicked() {
                    self.relay.stop();
                    self.fallback_ephemeral_port = None;
                    self.start_relay_flow();
                }
            });
        }

        ui.horizontal(|ui| {
            ui.label(i18n::tf(
                "top.rx",
                &[("count", &self.relay.stats().rx().to_string())],
            ));
            ui.label(i18n::tf(
                "top.tx",
                &[("count", &self.relay.stats().tx().to_string())],
            ));
        });

        // The port relationship in one line, with the
        // current numbers: the hovers used to be the only
        // place that explained which port is whose. In
        // fallback mode the receive side is the ephemeral
        // port the fallback actually bound — VRChat sends
        // there, not to the configured listen port, which
        // another process holds — so the line names that
        // port as the automatic one instead.
        let mut target_ports: Vec<u16> = self
            .destinations
            .iter()
            .filter(|d| d.config.enabled)
            .map(|d| d.config.port)
            .collect();
        target_ports.sort_unstable();
        // Ports more than one target app shares, counted
        // before the list is deduplicated for the flow line:
        // packets sent to a shared port reach every app on
        // it, which the deduplicated list alone would hide.
        let mut shared_ports: Vec<(u16, usize)> = Vec::new();
        {
            let mut rest = target_ports.as_slice();
            while let Some((&port, tail)) = rest.split_first() {
                let count = 1 + tail.iter().take_while(|&&p| p == port).count();
                if count > 1 {
                    shared_ports.push((port, count));
                }
                rest = &tail[count - 1..];
            }
        }
        target_ports.dedup();
        let targets = if target_ports.is_empty() {
            i18n::t("common.none").to_string()
        } else {
            target_ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let flow_text = if is_relay_running && relay_mode == Some(RelayMode::OscQueryFallback) {
            let ephemeral = self
                .fallback_ephemeral_port
                .map(|p| p.to_string())
                .unwrap_or_else(|| "?".to_string());
            i18n::tf(
                "top.flow_fallback",
                &[("port", &ephemeral), ("targets", &targets)],
            )
        } else {
            i18n::tf(
                "top.flow",
                &[
                    ("listen", &self.config.listen_port.to_string()),
                    ("targets", &targets),
                ],
            )
        };
        ui.label(egui::RichText::new(flow_text).weak());
        for (port, count) in &shared_ports {
            ui.label(
                egui::RichText::new(i18n::tf(
                    "top.flow_duplicate",
                    &[("port", &port.to_string()), ("count", &count.to_string())],
                ))
                .color(status_color(ui, Status::Warning)),
            );
        }

        // States the user can act on, which used to exist
        // only as log lines: while any of these holds, the
        // relay is running but nothing can arrive, or no app
        // below can receive it. They sit in the card, where
        // the user is already looking, and clear themselves
        // once the state changes.
        if is_relay_running {
            let warn = status_color(ui, Status::Warning);
            let no_packets = self.relay_start_mark.is_some_and(|(started, mark_rx)| {
                started.elapsed() >= std::time::Duration::from_secs(30)
                    && self.relay.stats().rx() == mark_rx
            });
            if no_packets {
                ui.colored_label(warn, i18n::t("top.no_packets_hint"));
            }
            let has_target = self.destinations.iter().any(|d| d.config.enabled);
            if !has_target {
                ui.colored_label(warn, i18n::t("top.no_targets_hint"));
            }
        }
        if self.config.listen_port == 9000 {
            ui.colored_label(
                status_color(ui, Status::Warning),
                i18n::t("top.stale_port_hint"),
            );
        }
    }

    /// The settings rows: the relay auto-start toggle, the UI
    /// language, the advanced block, the exit, login, and tray
    /// toggles, and the config file path.
    fn show_settings_controls(&mut self, ui: &mut egui::Ui) {
        // The card's contents are grouped by nature: first
        // the behavior the user steers day to day, then the
        // set-once details. The update controls and the Quit
        // button follow in their own functions.
        ui.label(egui::RichText::new(i18n::t("settings.group_operation")).strong());
        ui.horizontal(|ui| {
            if ui
                .checkbox(
                    &mut self.config.auto_start_relay,
                    i18n::t("settings.auto_start_relay"),
                )
                .changed()
            {
                self.mark_config_dirty();
            }
        });

        // One toggle per line: the four used to share one
        // horizontal run, which set the card's natural width.
        ui.horizontal(|ui| {
            if ui
                .checkbox(
                    &mut self.config.stop_apps_on_exit,
                    i18n::t("settings.stop_on_exit"),
                )
                .on_hover_text(i18n::t("settings.stop_on_exit_hover"))
                .changed()
            {
                self.mark_config_dirty();
            }
        });
        #[cfg(windows)]
        {
            ui.horizontal(|ui| {
                let login_resp = ui
                    .checkbox(
                        &mut self.config.start_on_login,
                        i18n::t("settings.start_on_login"),
                    )
                    .on_hover_text(i18n::t("settings.start_on_login_hover"));
                if login_resp.changed() {
                    match platform::set_start_on_login(
                        self.config.start_on_login,
                        self.config.start_headless_on_login,
                    ) {
                        Ok(()) => {
                            self.logger.push(if self.config.start_on_login {
                                i18n::t("log.app.login_registered")
                            } else {
                                i18n::t("log.app.login_removed")
                            });
                            self.mark_config_dirty();
                        }
                        Err(err) => {
                            // The registry does not match the checkbox;
                            // put the flag back so the UI stays true.
                            self.config.start_on_login = !self.config.start_on_login;
                            self.logger
                                .push(i18n::tf("log.app.login_failed", &[("error", &err)]));
                        }
                    }
                }
            });
            // Indented under start-on-login, its parent, so
            // the relation shows without the hover text.
            ui.horizontal(|ui| {
                ui.add_space(18.0);
                // A sub-option of start-on-login: operable only
                // while that setting is on. The stored value is
                // kept while it is off; it just has no effect.
                let headless_login_resp = ui
                    .add_enabled(
                        self.config.start_on_login,
                        egui::Checkbox::new(
                            &mut self.config.start_headless_on_login,
                            i18n::t("settings.start_headless_on_login"),
                        ),
                    )
                    .on_hover_text(i18n::t("settings.start_headless_on_login_hover"))
                    .on_disabled_hover_text(i18n::t(
                        "settings.start_headless_on_login_disabled_hover",
                    ));
                if headless_login_resp.changed() {
                    // Start-on-login is on here (the checkbox is
                    // disabled otherwise), so this re-registers
                    // the logon task with the new command at once.
                    match platform::set_start_on_login(true, self.config.start_headless_on_login) {
                        Ok(()) => {
                            self.logger.push(i18n::t("log.app.login_headless_changed"));
                            self.mark_config_dirty();
                        }
                        Err(err) => {
                            self.config.start_headless_on_login =
                                !self.config.start_headless_on_login;
                            self.logger
                                .push(i18n::tf("log.app.login_failed", &[("error", &err)]));
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                let tray_resp = ui
                    .checkbox(
                        &mut self.config.minimize_to_tray,
                        i18n::t("settings.minimize_to_tray"),
                    )
                    .on_hover_text(i18n::t("settings.minimize_to_tray_hover"));
                if tray_resp.changed() {
                    self.mark_config_dirty();
                    if self.config.minimize_to_tray {
                        if self.tray.is_none() {
                            self.tray = TrayIcon::spawn(
                                Some(ui.ctx().clone()),
                                Arc::clone(&self.tray_channel),
                                self.logger.clone(),
                            );
                            if self.tray.is_none() {
                                self.logger.push(i18n::t("log.app.tray_create_failed"));
                            }
                        }
                    } else if let Some(tray) = self.tray.take() {
                        tray.shutdown();
                    }
                }
            });
        }

        ui.label(egui::RichText::new(i18n::t("settings.group_setup")).strong());
        // The UI language (SPEC 2.12): Auto follows the
        // system, the other two fix the language. The change
        // applies immediately and is persisted as the
        // setting itself ("auto" / "en" / "ja"). The two
        // fixed options are language names in their own
        // script, not localized text, so the selector stays
        // readable in either UI language.
        ui.horizontal(|ui| {
            ui.label(i18n::t("settings.language"));
            let current = match self.config.ui_language.as_str() {
                "en" => "en",
                "ja" => "ja",
                _ => "auto",
            };
            let mut selected = current;
            egui::ComboBox::from_id_salt("ui_language_selector")
                .selected_text(match current {
                    "en" => "English",
                    "ja" => "日本語",
                    _ => i18n::t("settings.language_auto"),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut selected, "auto", i18n::t("settings.language_auto"));
                    ui.selectable_value(&mut selected, "en", "English");
                    ui.selectable_value(&mut selected, "ja", "日本語");
                });
            if selected != current {
                self.config.ui_language = selected.to_string();
                let resolved =
                    i18n::resolve_language(Some(selected), None, platform::os_is_japanese());
                i18n::set_language(resolved);
                self.mark_config_dirty();
            }
        });

        egui::CollapsingHeader::new(i18n::t("settings.advanced"))
            .id_salt("advanced_settings")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut self.config.auto_oscquery_fallback,
                            i18n::t("settings.auto_fallback"),
                        )
                        .on_hover_text(i18n::t("settings.auto_fallback_hover"))
                        .changed()
                    {
                        self.mark_config_dirty();
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut self.config.show_debug_log,
                            i18n::t("settings.debug_log"),
                        )
                        .on_hover_text(i18n::t("settings.debug_log_hover"))
                        .changed()
                    {
                        self.mark_config_dirty();
                    }
                });
                ui.label(i18n::t("settings.advertised_override"));
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.config.advertised_address_override)
                            .desired_width(120.0)
                            .hint_text(i18n::t("settings.advertised_override_hint")),
                    );
                    let resp = resp.on_hover_text(i18n::t("settings.advertised_override_hover"));
                    if resp.changed() {
                        self.mark_config_dirty();
                    }
                    if resp.lost_focus() {
                        self.refresh_advertised_ip();
                    }
                });
            });

        // The config path is long; it gets its own line, with
        // the open-folder button under it.
        ui.label(
            egui::RichText::new(i18n::tf(
                "settings.config_path",
                &[("path", &self.config_path.display().to_string())],
            ))
            .weak()
            .small(),
        );
        #[cfg(windows)]
        ui.horizontal(|ui| {
            if ui
                .button(i18n::t("settings.open_folder"))
                .on_hover_text(i18n::t("settings.open_folder_hover"))
                .clicked()
            {
                if let Err(err) = platform::open_folder_of(&self.config_path) {
                    self.logger.push(err);
                }
            }
        });
    }

    /// The version lines with the manual update check and
    /// the auto-check toggle. (The update banner itself is
    /// show_update_banner, at the card's top.)
    fn show_update_controls(&mut self, ui: &mut egui::Ui) {
        // Version and the manual update check (SPEC 2.11).
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(i18n::tf(
                    "settings.version",
                    &[("version", env!("CARGO_PKG_VERSION"))],
                ))
                .weak()
                .small(),
            );
            let checking = matches!(
                self.update_state,
                UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Launching
            );
            if ui
                .add_enabled(!checking, egui::Button::new(i18n::t("update.check_button")))
                .on_hover_text(i18n::t("update.check_hover"))
                .on_disabled_hover_text(i18n::t("update.check_disabled_hover"))
                .clicked()
            {
                self.start_update_check(true, ui.ctx());
            }
        });
        if let Some(status) = &self.update_status {
            ui.label(egui::RichText::new(status.clone()).weak().small());
        }
        ui.horizontal(|ui| {
            if ui
                .checkbox(
                    &mut self.config.auto_update_check,
                    i18n::t("update.auto_check"),
                )
                .changed()
            {
                self.mark_config_dirty();
            }
        });
    }

    /// The update banner (SPEC 2.11), shown at the top of
    /// the side column: an available update asks for a
    /// decision, so it does not sit inside the settings card
    /// under the set-once details.
    fn show_update_banner(&mut self, ui: &mut egui::Ui) {
        // The update banner (SPEC 2.11): an available update,
        // a download in progress, or the installer hand-off.
        // Snapshotted first: the buttons mutate the state.
        enum UpdateBanner {
            None,
            Available(String),
            Downloading(u64, Option<u64>),
            Launching,
        }
        let banner = match &self.update_state {
            UpdateState::Available(info)
                if info.version != self.config.dismissed_update_version =>
            {
                UpdateBanner::Available(info.version.clone())
            }
            UpdateState::Downloading { done, total, .. } => {
                UpdateBanner::Downloading(*done, *total)
            }
            UpdateState::Launching => UpdateBanner::Launching,
            _ => UpdateBanner::None,
        };
        match banner {
            UpdateBanner::Available(version) => {
                ui.horizontal_wrapped(|ui| {
                    status_label(
                        ui,
                        Status::Running,
                        i18n::tf("update.available", &[("version", &version)]),
                    );
                    if ui.button(i18n::t("update.now")).clicked() {
                        self.start_update_download(ui.ctx());
                    }
                    // Two different dismissals, named for what
                    // they do: remind at the next launch (the
                    // persisted flag forces a check then), or
                    // never show this version again. The old
                    // single "Later" silently did the second.
                    if ui.button(i18n::t("update.remind_next")).clicked() {
                        self.config.remind_update_next_launch = true;
                        self.mark_config_dirty();
                        self.update_state = UpdateState::Idle;
                    }
                    if ui.button(i18n::t("update.dismiss_version")).clicked() {
                        self.config.dismissed_update_version = version.clone();
                        self.update_state = UpdateState::Idle;
                        self.mark_config_dirty();
                    }
                });
            }
            UpdateBanner::Downloading(done, total) => {
                let text = match total {
                    Some(total) => i18n::tf(
                        "update.downloading",
                        &[
                            ("done", &format_byte_amount(done)),
                            ("total", &format_byte_amount(total)),
                        ],
                    ),
                    None => i18n::tf(
                        "update.downloading_unknown",
                        &[("done", &format_byte_amount(done))],
                    ),
                };
                ui.label(text);
                if let Some(total) = total {
                    if total > 0 {
                        ui.add(
                            egui::ProgressBar::new(done as f32 / total as f32).desired_width(200.0),
                        );
                    }
                }
            }
            UpdateBanner::Launching => {
                ui.label(i18n::t("update.launching_installer"));
            }
            UpdateBanner::None => {}
        }
    }

    /// The Quit button on its own row at the bottom of the
    /// settings card: the permanent escape hatch — an app
    /// that can hide into the tray must always be quittable
    /// from its own window, even if the tray icon is
    /// unusable. It sets the same exit flag the tray menu
    /// sets; the poll at the top of update() turns it into
    /// a real exit on the next frame.
    fn show_quit_row(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button(i18n::t("settings.quit")).clicked() {
                self.tray_channel
                    .exit_requested
                    .store(true, Ordering::SeqCst);
                ui.ctx().request_repaint();
            }
        });
    }

    /// The listen-port conflict banner, while a conflict is
    /// waiting on a decision. Title, cause, and what the
    /// fallback button does are separate lines: as one long
    /// sentence the banner mixed all three and the choice it
    /// asks for was hard to see.
    fn show_conflict_banner(&mut self, ui: &mut egui::Ui) {
        if let Some(conflict) = self.pending_conflict.clone() {
            let owner_text = match &conflict.owner {
                Some(owner) => {
                    format!("{} (PID {})", owner.process_name, owner.pid)
                }
                None => i18n::t("conflict.owner_none").to_string(),
            };
            let mut text = i18n::tf(
                "conflict.text",
                &[("port", &conflict.port.to_string()), ("owner", &owner_text)],
            );
            let local_ip = self.effective_advertised_ip();
            let has_port_destination = self
                .destinations
                .iter()
                .any(|d| self.destination_points_at_listen_port(&d.config, local_ip));
            if has_port_destination {
                text.push_str(&i18n::tf(
                    "conflict.note_skipped",
                    &[("port", &conflict.port.to_string())],
                ));
            }
            ui.label(
                egui::RichText::new(i18n::t("conflict.title"))
                    .color(status_color(ui, Status::Warning))
                    .strong(),
            );
            ui.label(text);
            ui.horizontal(|ui| {
                if ui.button(i18n::t("conflict.use_fallback")).clicked() {
                    self.start_fallback_flow();
                }
                if ui.button(i18n::t("conflict.dismiss")).clicked() {
                    self.pending_conflict = None;
                }
            });
        }
    }

    pub(super) fn show_log_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("log_panel")
            .resizable(true)
            .default_size(160.0)
            .min_size(80.0)
            .show_inside(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.strong(i18n::t("log.title"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(i18n::t("log.clear")).clicked() {
                            self.logger.clear();
                        }
                        // The button itself confirms the copy
                        // for a few seconds; the clipboard gives
                        // no other sign that anything happened.
                        let copied_recently = self
                            .log_copied_at
                            .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(2));
                        if copied_recently {
                            ui.ctx()
                                .request_repaint_after(std::time::Duration::from_millis(250));
                        }
                        let copy_label = if copied_recently {
                            i18n::t("log.copied")
                        } else {
                            i18n::t("log.copy")
                        };
                        if ui
                            .button(copy_label)
                            .on_hover_text(i18n::t("log.copy_hover"))
                            .clicked()
                        {
                            ui.ctx().copy_text(self.logger.text());
                            self.log_copied_at = Some(std::time::Instant::now());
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
