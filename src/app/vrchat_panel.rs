//! The VRChat card and its launch-arguments editor.

use super::*;

impl OscRelayApp {
    /// The OSC mismatch check context for the editors on
    /// screen: the machine's LAN address is only needed when
    /// an editor can actually mismatch.
    fn osc_check_context(&self) -> OscCheckContext {
        OscCheckContext {
            listen_port: self.config.listen_port,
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
        }
    }

    /// The VRChat controls: which settings the next launch
    /// uses, the launch buttons, the per-instance lines, the
    /// path, and the custom launch options. Drawn as the
    /// first card of the side column.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn show_vrchat_controls(
        &mut self,
        ui: &mut egui::Ui,
        config_dirty: &mut bool,
        launch_manual: &mut bool,
        stop_vrchat: &mut bool,
        stop_vrchat_instance: &mut Option<u64>,
        show_vrchat_instance: &mut Option<u64>,
        launch_default_profile: &mut bool,
        profile_actions: &mut Vec<PendingProfileAction>,
    ) {
        let tracked = self.launcher.vrchat_tracked();
        // With several instances running, the header Stop —
        // which stops only the newest — reads as stopping all
        // of them; it is disabled then, and each instance's own
        // Stop in its block below is the way to stop one.
        let multiple_instances = self.launcher.vrchat_instances().len() > 1;
        let any_queued = !self.launcher.vrchat_deferred_launches().is_empty();
        // Which settings the next launch uses, chosen beside
        // the button that uses them: the custom options, or
        // one of the launch presets. The editor below edits
        // whichever is chosen here.
        ui.horizontal(|ui| {
            ui.label(i18n::t("vrchat.launch_setup_label"));
            let selected_name = match self
                .selected_profile
                .and_then(|idx| self.config.vrchat_profiles.get(idx))
            {
                Some(profile) => profile.name.clone(),
                None => i18n::t("vrchat.using_custom").to_string(),
            };
            egui::ComboBox::from_id_salt("vrchat_launch_settings")
                .selected_text(selected_name)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(
                            self.selected_profile.is_none(),
                            i18n::t("vrchat.using_custom"),
                        )
                        .clicked()
                        && self.selected_profile.is_some()
                    {
                        profile_actions.push(PendingProfileAction::SelectCustom);
                    }
                    for idx in 0..self.config.vrchat_profiles.len() {
                        let name = self.config.vrchat_profiles[idx].name.clone();
                        if ui
                            .selectable_label(self.selected_profile == Some(idx), name)
                            .clicked()
                            && self.selected_profile != Some(idx)
                        {
                            profile_actions.push(PendingProfileAction::Select(idx));
                        }
                    }
                });
        });
        ui.horizontal(|ui| {
            if ui
                .button(i18n::t("vrchat.launch"))
                .on_hover_text(i18n::t("vrchat.launch_hover"))
                .clicked()
            {
                match self.selected_profile {
                    Some(idx) => profile_actions.push(PendingProfileAction::Launch(idx)),
                    None => *launch_manual = true,
                }
            }
            // The header Stop acts on a queued launch first, so
            // while one is queued the button names that action
            // instead of reading as stopping the running VRChat.
            let (stop_label, stop_hover) = if any_queued {
                (
                    i18n::t("vrchat.stop_cancel_queued"),
                    i18n::t("vrchat.stop_cancel_queued_hover"),
                )
            } else {
                (i18n::t("vrchat.stop"), i18n::t("vrchat.stop_hover"))
            };
            if ui
                .add_enabled(
                    tracked && !multiple_instances,
                    egui::Button::new(stop_label),
                )
                .on_hover_text(stop_hover)
                .on_disabled_hover_text(if multiple_instances {
                    i18n::t("vrchat.stop_multiple_disabled_hover")
                } else {
                    i18n::t("vrchat.stop_disabled_hover")
                })
                .clicked()
            {
                *stop_vrchat = true;
            }
        });
        if self.config.vrchat_profiles.iter().any(|p| p.is_default) {
            ui.horizontal(|ui| {
                if ui
                    .button(i18n::t("vrchat.launch_default"))
                    .on_hover_text(i18n::t("vrchat.launch_default_hover"))
                    .clicked()
                {
                    *launch_default_profile = true;
                }
            });
        }

        // One block per tracked instance, in launch order: a
        // line with its number (the same number its log lines
        // carry), its state, and its game process id once the
        // game itself is tracked; then a line with the OSC
        // ports it launched with, how it was launched when
        // that differs from the saved settings, and its own
        // Stop and Show window buttons. The header's Stop
        // stays the aggregate one: it acts on the newest
        // instance, or cancels what is still pending. Queued
        // launches follow the instances, in the same shape
        // (see below).
        for instance in self.launcher.vrchat_instances() {
            ui.horizontal(|ui| {
                ui.strong(format!("VRChat #{}", instance.number));
                match instance.state {
                    crate::launcher::VrchatInstanceState::Running => {
                        status_label(ui, Status::Running, i18n::t("common.running"));
                        if let Some(pid) = instance.pid {
                            ui.label(i18n::tf(
                                "vrchat.instance_pid",
                                &[("pid", &pid.to_string())],
                            ));
                        }
                    }
                    crate::launcher::VrchatInstanceState::Starting => {
                        status_label(ui, Status::Accent, i18n::t("vrchat.instance_starting"));
                    }
                    crate::launcher::VrchatInstanceState::Stopping => {
                        status_label(ui, Status::Stopping, i18n::t("common.stopping"));
                    }
                }
            });
            ui.horizontal(|ui| {
                if let Some((in_port, out_port)) = instance.ports {
                    ui.label(i18n::tf(
                        "vrchat.instance_ports",
                        &[("in", &in_port.to_string()), ("out", &out_port.to_string())],
                    ));
                }
                match &instance.origin {
                    VrchatLaunchOrigin::Preset(name) => {
                        ui.label(i18n::tf("vrchat.instance_preset", &[("name", name)]));
                    }
                    VrchatLaunchOrigin::Custom => {
                        ui.label(i18n::t("vrchat.instance_custom"));
                    }
                    VrchatLaunchOrigin::Default => {}
                }
                if ui
                    .add_enabled(
                        instance.state != crate::launcher::VrchatInstanceState::Stopping,
                        egui::Button::new(i18n::t("common.stop")),
                    )
                    .on_disabled_hover_text(i18n::t("vrchat.instance_stop_disabled_hover"))
                    .clicked()
                {
                    *stop_vrchat_instance = Some(instance.id);
                }
                // Brings this instance's game window forward so
                // it can be told apart from the others on the
                // desktop; only once the game itself is tracked
                // and has a window.
                if ui
                    .add_enabled(
                        crate::launcher::show_window_enabled(instance.pid, instance.has_window),
                        egui::Button::new(i18n::t("vrchat.show_window")),
                    )
                    .on_disabled_hover_text(i18n::t("vrchat.show_window_disabled_hover"))
                    .clicked()
                {
                    *show_vrchat_instance = Some(instance.id);
                }
            });
        }

        // One block per queued launch, in request order, in
        // the instance blocks' shape: a line naming the game,
        // its queued state, and the wait it has left; then the
        // origin line. A queued launch is part of what the
        // header's Stop acts on (the queue is cancelled first),
        // so it is listed while it waits instead of the Stop
        // acting on something invisible. It has no number and
        // no ports yet — both are taken when it fires — and no
        // Stop of its own: the header's covers it.
        for launch in self.launcher.vrchat_deferred_launches() {
            ui.horizontal(|ui| {
                ui.strong("VRChat");
                status_label(ui, Status::Accent, i18n::t("vrchat.instance_queued"));
                let seconds = launch.remaining.as_millis().div_ceil(1000);
                ui.label(i18n::tf(
                    "vrchat.instance_queued_wait",
                    &[("seconds", &seconds.to_string())],
                ));
            });
            match &launch.origin {
                VrchatLaunchOrigin::Preset(name) => {
                    ui.label(i18n::tf("vrchat.instance_preset", &[("name", name)]));
                }
                VrchatLaunchOrigin::Custom => {
                    ui.label(i18n::t("vrchat.instance_custom"));
                }
                VrchatLaunchOrigin::Default => {}
            }
        }

        ui.label(i18n::t("vrchat.launcher_label"));
        // The row is laid out in a strip as wide as the wider
        // of the available width and the row's natural width
        // (measured on an earlier frame and kept on the app),
        // the same treatment as the app rows: Browse anchors
        // to the right edge with a right-to-left layout, which
        // in a strip narrower than the natural width would keep
        // placing leftwards past the strip's left edge — inside
        // the side column's scroll area that region is left of
        // the content origin, where no scroll offset can bring
        // it back. In a strip at least the natural width the
        // layout is the natural one, and a wider strip only
        // grows the path field.
        let strip_width = ui.available_width().max(self.vrchat_path_natural_width);
        let strip_rect = egui::Rect::from_min_size(
            ui.cursor().min,
            egui::vec2(strip_width, ui.available_height()),
        );
        let mut strip_ui = ui.new_child(egui::UiBuilder::new().max_rect(strip_rect));
        let mut browse_width = 0.0_f32;
        let row = strip_ui.horizontal(|ui| {
            // Browse anchors to the right edge and the path
            // field takes the width that remains (at least its
            // minimum), so the line's width follows the card
            // instead of a fixed field width setting it.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let browse_resp = ui.button(i18n::t("common.browse"));
                browse_width = browse_resp.rect.width();
                if browse_resp.clicked() {
                    if let Some(path) =
                        pick_file_dialog(self.tray_channel.main_hwnd.load(Ordering::SeqCst))
                    {
                        self.config.vrchat.exe_path_override = path.to_string_lossy().to_string();
                        self.refresh_vrchat_detection();
                        *config_dirty = true;
                    }
                }
                let width = ui.available_width().max(120.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.config.vrchat.exe_path_override)
                        .desired_width(width)
                        .hint_text(i18n::t("vrchat.launcher_hint")),
                );
                let resp = resp.on_hover_text(i18n::t("vrchat.launcher_hover"));
                if resp.changed() {
                    *config_dirty = true;
                }
                if resp.lost_focus() {
                    self.refresh_vrchat_detection();
                }
            });
        });
        ui.allocate_rect(row.response.rect, egui::Sense::hover());
        // The row's natural width: Browse at its own width, the
        // path field at its minimum, and the gap between them.
        // A changed measurement asks for a repaint, so a row
        // first drawn in a too-narrow column is laid out again
        // at its natural width on the next frame instead of
        // staying spilled.
        let natural = browse_width + ui.spacing().item_spacing.x + 120.0;
        if (natural - self.vrchat_path_natural_width).abs() > 0.5 {
            self.vrchat_path_natural_width = natural;
            ui.ctx().request_repaint();
        }
        let override_missing = self.vrchat_override_missing;
        let target_text = match &self.detected_vrchat_exe {
            Some(exe) => {
                let mut text = i18n::tf(
                    "vrchat.target_detected",
                    &[("path", &exe.display().to_string())],
                );
                if override_missing {
                    text.push_str(i18n::t("vrchat.target_missing_suffix"));
                }
                text
            }
            None => {
                let mut text = i18n::t("vrchat.target_steam").to_string();
                if override_missing {
                    text.push_str(i18n::t("vrchat.target_steam_missing_suffix"));
                }
                text
            }
        };
        // A target that fell back to Steam, or a specified
        // path that does not exist, changes what a launch
        // actually does (the Steam launch is not tracked), so
        // the line is a warning in the theme's warning color
        // at the normal size. Only the plain detected-path
        // line stays weak and small.
        if self.detected_vrchat_exe.is_none() || override_missing {
            ui.colored_label(status_color(ui, Status::Warning), target_text);
        } else {
            ui.label(egui::RichText::new(target_text).weak().small());
        }

        let osc_check = self.osc_check_context();

        // The heading names the setup being edited, so a
        // closed fold still shows whether edits land on the
        // custom setup or a preset.
        let setup_name = match self
            .selected_profile
            .and_then(|idx| self.config.vrchat_profiles.get(idx))
        {
            Some(profile) => profile.name.clone(),
            None => i18n::t("vrchat.using_custom").to_string(),
        };
        egui::CollapsingHeader::new(i18n::tf("vrchat.launch_options", &[("name", &setup_name)]))
            .id_salt("vrchat_launch_options")
            .default_open(false)
            .show(ui, |ui| {
                // One editor for both setups: it edits the
                // selected preset, or the custom options while
                // no preset is selected. A preset also carries
                // the apps that start with it.
                match self.selected_profile {
                    Some(idx) => {
                        if let Some(editor) = &mut self.profile_editor {
                            if show_vrchat_args_editor(ui, editor, "profile", &osc_check) {
                                *config_dirty = true;
                            }
                        }
                        ui.add_space(2.0);
                        ui.label(i18n::t("preset.apps_label"));
                        if self.destinations.is_empty() {
                            ui.label(egui::RichText::new(i18n::t("preset.no_apps")).weak());
                        }
                        for dest_idx in 0..self.destinations.len() {
                            let dest_id = self.destinations[dest_idx].config.id.clone();
                            let dest_name = self.destinations[dest_idx].config.name.clone();
                            if let Some(profile) = self.config.vrchat_profiles.get_mut(idx) {
                                let mut checked = profile.app_ids.iter().any(|id| id == &dest_id);
                                if ui.checkbox(&mut checked, dest_name).changed() {
                                    if toggle_profile_app_id(
                                        &mut profile.app_ids,
                                        &dest_id,
                                        checked,
                                    ) {
                                        *config_dirty = true;
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        if show_vrchat_args_editor(
                            ui,
                            &mut self.vrchat_editor,
                            "custom",
                            &osc_check,
                        ) {
                            *config_dirty = true;
                        }
                    }
                }
                // The port deconfliction switches are panel-wide,
                // not part of a launch setup: they apply to preset
                // launches too, so they sit under the shared editor
                // rather than in it (the editor is also the preset
                // editor, where a global switch would mislead).
                // One switch per line.
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut self.config.vrchat.osc_avoid_in_conflict,
                            i18n::t("vrchat.avoid_osc_in_conflict"),
                        )
                        .on_hover_text(i18n::t("vrchat.avoid_osc_in_conflict_hover"))
                        .changed()
                    {
                        *config_dirty = true;
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut self.config.vrchat.osc_avoid_out_conflict,
                            i18n::t("vrchat.avoid_osc_out_conflict"),
                        )
                        .on_hover_text(i18n::t("vrchat.avoid_osc_out_conflict_hover"))
                        .changed()
                    {
                        *config_dirty = true;
                    }
                });
            });
    }

    /// The launch presets: the list and its management
    /// buttons. Each preset name is a full-width button that
    /// selects it (the selected one is shown selected); the
    /// VRChat card's launch-setup dropdown selects the same
    /// state. Management acts on the selected preset. Drawn
    /// as a card of the side column.
    pub(super) fn show_launch_presets(
        &mut self,
        ui: &mut egui::Ui,
        profile_actions: &mut Vec<PendingProfileAction>,
    ) {
        ui.horizontal(|ui| {
            if ui
                .button(i18n::t("preset.new"))
                .on_hover_text(i18n::t("preset.new_hover"))
                .clicked()
            {
                profile_actions.push(PendingProfileAction::New);
            }
        });
        // With no presets yet, the empty text already explains
        // what a preset saves; the copy note joins once one
        // exists, so the two explanations do not overlap.
        if self.config.vrchat_profiles.is_empty() {
            ui.label(egui::RichText::new(i18n::t("preset.empty")).weak());
            ui.separator();
            return;
        }
        ui.label(egui::RichText::new(i18n::t("preset.note")).weak().small());
        for idx in 0..self.config.vrchat_profiles.len() {
            let selected = self.selected_profile == Some(idx);
            let is_default = self.config.vrchat_profiles[idx].is_default;
            if self.renaming_profile == Some(idx) {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile_rename_buffer)
                            .desired_width(160.0),
                    );
                    if ui.button(i18n::t("common.ok")).clicked() {
                        profile_actions.push(PendingProfileAction::RenameOk(idx));
                    }
                    if ui.button(i18n::t("common.cancel")).clicked() {
                        self.renaming_profile = None;
                    }
                });
            } else {
                let mut label = self.config.vrchat_profiles[idx].name.clone();
                if is_default {
                    label.push_str(i18n::t("preset.default_suffix"));
                }
                let text = egui::RichText::new(label);
                let text = if selected { text.strong() } else { text };
                if ui
                    .add_sized(
                        [ui.available_width(), 24.0],
                        egui::Button::new(text).selected(selected),
                    )
                    .on_hover_text(i18n::t("preset.select_hover"))
                    .clicked()
                    && !selected
                {
                    profile_actions.push(PendingProfileAction::Select(idx));
                }
            }
        }
        // Management acts on the selected preset. With Custom
        // selected there is no target, so the buttons stay
        // visible but disabled, with the reason on hover.
        let selected = self.selected_profile;
        let manage = |ui: &mut egui::Ui, label: &str| {
            let resp = ui.add_enabled(selected.is_some(), egui::Button::new(label));
            if selected.is_none() {
                resp.on_disabled_hover_text(i18n::t("preset.manage_disabled_hover"))
            } else {
                resp
            }
        };
        ui.horizontal(|ui| {
            let is_default = selected
                .and_then(|idx| self.config.vrchat_profiles.get(idx))
                .is_some_and(|p| p.is_default);
            if is_default {
                if manage(ui, i18n::t("preset.clear_default")).clicked() {
                    profile_actions.push(PendingProfileAction::ClearDefault(selected.unwrap()));
                }
            } else if manage(ui, i18n::t("preset.set_default")).clicked() {
                profile_actions.push(PendingProfileAction::SetDefault(selected.unwrap()));
            }
            if manage(ui, i18n::t("preset.duplicate")).clicked() {
                profile_actions.push(PendingProfileAction::Duplicate(selected.unwrap()));
            }
        });
        ui.horizontal(|ui| {
            if manage(ui, i18n::t("preset.rename")).clicked() {
                profile_actions.push(PendingProfileAction::RenameStart(selected.unwrap()));
            }
            if manage(ui, i18n::t("preset.delete")).clicked() {
                profile_actions.push(PendingProfileAction::Delete(selected.unwrap()));
            }
        });
        ui.separator();
    }
}

/// The launch-option controls for one VrchatArgs, shared by the
/// custom setup and the preset editor. Every control maps to one
/// documented VRChat launch option (SPEC 2.8). Returns true when
/// anything changed. A numeric field whose text does not parse is
/// shown in red and named in a note below the controls: it is
/// ignored when the arguments are built, instead of the text and
/// the effective value diverging silently.
pub(super) fn show_vrchat_args_editor(
    ui: &mut egui::Ui,
    editor: &mut VrchatArgsEditor,
    id_prefix: &str,
    osc_check: &OscCheckContext,
) -> bool {
    let mut changed = false;
    let invalid_color = status_color(ui, Status::Error);
    let field_color = |valid: bool| -> Option<egui::Color32> {
        if valid {
            None
        } else {
            Some(invalid_color)
        }
    };
    // The controls are stacked in short lines — one setting
    // or one label-and-field pair per line — instead of the
    // wide horizontal runs the editor used to be built from,
    // so it reads in full at card width.
    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.desktop_mode, i18n::t("args.desktop_mode"))
            .on_hover_text(i18n::t("args.desktop_mode_hover"))
            .changed()
        {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.fps_cap"));
        let fps_color = field_color(opt_u32_text_valid(&editor.fps_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.fps_text)
                .desired_width(48.0)
                .hint_text(i18n::t("args.hint_default"))
                .text_color_opt(fps_color),
        );
        let resp = resp.on_hover_text(i18n::t("args.fps_hover"));
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
        ui.separator();
        ui.label(i18n::t("args.profile"));
        let profile_color = field_color(opt_u32_text_valid(&editor.profile_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.profile_text)
                .desired_width(32.0)
                .hint_text(i18n::t("args.profile_hint"))
                .text_color_opt(profile_color),
        );
        let resp = resp.on_hover_text(i18n::t("args.profile_hover"));
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.osc_override, i18n::t("args.osc_custom"))
            .on_hover_text(i18n::t("args.osc_custom_hover"))
            .changed()
        {
            changed = true;
        }
    });
    ui.add_enabled_ui(editor.args.osc_override, |ui| {
        ui.horizontal(|ui| {
            ui.label(i18n::t("args.osc_recv_label"));
            let osc_in_color = field_color(port_text_valid(&editor.osc_in_text));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut editor.osc_in_text)
                    .desired_width(56.0)
                    .text_color_opt(osc_in_color),
            );
            let resp = resp.on_disabled_hover_text(i18n::t("args.osc_disabled_hover"));
            if resp.changed() {
                editor.sync_numbers();
                changed = true;
            }
        });
        if !port_text_valid(&editor.osc_in_text) {
            ui.label(
                egui::RichText::new(i18n::t("common.port_invalid"))
                    .color(status_color(ui, Status::Error))
                    .small(),
            );
        }
        ui.horizontal(|ui| {
            ui.label(i18n::t("args.osc_send_label"));
            if ui
                .add(egui::TextEdit::singleline(&mut editor.args.osc_out_ip).desired_width(104.0))
                .on_disabled_hover_text(i18n::t("args.osc_disabled_hover"))
                .changed()
            {
                changed = true;
            }
            ui.label(i18n::t("args.port_word"));
            let osc_out_color = field_color(port_text_valid(&editor.osc_out_text));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut editor.osc_out_text)
                    .desired_width(56.0)
                    .text_color_opt(osc_out_color),
            );
            let resp = resp.on_disabled_hover_text(i18n::t("args.osc_disabled_hover"));
            if resp.changed() {
                editor.sync_numbers();
                changed = true;
            }
        });
        if !port_text_valid(&editor.osc_out_text) {
            ui.label(
                egui::RichText::new(i18n::t("common.port_invalid"))
                    .color(status_color(ui, Status::Error))
                    .small(),
            );
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.priority"));
        if priority_combo(
            ui,
            &format!("{id_prefix}_process_priority"),
            &mut editor.args.process_priority,
        ) {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.main_thread_priority"));
        if priority_combo(
            ui,
            &format!("{id_prefix}_main_thread_priority"),
            &mut editor.args.main_thread_priority,
        ) {
            changed = true;
        }
    });

    let debug_open =
        editor.args.debug_gui || editor.args.sdk_log_levels || editor.args.udon_debug_logging;
    egui::CollapsingHeader::new(i18n::t("args.debug_group"))
        .id_salt(format!("{id_prefix}_debug"))
        .default_open(debug_open)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut editor.args.debug_gui, i18n::t("args.debug_gui"))
                    .on_hover_text(i18n::t("args.debug_gui_hover"))
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .checkbox(&mut editor.args.sdk_log_levels, i18n::t("args.sdk_log"))
                    .on_hover_text(i18n::t("args.sdk_log_hover"))
                    .changed()
                {
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                if ui
                    .checkbox(
                        &mut editor.args.udon_debug_logging,
                        i18n::t("args.udon_log"),
                    )
                    .on_hover_text(i18n::t("args.udon_log_hover"))
                    .changed()
                {
                    changed = true;
                }
            });
        });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.midi_label"));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.midi_device)
                .desired_width(150.0)
                .hint_text(i18n::t("args.hint_optional")),
        );
        let resp = resp.on_hover_text(i18n::t("args.midi_hover"));
        if resp.changed() {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        if ui
            .checkbox(&mut editor.args.watch_worlds, i18n::t("args.watch_worlds"))
            .on_hover_text(i18n::t("args.watch_worlds_hover"))
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(
                &mut editor.args.watch_avatars,
                i18n::t("args.watch_avatars"),
            )
            .on_hover_text(i18n::t("args.watch_avatars_hover"))
            .changed()
        {
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.screen_width"));
        let width_color = field_color(opt_u32_text_valid(&editor.width_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.width_text)
                .desired_width(56.0)
                .hint_text(i18n::t("args.hint_default"))
                .text_color_opt(width_color),
        );
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
        ui.label(i18n::t("args.screen_height"));
        let height_color = field_color(opt_u32_text_valid(&editor.height_text));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.height_text)
                .desired_width(56.0)
                .hint_text(i18n::t("args.hint_default"))
                .text_color_opt(height_color),
        );
        if resp.changed() {
            editor.sync_numbers();
            changed = true;
        }
    });

    ui.horizontal(|ui| {
        ui.label(i18n::t("args.fullscreen_label"));
        if fullscreen_combo(
            ui,
            &format!("{id_prefix}_fullscreen"),
            &mut editor.args.fullscreen,
        ) {
            changed = true;
        }
    });

    ui.label(i18n::t("args.world_label"));
    ui.horizontal(|ui| {
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.world_link)
                .desired_width(ui.available_width().min(430.0))
                .hint_text(i18n::t("args.world_hint")),
        );
        let resp = resp.on_hover_text(i18n::t("args.world_hover"));
        if resp.changed() {
            changed = true;
        }
    });

    ui.label(i18n::t("args.extra_label"));
    ui.horizontal(|ui| {
        let resp = ui.add(
            egui::TextEdit::singleline(&mut editor.args.extra_args)
                .desired_width(ui.available_width().min(430.0))
                .hint_text(i18n::t("args.extra_hint")),
        );
        let resp = resp.on_hover_text(i18n::t("args.extra_hover"));
        if resp.changed() {
            changed = true;
        }
    });

    let invalid = editor.invalid_number_fields();
    if !invalid.is_empty() {
        ui.colored_label(
            invalid_color,
            i18n::tf("args.invalid_numbers", &[("fields", &invalid.join(", "))]),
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
                || !crate::relay::is_local_host(out_ip, local_ip)
            {
                ui.colored_label(
                    status_color(ui, Status::Warning),
                    i18n::tf(
                        "args.osc_mismatch",
                        &[
                            ("ip", out_ip),
                            ("port", &editor.args.osc_out_port.to_string()),
                            ("listen", &osc_check.listen_port.to_string()),
                        ],
                    ),
                );
            }
        }
    }

    changed
}

/// One priority level as number and word: -2 is the lowest
/// and 0 is normal, per VRChat's launch-options reference.
fn priority_label(value: i32) -> String {
    let word = match value {
        -2 => i18n::t("args.priority_lowest"),
        -1 => i18n::t("args.priority_below"),
        0 => i18n::t("args.priority_normal"),
        1 => i18n::t("args.priority_above"),
        _ => i18n::t("args.priority_highest"),
    };
    format!("{value} ({word})")
}

fn priority_combo(ui: &mut egui::Ui, salt: &str, value: &mut Option<i32>) -> bool {
    let mut changed = false;
    let text = match value {
        None => i18n::t("args.hint_default").to_string(),
        Some(v) => priority_label(*v),
    };
    let resp = egui::ComboBox::from_id_salt(salt)
        .selected_text(text)
        .width(150.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_value(value, None, i18n::t("args.hint_default"))
                .changed()
            {
                changed = true;
            }
            for v in -2..=2_i32 {
                if ui
                    .selectable_value(value, Some(v), priority_label(v))
                    .changed()
                {
                    changed = true;
                }
            }
        });
    resp.response.on_hover_text(i18n::t("args.priority_hover"));
    changed
}

fn fullscreen_combo(ui: &mut egui::Ui, salt: &str, value: &mut Option<bool>) -> bool {
    let mut changed = false;
    let text = match value {
        None => i18n::t("args.hint_default"),
        Some(true) => i18n::t("args.fullscreen_value"),
        Some(false) => i18n::t("args.windowed_value"),
    };
    egui::ComboBox::from_id_salt(salt)
        .selected_text(text)
        .width(96.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_value(value, None, i18n::t("args.hint_default"))
                .changed()
            {
                changed = true;
            }
            if ui
                .selectable_value(value, Some(true), i18n::t("args.fullscreen_value"))
                .changed()
            {
                changed = true;
            }
            if ui
                .selectable_value(value, Some(false), i18n::t("args.windowed_value"))
                .changed()
            {
                changed = true;
            }
        });
    changed
}
