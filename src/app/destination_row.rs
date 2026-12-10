//! One app row's rendering and its automation subsection pieces.

use super::*;

pub(super) struct DestinationUiActions {
    pub(super) changed: bool,
    pub(super) start: bool,
    pub(super) stop: bool,
    pub(super) remove: bool,
    /// The Details header was clicked: the caller flips which
    /// row is expanded (it owns the one-open rule).
    pub(super) details_toggled: bool,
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
            details_toggled: false,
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
/// is the line width minus the head, the tail and the gaps between
/// them: the placer has already subtracted all three. The field
/// takes that width, clamped to `min`, so it grows one-for-one with
/// the column while the fixed controls keep their sizes and gaps at
/// any column width, and nothing can be pushed into anything else.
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
    is_proc_elevated: bool,
    can_move_up: bool,
    can_move_down: bool,
    owner_hwnd: usize,
    details_open: bool,
) -> DestinationUiActions {
    let mut actions = DestinationUiActions::default();

    let frame = egui::Frame::group(ui.style());

    // The row is laid out in a strip as wide as the wider of the
    // available width and the row's natural width (measured on
    // an earlier frame and kept on the entry). The name and file
    // lines anchor their fixed controls to the right edge with
    // right-to-left layouts: in a strip narrower than the
    // natural width they would keep placing leftwards past the
    // strip's left edge — inside a scroll area that region is
    // left of the content origin, where no scroll offset can
    // bring it back — and the parent placers would lay every
    // following element out from that spilled edge. In a strip
    // at least the natural width the layout is the natural one,
    // and a wider strip only grows the flexible fields.
    let strip_width = ui.available_width().max(entry.natural_width);
    let strip_rect = egui::Rect::from_min_size(
        ui.cursor().min,
        egui::vec2(strip_width, ui.available_height()),
    );
    let mut strip_ui = ui.new_child(egui::UiBuilder::new().max_rect(strip_rect));
    // The row's natural width, remeasured line by line in this
    // layout (see the end of this function): `natural_inner` is
    // the widest line's natural width inside the frame, and
    // `frame_margins` is what the frame adds around it, so the
    // stored width — an outer width, compared against the
    // width available for the whole row — is their sum.
    let mut natural_inner = 0.0_f32;
    let mut frame_margins = 0.0_f32;
    let inner = frame.show(&mut strip_ui, |ui| {
        // The width the frame gives its contents: the strip
        // minus the frame's margins, which the end of this
        // function adds back onto the inner measurement.
        frame_margins = (strip_width - ui.max_rect().width()).max(0.0);
        // The frame content's left edge: every element's
        // contribution to the natural width is its extent from
        // here, so an element inside the indented Details body
        // counts its indent as well as its own width.
        let content_left = ui.max_rect().min.x;
        // The gap between the parts of a line, for the two
        // right-to-left lines' summed natural widths.
        let item_spacing_x = ui.spacing().item_spacing.x;
        // Fill the available width so the box grows and shrinks with the
        // window instead of staying at its content width.
        ui.set_width(ui.available_width());
        // At rest the row is the name line and a Details
        // header: everything else — the OSC switches, one
        // line per field, the order controls and the folder
        // selector (the list-management parts, side by side),
        // the Automation section, and Remove — sits in the
        // Details section, so a list of rows reads as a list.
        // Inside the section the elements are stacked in
        // short lines instead of one long horizontal run, so
        // the section reads in full in a narrow column.
        let use_osc = entry.config.use_osc;
        // The name line's natural width is summed from its
        // parts (see the end of this function): the fixed
        // controls' own widths, the name field at its minimum,
        // and the gaps between the six parts. The parts are
        // collected as they are placed.
        let mut name_fixed = 0.0_f32;
        ui.horizontal(|ui| {
            let select_resp = ui.checkbox(&mut entry.selected, "");
            name_fixed += select_resp.rect.width();
            select_resp
                .on_hover_text(i18n::t("row.select_hover"))
                .widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Checkbox,
                        true,
                        i18n::t("row.select_hover"),
                    )
                });

            name_fixed += ui.label(i18n::t("row.name")).rect.width();

            // The rest of the line runs right-to-left: the
            // fixed-size controls anchor to the right edge at
            // their natural sizes, and the name field, added
            // last, takes exactly the width that remains. No
            // width is computed by subtracting an estimated
            // tail width, so widening the column grows only the
            // field, and the controls can never be pushed into
            // each other. Widgets are added in reverse visual
            // order.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Grip handle at the right end of the row. Only this
                // area starts a drag; the payload is the destination id.
                // 24x24: the previous 14x20 area was a small target
                // for starting a reorder drag.
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::drag());
                name_fixed += rect.width();
                response.dnd_set_drag_payload(entry.id);
                let response = response
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text(i18n::t("row.grip_hover"));
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Other,
                        true,
                        i18n::t("row.grip_hover"),
                    )
                });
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

                if is_proc_running {
                    // A process running with administrator
                    // rights cannot be stopped from here:
                    // the button is disabled with the reason
                    // on hover and the status says so, instead
                    // of the click failing into the log.
                    let stop_resp = ui
                        .add_enabled(!is_proc_elevated, egui::Button::new(i18n::t("common.stop")));
                    let stop_resp = if is_proc_elevated {
                        stop_resp.on_disabled_hover_text(i18n::t("row.stop_elevated_hover"))
                    } else {
                        stop_resp
                    };
                    name_fixed += stop_resp.rect.width();
                    if stop_resp.clicked() {
                        actions.stop = true;
                    }
                    let status_text = if is_proc_elevated {
                        i18n::t("row.running_unstoppable")
                    } else {
                        i18n::t("common.running")
                    };
                    name_fixed += status_label(ui, Status::Running, status_text).rect.width();
                } else {
                    let start_resp = ui.button(i18n::t("common.start"));
                    name_fixed += start_resp.rect.width();
                    if start_resp.clicked() {
                        actions.start = true;
                    }
                    name_fixed +=
                        status_label(ui, Status::NotRunning, i18n::t("common.not_running"))
                            .rect
                            .width();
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
        natural_inner = natural_inner.max(name_fixed + 120.0 + item_spacing_x * 5.0);
        // The unapplied marker rides on the Details header
        // too: while the section is closed it is the only
        // place the pending automation edits show.
        let automation_dirty = entry.automation_draft.differs_from(&entry.config);
        let mut details_title = i18n::t("row.details").to_string();
        if automation_dirty {
            details_title.push_str(i18n::t("row.auto_unapplied"));
        }
        let details_resp = egui::CollapsingHeader::new(details_title)
            .id_salt((entry.id, "details"))
            .open(Some(details_open))
            .show(ui, |ui| {
                let line_w = ui
                    .horizontal(|ui| {
                        if ui
                            .checkbox(&mut entry.config.use_osc, i18n::t("row.use_osc"))
                            .on_hover_text(i18n::t("row.use_osc_hover"))
                            .changed()
                        {
                            actions.changed = true;
                        }
                        if use_osc {
                            if ui
                                .checkbox(&mut entry.config.enabled, i18n::t("row.relay"))
                                .on_hover_text(i18n::t("row.relay_hover"))
                                .changed()
                            {
                                actions.changed = true;
                            }
                            if ui
                                .button(i18n::t("row.test_packet"))
                                .on_hover_text(i18n::t("row.test_packet_hover"))
                                .clicked()
                            {
                                actions.test_packet = true;
                            }
                        }
                        ui.min_rect().right() - content_left
                    })
                    .inner;
                natural_inner = natural_inner.max(line_w);
                // The host and port lines exist only while OSC is on:
                // with it off they held no function but still took two
                // lines of the row, shown disabled. The relay target
                // and test controls on the line above already hide the
                // same way.
                if use_osc {
                    let line_w = ui
                        .horizontal(|ui| {
                            ui.label(i18n::t("row.host"));
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut entry.config.host)
                                        .desired_width(110.0),
                                )
                                .changed()
                            {
                                actions.changed = true;
                            }
                            ui.min_rect().right() - content_left
                        })
                        .inner;
                    natural_inner = natural_inner.max(line_w);
                    let line_w = ui
                        .horizontal(|ui| {
                            ui.label(i18n::t("row.port"));
                            let port_color = invalid_field_color(
                                ui.visuals().dark_mode,
                                port_text_valid(&entry.port_text),
                            );
                            let port_resp = ui.add(
                                egui::TextEdit::singleline(&mut entry.port_text)
                                    .desired_width(56.0)
                                    .text_color_opt(port_color),
                            );
                            let port_resp = port_resp.on_hover_text(i18n::t("row.port_hover"));
                            if port_resp.changed() {
                                let normalized =
                                    crate::normalize_fullwidth_digits(&entry.port_text);
                                if normalized != entry.port_text {
                                    entry.port_text = normalized;
                                }
                                if let Ok(p) = entry.port_text.trim().parse::<u16>() {
                                    if p > 0 {
                                        entry.config.port = p;
                                        actions.changed = true;
                                    }
                                }
                            }
                            ui.min_rect().right() - content_left
                        })
                        .inner;
                    natural_inner = natural_inner.max(line_w);
                    // While the port text does not parse, say so in
                    // words under the field. The invalid text stays
                    // in the field (only a valid value is saved), so
                    // this note stays with it until it is fixed —
                    // leaving the field no longer restores the old
                    // value over what was typed.
                    if !port_text_valid(&entry.port_text) {
                        let hint = ui.label(
                            egui::RichText::new(i18n::t("common.port_invalid"))
                                .color(status_color(ui, Status::Error))
                                .small(),
                        );
                        natural_inner = natural_inner.max(hint.rect.right() - content_left);
                    }
                }
                // The file line's natural width is summed from its
                // parts like the name line's: the label and the Browse
                // button at their own widths, the file field at its
                // minimum, and the two gaps between the three parts.
                // The sum is anchored at the line's own left edge —
                // the Details indent — measured from the line's
                // placed rect.
                let mut file_fixed = 0.0_f32;
                let line_rect = ui
                    .horizontal(|ui| {
                        file_fixed += ui.label(i18n::t("row.file")).rect.width();

                        // Same layout rule as the name line: the fixed
                        // controls anchor right-to-left at their natural
                        // sizes and the file field, added last, takes the
                        // width that remains.
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let browse_resp = ui.button(i18n::t("common.browse"));
                            file_fixed += browse_resp.rect.width();
                            if browse_resp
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
                        ui.min_rect()
                    })
                    .inner;
                natural_inner = natural_inner.max(
                    line_rect.min.x - content_left + file_fixed + 140.0 + item_spacing_x * 2.0,
                );
                let line_w = ui
                    .horizontal(|ui| {
                        ui.label(i18n::t("row.args"));
                        let args_resp = ui.add(
                            egui::TextEdit::singleline(&mut entry.config.args_template)
                                .desired_width(170.0)
                                .hint_text("{RcvIp} {RcvPort}"),
                        );
                        let args_resp = args_resp.on_hover_text(i18n::t("row.args_hover"));
                        if args_resp.changed() {
                            actions.changed = true;
                        }
                        ui.min_rect().right() - content_left
                    })
                    .inner;
                natural_inner = natural_inner.max(line_w);
                let line_w = ui
                    .horizontal(|ui| {
                        ui.label(i18n::t("row.working_dir"));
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
                        ui.min_rect().right() - content_left
                    })
                    .inner;
                natural_inner = natural_inner.max(line_w);
                // Order and start-on-launch sit outside the Automation
                // subsection: ordering is list management and start-on-launch
                // is a startup setting, neither is an automation trigger.
                let mut move_up = false;
                let mut move_down = false;
                let line_w = ui
                    .horizontal(|ui| {
                        ui.label(i18n::t("row.order"));
                        if ui
                            .add_enabled(can_move_up, egui::Button::new(i18n::t("row.up")))
                            .on_hover_text(i18n::t("row.up_hover"))
                            .on_disabled_hover_text(i18n::t("row.up_disabled_hover"))
                            .clicked()
                        {
                            move_up = true;
                        }
                        if ui
                            .add_enabled(can_move_down, egui::Button::new(i18n::t("row.down")))
                            .on_hover_text(i18n::t("row.down_hover"))
                            .on_disabled_hover_text(i18n::t("row.down_disabled_hover"))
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
                        ui.min_rect().right() - content_left
                    })
                    .inner;
                natural_inner = natural_inner.max(line_w);
                let line_w = ui
                    .horizontal(|ui| {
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
                                    .selectable_value(
                                        &mut selected,
                                        String::new(),
                                        i18n::t("apps.ungrouped"),
                                    )
                                    .changed()
                                {
                                    picked = true;
                                }
                                for folder in folders {
                                    if ui
                                        .selectable_value(
                                            &mut selected,
                                            folder.clone(),
                                            folder.as_str(),
                                        )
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
                        ui.min_rect().right() - content_left
                    })
                    .inner;
                natural_inner = natural_inner.max(line_w);
                // The summary names the applied settings (the config);
                // unapplied draft edits get their own marker on the header
                // so they are visible while the section is collapsed.
                // (automation_dirty was computed above, for the Details
                // header's marker.)
                let summary = entry.automation_summary();
                let summary_empty = summary.is_empty();
                let mut header = if summary_empty {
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
                let auto_resp = egui::CollapsingHeader::new(header)
                    .id_salt((entry.id, "automation"))
                    .default_open(false)
                    .show(ui, |ui| {
                        if summary_empty {
                            ui.label(i18n::t("row.auto_note"));
                        }
                        ui.label(egui::RichText::new(i18n::t("row.apply_note")).weak());
                        // One line per event, named for its own
                        // source: the HMD connects and disconnects,
                        // SteamVR and VRChat start and stop — one
                        // shared label used to assert both verbs
                        // at once, so neither event was pinned.
                        egui::Grid::new((entry.id, "automation_grid"))
                            .num_columns(2)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                ui.label(i18n::t("row.on_hmd_connect"));
                                trigger_combo_cell(
                                    ui,
                                    (entry.id, "hmd_connect"),
                                    entry
                                        .automation_draft
                                        .event_mut(crate::triggers::TriggerSource::Hmd, true),
                                );
                                ui.end_row();

                                ui.label(i18n::t("row.on_hmd_disconnect"));
                                trigger_combo_cell(
                                    ui,
                                    (entry.id, "hmd_disconnect"),
                                    entry
                                        .automation_draft
                                        .event_mut(crate::triggers::TriggerSource::Hmd, false),
                                );
                                ui.end_row();

                                ui.label(i18n::t("row.on_steamvr_start"));
                                trigger_combo_cell(
                                    ui,
                                    (entry.id, "steamvr_start"),
                                    entry
                                        .automation_draft
                                        .event_mut(crate::triggers::TriggerSource::SteamVr, true),
                                );
                                ui.end_row();

                                ui.label(i18n::t("row.on_steamvr_stop"));
                                trigger_combo_cell(
                                    ui,
                                    (entry.id, "steamvr_stop"),
                                    entry
                                        .automation_draft
                                        .event_mut(crate::triggers::TriggerSource::SteamVr, false),
                                );
                                ui.end_row();

                                ui.label(i18n::t("row.on_vrchat_start"));
                                trigger_combo_cell(
                                    ui,
                                    (entry.id, "vrchat_start"),
                                    entry
                                        .automation_draft
                                        .event_mut(crate::triggers::TriggerSource::VrChat, true),
                                );
                                ui.end_row();

                                ui.label(i18n::t("row.on_vrchat_stop"));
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
                        // One rule per group of short lines — two
                        // requirement selectors, then the third with
                        // the action, then the delay and the remove
                        // button — instead of a six-column grid row.
                        for idx in 0..entry.automation_draft.conditions.len() {
                            let rule_id = entry.automation_draft.conditions[idx].id.clone();
                            let rule = &mut entry.automation_draft.conditions[idx];
                            ui.horizontal(|ui| {
                                ui.label(i18n::t("row.hmd"));
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_hmd", rule_id.clone()),
                                    &mut rule.hmd,
                                    i18n::t("common.connected"),
                                    i18n::t("row.req_disconnected"),
                                );
                                ui.label("SteamVR");
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_steamvr", rule_id.clone()),
                                    &mut rule.steamvr,
                                    i18n::t("common.running"),
                                    i18n::t("common.not_running"),
                                );
                            });
                            ui.horizontal(|ui| {
                                ui.label("VRChat");
                                requirement_combo(
                                    ui,
                                    (entry.id, "cond_vrchat", rule_id.clone()),
                                    &mut rule.vrchat,
                                    i18n::t("common.running"),
                                    i18n::t("common.not_running"),
                                );
                                ui.label(i18n::t("row.action"));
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
                            });
                            ui.horizontal(|ui| {
                                ui.label(i18n::t("row.delay"));
                                ui.add(
                                    egui::DragValue::new(&mut rule.delay_secs)
                                        .range(0..=3600)
                                        .speed(1.0),
                                )
                                .on_hover_text(i18n::t("row.condition_delay_hover"));
                                if ui.button(i18n::t("row.remove")).clicked() {
                                    remove_rule = Some(idx);
                                }
                            });
                            ui.add_space(4.0);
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
                                .add_enabled(
                                    automation_dirty,
                                    egui::Button::new(i18n::t("row.apply")),
                                )
                                .on_hover_text(i18n::t("row.apply_hover"))
                                .on_disabled_hover_text(i18n::t("row.apply_disabled_hover"))
                                .clicked()
                            {
                                apply_draft = true;
                            }
                            if ui
                                .add_enabled(
                                    automation_dirty,
                                    egui::Button::new(i18n::t("row.discard")),
                                )
                                .on_hover_text(i18n::t("row.discard_hover"))
                                .on_disabled_hover_text(i18n::t("row.discard_disabled_hover"))
                                .clicked()
                            {
                                discard_draft = true;
                            }
                        });
                        // The section body's own extent: its
                        // contents are all fixed-width, so the
                        // placed width is the natural width.
                        natural_inner = natural_inner.max(ui.min_rect().right() - content_left);
                    });
                // The header is a block element, not a line: its
                // width is set by its title text alone, so it
                // contributes its own extent directly.
                natural_inner =
                    natural_inner.max(auto_resp.header_response.rect.right() - content_left);
                if apply_draft {
                    entry.automation_draft.apply_to(&mut entry.config);
                    entry.refresh_automation_summary();
                    actions.changed = true;
                    actions.automation_applied = true;
                }
                if discard_draft {
                    entry.automation_draft = AutomationDraft::from_config(&entry.config);
                }
                actions.move_up = move_up;
                actions.move_down = move_down;
                // Remove sits at the bottom of the Details section,
                // away from the Start/Stop buttons on the name line
                // that are pressed over and over.
                let line_w = ui
                    .horizontal(|ui| {
                        if ui.button(i18n::t("row.remove")).clicked() {
                            actions.remove = true;
                        }
                        ui.min_rect().right() - content_left
                    })
                    .inner;
                natural_inner = natural_inner.max(line_w);
            });
        // The Details header itself is a block element like
        // the Automation header: its title sets its width.
        natural_inner = natural_inner.max(details_resp.header_response.rect.right() - content_left);
        if details_resp.header_response.clicked() {
            actions.details_toggled = true;
        }
    });
    ui.allocate_rect(inner.response.rect, egui::Sense::hover());

    // Remeasure the natural width from this frame, element by
    // element: the widest element's contribution — plus the
    // frame's margins — is the natural width. A plain line
    // contributes the extent of its placed content from the
    // frame content's left edge; the two right-to-left lines
    // (name and file) contribute a sum of their parts — the
    // fixed controls at their own widths, the flexible field
    // at its minimum, and the gaps between the parts —
    // because below their natural width their measured
    // content width is not the natural width: the field gives
    // up width instead of spilling, and the spilled tail's
    // extent is not fully reported. Block elements — the
    // Details and Automation headers and the Automation body
    // — contribute their own extents the same way. Every
    // contribution is measured from the element itself, never
    // inferred from the content's union width: the union's
    // width is set by the strip whenever a flexible field has
    // grown into it, and attributing that width to a line by
    // matching numbers made the measurement alternate between
    // two values on successive frames whenever a header was
    // the widest element. (An earlier form subtracted both
    // fields' combined growth from the frame's width, which
    // under-counted whenever both fields had grown: each
    // field's growth belongs to its own line.) A changed
    // measurement asks for a repaint, so a row first drawn in
    // a too-narrow strip is laid out again at its natural
    // width on the next frame instead of staying spilled.
    let natural = (natural_inner + frame_margins).max(0.0);
    if (natural - entry.natural_width).abs() > 0.5 {
        entry.natural_width = natural;
        ui.ctx().request_repaint();
    }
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
        egui::Stroke::new(2.0_f32, status_color(ui, Status::Accent)),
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

    fn scroll_test_entry(id: u64) -> DestinationEntry {
        let mut cfg = crate::config::DestinationConfig::default();
        cfg.name = "ToN".to_string();
        cfg.exe_path = "C:\\Program Files (x86)\\SomeApp\\some-app.exe".to_string();
        cfg.args_template = "{RcvIp} {RcvPort}".to_string();
        cfg.use_osc = true;
        cfg.enabled = true;
        cfg.port = 9005;
        DestinationEntry::from_config(id, cfg)
    }

    /// A test context with a real font loaded. The app builds
    /// eframe without bundled fonts, so a default context has
    /// none and every text measures about zero width — a row
    /// measured that way exercises nothing. The first readable
    /// candidate wins (DejaVu Sans on this Linux host, Segoe UI
    /// or Arial on Windows); the boolean reports whether one
    /// was found, and the width assertions that need real text
    /// are gated on it.
    fn font_context() -> (egui::Context, bool) {
        const CANDIDATES: &[&str] = &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "C:\\Windows\\Fonts\\segoeui.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
        ];
        let ctx = egui::Context::default();
        for path in CANDIDATES {
            if let Ok(bytes) = std::fs::read(path) {
                let mut fonts = egui::FontDefinitions::default();
                fonts.font_data.insert(
                    "test-font".to_owned(),
                    std::sync::Arc::new(egui::FontData::from_owned(bytes)),
                );
                fonts
                    .families
                    .entry(egui::FontFamily::Proportional)
                    .or_default()
                    .insert(0, "test-font".to_owned());
                fonts
                    .families
                    .entry(egui::FontFamily::Monospace)
                    .or_default()
                    .push("test-font".to_owned());
                ctx.set_fonts(fonts);
                return (ctx, true);
            }
        }
        (ctx, false)
    }

    /// Regression test: the name and file rows anchor their
    /// fixed controls to the right edge with right-to-left
    /// layouts. In a scroll column narrower than the row's
    /// natural width they used to keep placing leftwards past
    /// the content origin — a region no scroll offset can
    /// reach — and every following element was laid out from
    /// that spilled edge. The row now lays out in a strip at
    /// least its natural width starting at the content's left
    /// edge, so the whole row sits inside the scrollable range
    /// at any column width, and fills the column as before when
    /// it fits. The runs use a real font (see font_context):
    /// with no font loaded, text measures about zero width and
    /// none of this is exercised.
    #[test]
    fn app_rows_stay_inside_the_scroll_range_at_any_column_width() {
        // One settled run at a column width: the two rows' frame
        // rects relative to the content origin, the content size
        // the scroll area reports, its inner width, and the
        // first entry's settled stored natural width.
        fn run(col: f32) -> (Vec<egui::Rect>, egui::Vec2, f32, f32) {
            let mut entries = vec![scroll_test_entry(1), scroll_test_entry(2)];
            let (ctx, _) = font_context();
            let mut measured = None;
            // The natural width is measured on one frame and
            // drives the strip from the next; run enough passes
            // for every column to settle.
            for pass in 0..8 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(col + 64.0, 800.0),
                    )),
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    let resp = ui.scope_builder(
                        egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                            egui::pos2(8.0, 8.0),
                            egui::vec2(col, 700.0),
                        )),
                        |ui| {
                            let out = egui::ScrollArea::both()
                                .id_salt("apps_scroll")
                                .auto_shrink([false, false])
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                                )
                                .show(ui, |ui| {
                                    let origin = ui.max_rect().min;
                                    let mut frames = Vec::new();
                                    for entry in entries.iter_mut() {
                                        let actions = show_destination(
                                            ui,
                                            entry,
                                            &[],
                                            false,
                                            false,
                                            true,
                                            true,
                                            0,
                                            true,
                                        );
                                        frames.push(egui::Rect::from_min_max(
                                            egui::pos2(
                                                actions.rect.min.x - origin.x,
                                                actions.rect.min.y - origin.y,
                                            ),
                                            egui::pos2(
                                                actions.rect.max.x - origin.x,
                                                actions.rect.max.y - origin.y,
                                            ),
                                        ));
                                        ui.add_space(4.0);
                                    }
                                    frames
                                });
                            (out.inner, out.content_size, out.inner_rect.width())
                        },
                    );
                    if pass == 7 {
                        measured = Some(resp.inner);
                    }
                });
            }
            let (frames, content_size, inner_width) = measured.expect("the last pass is measured");
            (frames, content_size, inner_width, entries[0].natural_width)
        }

        let (_, fonts_loaded) = font_context();

        // At the narrowest column the strip is the natural width
        // itself; that run defines it for the wider columns. The
        // frame width there is derived independently of the
        // stored measurement: a fresh entry starts with no
        // stored width, so its strip is the column itself, both
        // fields sit at their minimums, and the frame's width
        // is the row's natural width by construction.
        let (frames, _, _, _) = run(100.0);
        let natural = frames[0].width();
        if fonts_loaded {
            // Real text has real width: with the test font the
            // row's natural width is several hundred points. A
            // value near zero would mean the font did not load
            // and the assertions below measured nothing.
            assert!(
                natural > 250.0,
                "natural width {natural:.1} is too small for a loaded font"
            );
        }

        for col in [900.0_f32, 545.0, 400.0, 200.0, 100.0] {
            let (frames, content_size, inner_width, stored_natural) = run(col);
            if fonts_loaded {
                // The settled stored natural width — the value
                // that sizes the strip — is the same at every
                // column width and matches the independently
                // derived frame width above. (An earlier form
                // measured it per line from the fields' growth
                // and under-counted at wide columns, where both
                // fields had grown.)
                assert!(
                    (stored_natural - natural).abs() <= 1.5,
                    "col {col}: settled natural is {stored_natural:.1}, derived {natural:.1}",
                );
            }
            assert_eq!(frames.len(), 2);
            for frame in &frames {
                // Nothing left of the content origin: that region
                // is unreachable by any scroll offset.
                assert!(
                    frame.min.x >= -0.5,
                    "col {col}: row starts at {:.1} relative to the content origin",
                    frame.min.x,
                );
                // The whole row inside the scrollable range: at
                // some offset in 0..=(content - viewport) every
                // part of it is visible.
                assert!(
                    frame.max.x <= content_size.x + 0.5,
                    "col {col}: row ends at {:.1}, content is {:.1} wide",
                    frame.max.x,
                    content_size.x,
                );
            }
            // The rows still stack downwards.
            assert!(
                frames[1].min.y > frames[0].min.y,
                "col {col}: rows overlap vertically"
            );
            if col > natural {
                // Wider than the natural width: the row fills
                // the column exactly, as it did before the strip.
                assert!(
                    (frames[0].width() - inner_width).abs() <= 1.0,
                    "col {col}: row is {:.1} wide in a {:.1} column",
                    frames[0].width(),
                    inner_width,
                );
            } else {
                // Narrower: the row keeps its natural width.
                assert!(
                    (frames[0].width() - natural).abs() <= 1.0,
                    "col {col}: row is {:.1} wide, natural is {natural:.1}",
                    frames[0].width(),
                );
            }
        }
    }

    /// Regression test: with the Details section open and a
    /// long Automation summary, the Automation header is the
    /// widest element of the row, and its width is set by its
    /// text, not by the strip. The end-of-layout union check
    /// attributed the union's growth to the name or file line
    /// by matching widths, so when the strip happened to be
    /// exactly the header's width the header's span was read
    /// as the name line's and its growth subtracted — the
    /// measured natural width alternated between two values
    /// on successive frames and every frame asked for a
    /// repaint. The measurement now takes each block element's
    /// own extent, so the stored width settles and is the same
    /// at every column width.
    #[test]
    fn natural_width_settles_with_a_long_automation_header() {
        use crate::config::TriggerAction;

        fn run(col: f32) -> Vec<f32> {
            let mut cfg = crate::config::DestinationConfig::default();
            cfg.name = "ToN".to_string();
            cfg.exe_path = "C:\\Program Files (x86)\\SomeApp\\some-app.exe".to_string();
            cfg.args_template = "{RcvIp} {RcvPort}".to_string();
            cfg.use_osc = true;
            cfg.enabled = true;
            cfg.port = 9005;
            // Every event set: the summary names them all, so
            // the Automation header is long — the widest element
            // of the row.
            cfg.on_hmd_connect = TriggerAction::Start;
            cfg.on_hmd_disconnect = TriggerAction::Stop;
            cfg.on_steamvr_start = TriggerAction::Start;
            cfg.on_steamvr_stop = TriggerAction::Stop;
            cfg.on_vrchat_start = TriggerAction::Start;
            cfg.on_vrchat_stop = TriggerAction::Stop;
            let mut entry = DestinationEntry::from_config(1, cfg);
            let (ctx, _) = font_context();
            let mut widths = Vec::new();
            for _ in 0..16 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(col + 64.0, 800.0),
                    )),
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    ui.scope_builder(
                        egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                            egui::pos2(8.0, 8.0),
                            egui::vec2(col, 700.0),
                        )),
                        |ui| {
                            egui::ScrollArea::both()
                                .id_salt("apps_scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    show_destination(
                                        ui,
                                        &mut entry,
                                        &[],
                                        false,
                                        false,
                                        true,
                                        true,
                                        0,
                                        true,
                                    );
                                });
                        },
                    );
                });
                widths.push(entry.natural_width);
            }
            widths
        }

        let (_, fonts_loaded) = font_context();
        if !fonts_loaded {
            // Without a real font every text measures about
            // zero width and the header is never the widest
            // element: the scenario does not arise.
            return;
        }
        let mut settled: Option<f32> = None;
        for col in [900.0_f32, 700.0, 545.0, 400.0, 300.0, 200.0, 100.0] {
            let widths = run(col);
            let tail = &widths[widths.len() - 6..];
            let first = tail[0];
            assert!(
                tail.iter().all(|w| (*w - first).abs() <= 0.5),
                "col {col}: natural width does not settle: {widths:?}",
            );
            match settled {
                None => settled = Some(first),
                Some(w) => assert!(
                    (first - w).abs() <= 1.5,
                    "col {col}: settled natural is {first:.1}, other columns gave {w:.1}",
                ),
            }
        }
    }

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
}
