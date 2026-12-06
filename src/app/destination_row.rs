//! One app row's rendering and its automation subsection pieces.

use super::*;

pub(super) struct DestinationUiActions {
    pub(super) changed: bool,
    pub(super) start: bool,
    pub(super) stop: bool,
    pub(super) remove: bool,
    pub(super) move_up: bool,
    pub(super) move_down: bool,
    pub(super) test_packet: bool,
    /// The Automation draft was applied this frame: the caller
    /// drops the app's waiting trigger actions and re-baselines
    /// its condition rules (SPEC 2.4).
    pub(super) automation_applied: bool,
    /// The row's outer frame rect, collected by the caller during a
    /// grip drag to find the row under the pointer.
    pub(super) rect: egui::Rect,
}

impl Default for DestinationUiActions {
    fn default() -> Self {
        Self {
            changed: false,
            start: false,
            stop: false,
            remove: false,
            move_up: false,
            move_down: false,
            test_packet: false,
            automation_applied: false,
            rect: egui::Rect::NOTHING,
        }
    }
}

/// Width given to the flexible text field of an app row. The row's
/// fixed controls are placed before the field — the head in the
/// normal direction, the tail anchored to the right edge by a
/// right-to-left layout — so when the field is placed, `available`
/// is the row width minus the head, the tail and the gaps between
/// them: the placer has already subtracted all three. The field
/// takes that width, clamped to `min`, so it grows one-for-one with
/// the window while the fixed controls keep their sizes and gaps at
/// any window width, and nothing can be pushed into anything else.
fn flexible_field_width(available: f32, min: f32) -> f32 {
    available.max(min)
}

/// Renders one destination row. Changes and button presses are reported
/// through the returned actions so the caller can act after the UI pass.
#[allow(clippy::too_many_arguments)]
pub(super) fn show_destination(
    ui: &mut egui::Ui,
    entry: &mut DestinationEntry,
    folders: &[String],
    is_proc_running: bool,
    can_move_up: bool,
    can_move_down: bool,
    owner_hwnd: usize,
) -> DestinationUiActions {
    let mut actions = DestinationUiActions::default();

    let frame = egui::Frame::group(ui.style());

    let inner = frame.show(ui, |ui| {
        // Fill the available width so the box grows and shrinks with the
        // window instead of staying at its content width.
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let use_osc = entry.config.use_osc;
            ui.checkbox(&mut entry.selected, "")
                .on_hover_text(i18n::t("row.select_hover"))
                .widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Checkbox,
                        true,
                        i18n::t("row.select_hover"),
                    )
                });

            ui.label(i18n::t("row.name"));

            // The rest of the row runs right-to-left: the fixed-size
            // controls anchor to the right edge at their natural
            // sizes, and the name field, added last, takes exactly
            // the width that remains. No width is computed by
            // subtracting an estimated tail width, so widening the
            // window grows only the field, and the controls can
            // never be pushed into each other. Widgets are added in
            // reverse visual order; for a label-and-field pair the
            // field goes first so the label lands on its left.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Grip handle at the right end of the row. Only this
                // area starts a drag; the payload is the destination id.
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(14.0, 20.0), egui::Sense::drag());
                response.dnd_set_drag_payload(entry.id);
                let response = response
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text(i18n::t("row.grip_hover"));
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

                if ui.button(i18n::t("row.remove")).clicked() {
                    actions.remove = true;
                }

                if is_proc_running {
                    if ui.button(i18n::t("common.stop")).clicked() {
                        actions.stop = true;
                    }
                    status_label(ui, Status::Running, i18n::t("common.running"));
                } else {
                    if ui.button(i18n::t("common.start")).clicked() {
                        actions.start = true;
                    }
                    status_label(ui, Status::Stopped, i18n::t("common.stopped"));
                }

                ui.separator();

                if use_osc {
                    if ui
                        .button(i18n::t("row.test_packet"))
                        .on_hover_text(i18n::t("row.test_packet_hover"))
                        .clicked()
                    {
                        actions.test_packet = true;
                    }
                }

                let port_resp = ui.add_enabled(
                    use_osc,
                    egui::TextEdit::singleline(&mut entry.port_text).desired_width(56.0),
                );
                let port_resp = port_resp.on_hover_text(i18n::t("row.port_hover"));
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
                ui.label(i18n::t("row.port"));

                ui.add_enabled_ui(use_osc, |ui| {
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut entry.config.host).desired_width(110.0),
                        )
                        .changed()
                    {
                        actions.changed = true;
                    }
                    ui.label(i18n::t("row.host"));
                });

                if use_osc {
                    if ui
                        .checkbox(&mut entry.config.enabled, i18n::t("row.relay"))
                        .on_hover_text(i18n::t("row.relay_hover"))
                        .changed()
                    {
                        actions.changed = true;
                    }
                }

                if ui
                    .checkbox(&mut entry.config.use_osc, i18n::t("row.use_osc"))
                    .on_hover_text(i18n::t("row.use_osc_hover"))
                    .changed()
                {
                    actions.changed = true;
                }

                // The name field takes the space left over by the
                // head controls and everything placed above; the
                // placer has already subtracted both and the gaps
                // between them from the available width.
                let name_width = flexible_field_width(ui.available_width(), 120.0);
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut entry.config.name)
                            .desired_width(name_width),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
            });
        });

        ui.horizontal(|ui| {
            ui.label(i18n::t("row.file"));

            // Same layout rule as the name row: the fixed controls
            // anchor right-to-left at their natural sizes and the
            // file field, added last, takes the width that remains.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut entry.working_dir_text)
                            .desired_width(150.0)
                            .hint_text(i18n::t("args.hint_optional")),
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
                ui.label(i18n::t("row.working_dir"));

                let args_resp = ui.add(
                    egui::TextEdit::singleline(&mut entry.config.args_template)
                        .desired_width(170.0)
                        .hint_text("{RcvIp} {RcvPort}"),
                );
                let args_resp = args_resp.on_hover_text(i18n::t("row.args_hover"));
                if args_resp.changed() {
                    actions.changed = true;
                }
                ui.label(i18n::t("row.args"));

                if ui
                    .button(i18n::t("common.browse"))
                    .on_hover_text(i18n::t("row.browse_hover"))
                    .clicked()
                {
                    if let Some(path) = pick_file_dialog(owner_hwnd) {
                        retarget_entry_file(entry, &path);
                        actions.changed = true;
                    }
                }

                let file_width = flexible_field_width(ui.available_width(), 140.0);
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut entry.config.exe_path)
                            .desired_width(file_width)
                            .hint_text(i18n::t("row.file_hint")),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
            });
        });

        // Order and start-on-launch sit outside the Automation
        // subsection: ordering is list management and start-on-launch
        // is a startup setting, neither is an automation trigger.
        let mut move_up = false;
        let mut move_down = false;
        ui.horizontal(|ui| {
            ui.label(i18n::t("row.order"));
            if ui
                .add_enabled(can_move_up, egui::Button::new(i18n::t("row.up")))
                .on_hover_text(i18n::t("row.up_hover"))
                .clicked()
            {
                move_up = true;
            }
            if ui
                .add_enabled(can_move_down, egui::Button::new(i18n::t("row.down")))
                .on_hover_text(i18n::t("row.down_hover"))
                .clicked()
            {
                move_down = true;
            }
            ui.separator();
            if ui
                .checkbox(
                    &mut entry.config.start_on_launch,
                    i18n::t("row.start_on_launch"),
                )
                .on_hover_text(i18n::t("row.start_on_launch_hover"))
                .changed()
            {
                actions.changed = true;
            }
        });

        // The summary names the applied settings (the config);
        // unapplied draft edits get their own marker on the header
        // so they are visible while the section is collapsed.
        let summary = automation_summary(&entry.config);
        let automation_dirty = entry.automation_draft.differs_from(&entry.config);
        let mut header = if summary.is_empty() {
            // Just the feature's name while nothing is set yet;
            // the one-line explanation sits inside the section
            // (below) instead of stretching the header.
            i18n::t("row.auto_header_empty").to_string()
        } else {
            i18n::tf("row.auto_header", &[("summary", &summary)])
        };
        if automation_dirty {
            header.push_str(i18n::t("row.auto_unapplied"));
        }
        let mut apply_draft = false;
        let mut discard_draft = false;
        egui::CollapsingHeader::new(header)
            .id_salt((entry.id, "automation"))
            .default_open(false)
            .show(ui, |ui| {
                if summary.is_empty() {
                    ui.label(i18n::t("row.auto_note"));
                }
                egui::Grid::new((entry.id, "automation_grid"))
                    .num_columns(3)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("");
                        ui.label(i18n::t("row.on_connect"));
                        ui.label(i18n::t("row.on_disconnect"));
                        ui.end_row();

                        ui.label(i18n::t("row.hmd"));
                        trigger_combo_cell(
                            ui,
                            (entry.id, "hmd_connect"),
                            entry
                                .automation_draft
                                .event_mut(crate::triggers::TriggerSource::Hmd, true),
                        );
                        trigger_combo_cell(
                            ui,
                            (entry.id, "hmd_disconnect"),
                            entry
                                .automation_draft
                                .event_mut(crate::triggers::TriggerSource::Hmd, false),
                        );
                        ui.end_row();

                        ui.label("SteamVR");
                        trigger_combo_cell(
                            ui,
                            (entry.id, "steamvr_start"),
                            entry
                                .automation_draft
                                .event_mut(crate::triggers::TriggerSource::SteamVr, true),
                        );
                        trigger_combo_cell(
                            ui,
                            (entry.id, "steamvr_stop"),
                            entry
                                .automation_draft
                                .event_mut(crate::triggers::TriggerSource::SteamVr, false),
                        );
                        ui.end_row();

                        ui.label("VRChat");
                        trigger_combo_cell(
                            ui,
                            (entry.id, "vrchat_start"),
                            entry
                                .automation_draft
                                .event_mut(crate::triggers::TriggerSource::VrChat, true),
                        );
                        trigger_combo_cell(
                            ui,
                            (entry.id, "vrchat_stop"),
                            entry
                                .automation_draft
                                .event_mut(crate::triggers::TriggerSource::VrChat, false),
                        );
                        ui.end_row();
                    });
                ui.add_space(4.0);
                ui.label(i18n::t("row.conditions"));
                ui.label(i18n::t("row.conditions_note"));
                let mut remove_rule: Option<usize> = None;
                if !entry.automation_draft.conditions.is_empty() {
                    egui::Grid::new((entry.id, "conditions_grid"))
                        .num_columns(6)
                        .spacing([8.0, 4.0])
                        .show(ui, |ui| {
                            ui.label(i18n::t("row.hmd"));
                            ui.label("SteamVR");
                            ui.label("VRChat");
                            ui.label(i18n::t("row.action"));
                            ui.label(i18n::t("row.delay"));
                            ui.label("");
                            ui.end_row();
                            for idx in 0..entry.automation_draft.conditions.len() {
                                let rule_id = entry.automation_draft.conditions[idx].id.clone();
                                let rule = &mut entry.automation_draft.conditions[idx];
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_hmd", rule_id.clone()),
                                    &mut rule.hmd,
                                    i18n::t("common.connected"),
                                    i18n::t("row.req_disconnected"),
                                );
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_steamvr", rule_id.clone()),
                                    &mut rule.steamvr,
                                    i18n::t("common.running"),
                                    i18n::t("common.stopped"),
                                );
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_vrchat", rule_id.clone()),
                                    &mut rule.vrchat,
                                    i18n::t("common.running"),
                                    i18n::t("common.stopped"),
                                );
                                egui::ComboBox::from_id_salt((entry.id, "cond_action", rule_id))
                                    .selected_text(rule.action.label())
                                    .width(72.0)
                                    .show_ui(ui, |ui| {
                                        for option in [TriggerAction::Start, TriggerAction::Stop] {
                                            ui.selectable_value(
                                                &mut rule.action,
                                                option,
                                                option.label(),
                                            );
                                        }
                                    });
                                ui.add(
                                    egui::DragValue::new(&mut rule.delay_secs)
                                        .range(0..=3600)
                                        .speed(1.0),
                                )
                                .on_hover_text(i18n::t("row.condition_delay_hover"));
                                if ui.button(i18n::t("row.remove")).clicked() {
                                    remove_rule = Some(idx);
                                }
                                ui.end_row();
                            }
                        });
                }
                if let Some(idx) = remove_rule {
                    entry.automation_draft.conditions.remove(idx);
                }
                if ui.button(i18n::t("row.add_condition")).clicked() {
                    let id = config::fresh_rule_id(&entry.automation_draft.conditions);
                    entry.automation_draft.conditions.push(ConditionRule {
                        id,
                        action: TriggerAction::Start,
                        ..ConditionRule::default()
                    });
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(automation_dirty, egui::Button::new(i18n::t("row.apply")))
                        .on_hover_text(i18n::t("row.apply_hover"))
                        .clicked()
                    {
                        apply_draft = true;
                    }
                    if ui
                        .add_enabled(automation_dirty, egui::Button::new(i18n::t("row.discard")))
                        .on_hover_text(i18n::t("row.discard_hover"))
                        .clicked()
                    {
                        discard_draft = true;
                    }
                });
            });
        if apply_draft {
            entry.automation_draft.apply_to(&mut entry.config);
            actions.changed = true;
            actions.automation_applied = true;
        }
        if discard_draft {
            entry.automation_draft = AutomationDraft::from_config(&entry.config);
        }
        actions.move_up = move_up;
        actions.move_down = move_down;

        ui.horizontal(|ui| {
            ui.label(i18n::t("common.folder"));
            let mut selected = if !entry.config.folder.is_empty()
                && folders.iter().any(|f| f == &entry.config.folder)
            {
                entry.config.folder.clone()
            } else {
                String::new()
            };
            let selected_text = if selected.is_empty() {
                i18n::t("apps.ungrouped").to_string()
            } else {
                selected.clone()
            };
            let mut picked = false;
            egui::ComboBox::from_id_salt((entry.id, "folder"))
                .selected_text(selected_text)
                .width(140.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_value(&mut selected, String::new(), i18n::t("apps.ungrouped"))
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
    // While this row is the one being dragged, fade it toward the
    // panel background: the floating tile drawn by the caller is the
    // row in motion, and the dimmed original only marks where it
    // came from. Paint only; the row's hit-testing is unchanged.
    if let Some(payload) = egui::DragAndDrop::payload::<u64>(ui.ctx()) {
        if *payload == entry.id {
            let panel_fill = ui.visuals().panel_fill;
            let fade = egui::Color32::from_rgba_unmultiplied(
                panel_fill.r(),
                panel_fill.g(),
                panel_fill.b(),
                150,
            );
            ui.painter().rect_filled(
                inner.response.rect,
                ui.visuals().widgets.noninteractive.corner_radius,
                fade,
            );
        }
    }
    actions.rect = inner.response.rect;

    actions
}

fn trigger_combo_cell(
    ui: &mut egui::Ui,
    id_salt: (u64, &'static str),
    setting: &mut EventSetting,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(id_salt)
            .selected_text(setting.action.label())
            .width(72.0)
            .show_ui(ui, |ui| {
                for option in [
                    TriggerAction::None,
                    TriggerAction::Start,
                    TriggerAction::Stop,
                ] {
                    if ui
                        .selectable_value(&mut setting.action, option, option.label())
                        .changed()
                    {
                        changed = true;
                    }
                }
            });
        // The delay only means something next to an action; with
        // None it stays in the config, hidden, and comes back if
        // an action is picked again.
        if setting.action != TriggerAction::None {
            ui.label(i18n::t("row.delay"));
            let resp = ui
                .add(
                    egui::DragValue::new(&mut setting.delay_secs)
                        .range(0..=3600)
                        .speed(1.0),
                )
                .on_hover_text(i18n::t("row.delay_hover"));
            if resp.changed() {
                changed = true;
            }
        }
    });
    changed
}

/// One source's requirement selector in a condition rule row:
/// Any, or the source's active / inactive state labels (Connected /
/// Disconnected for the HMD, Running / Stopped for the others).
fn requirement_combo(
    ui: &mut egui::Ui,
    id_salt: (u64, &'static str, String),
    value: &mut Requirement,
    active_label: &'static str,
    inactive_label: &'static str,
) -> bool {
    let mut changed = false;
    let selected = match value {
        Requirement::Any => i18n::t("row.req_any"),
        Requirement::MustBeActive => active_label,
        Requirement::MustBeInactive => inactive_label,
    };
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(selected)
        .width(104.0)
        .show_ui(ui, |ui| {
            for (option, label) in [
                (Requirement::Any, i18n::t("row.req_any")),
                (Requirement::MustBeActive, active_label),
                (Requirement::MustBeInactive, inactive_label),
            ] {
                if ui.selectable_value(value, option, label).changed() {
                    changed = true;
                }
            }
        });
    changed
}

/// Compact summary of the non-None trigger actions, shown in the
/// Automation header while the subsection is collapsed.
pub(super) fn automation_summary(cfg: &DestinationConfig) -> String {
    let mut parts = Vec::new();
    for (label, action) in [
        (i18n::t("ctx.hmd_connect"), cfg.on_hmd_connect),
        (i18n::t("ctx.hmd_disconnect"), cfg.on_hmd_disconnect),
        (i18n::t("ctx.steamvr_start"), cfg.on_steamvr_start),
        (i18n::t("ctx.steamvr_stop"), cfg.on_steamvr_stop),
        (i18n::t("ctx.vrchat_start"), cfg.on_vrchat_start),
        (i18n::t("ctx.vrchat_exit"), cfg.on_vrchat_stop),
    ] {
        if action != TriggerAction::None {
            parts.push(format!("{label} {}", action.label()));
        }
    }
    for rule in &cfg.conditions {
        let armed = rule.action != TriggerAction::None
            && (rule.hmd != Requirement::Any
                || rule.steamvr != Requirement::Any
                || rule.vrchat != Requirement::Any);
        if armed {
            parts.push(format!(
                "{} {}",
                i18n::t("row.conditions"),
                rule.action.label()
            ));
        }
    }
    parts.join(", ")
}

/// Drop handling for one folder section while a grip drag is in progress.
/// Highlights the section when the pointer is over it and returns the
/// dragged destination id on the frame the pointer is released over it.
pub(super) fn section_drop(
    ui: &egui::Ui,
    rect: egui::Rect,
    pointer_pos: Option<egui::Pos2>,
) -> Option<u64> {
    let payload = egui::DragAndDrop::payload::<u64>(ui.ctx())?;
    let pos = pointer_pos?;
    if !rect.contains(pos) {
        return None;
    }
    ui.painter().rect_stroke(
        rect,
        4.0_f32,
        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(90, 170, 255)),
        egui::StrokeKind::Middle,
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
    fn flexible_field_tiles_the_row_and_grows_with_it() {
        // The layout contract the app rows rely on: the fixed parts
        // (head + tail + the gaps between every part) take F points,
        // measured by egui's placer at run time, and the field placed
        // last sees the rest. For any fixed total F the parts must
        // tile the row exactly — no overlap, no slack — and the field
        // must grow one-for-one with the row. Below the minimum the
        // field clamps instead of shrinking further. The F values
        // span both rows with OSC on and off; the exact totals do not
        // matter, the contract must hold for all of them.
        for (fixed, min) in [(850.0_f32, 120.0_f32), (640.0, 120.0), (570.0, 140.0)] {
            for row in [880.0_f32, 960.0, 1200.0, 1600.0] {
                let field = flexible_field_width(row - fixed, min);
                if row - fixed >= min {
                    assert_eq!(fixed + field, row, "the parts must tile the row");
                    assert_eq!(
                        flexible_field_width(row + 200.0 - fixed, min) - field,
                        200.0,
                        "the field must grow one-for-one with the row"
                    );
                } else {
                    assert_eq!(field, min, "the field must clamp at its minimum");
                }
            }
        }
        // The clamp also covers a row narrower than the fixed parts.
        assert_eq!(flexible_field_width(-10.0, 120.0), 120.0);
    }

    #[test]
    fn automation_summary_lists_only_set_actions() {
        // The expected text is in the default locale (English):
        // the tests never init a language, so i18n resolves to
        // the fallback. The composition — which entries appear,
        // in which order, joined how — is what is tested here;
        // the wording itself is covered by the i18n tests.
        let mut cfg = DestinationConfig::default();
        assert_eq!(automation_summary(&cfg), "");
        cfg.on_hmd_connect = TriggerAction::Start;
        cfg.on_steamvr_stop = TriggerAction::Start;
        assert_eq!(
            automation_summary(&cfg),
            "Connect HMD Start, Stop SteamVR Start"
        );
        // Start on launch is not automation (it moved out of the
        // subsection in revision 41) and stays out of the summary.
        cfg.start_on_launch = true;
        assert_eq!(
            automation_summary(&cfg),
            "Connect HMD Start, Stop SteamVR Start"
        );
        cfg.on_vrchat_start = TriggerAction::Start;
        cfg.on_vrchat_stop = TriggerAction::Stop;
        assert_eq!(
            automation_summary(&cfg),
            "Connect HMD Start, Stop SteamVR Start, \
                 Start VRChat Start, Exit VRChat Stop"
        );
    }
}
