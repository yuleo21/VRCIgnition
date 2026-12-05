use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{self, AppConfig, DestinationConfig, TriggerAction};
use crate::exit_lifecycle::{decide_headless_flow, HeadlessFlow};
use crate::handoff::{self, HandoffEntryId, RuntimeHandoff};
use crate::i18n;
use crate::instance;
use crate::launcher::Launcher;
use crate::logger::Logger;
use crate::oscquery;
use crate::platform;
use crate::relay::{RelayController, RelayMode, RelayTarget, StartOutcome};
use crate::triggers::{SourceStates, TriggerScheduler, TriggerSource};
use crate::watcher::{HmdStatus, HmdWatcher};

const LOOP_INTERVAL: Duration = Duration::from_millis(100);

/// Runs the existing runtime services without creating an eframe window.
/// Settings are read from and (only when migrations require it) saved to
/// the same config.json used by the GUI.
pub fn run(handoff: Option<RuntimeHandoff>) -> Result<(), String> {
    let console_attached = platform::attach_parent_console();
    let logger = Logger::new();
    logger.disable_in_memory_buffering();
    let config_path = config::config_file_path();
    let log_path = config_path.with_file_name("headless.log");
    // English on purpose: this error returns before i18n::init
    // runs and reaches only the terminal.
    logger
        .set_log_file(&log_path)
        .map_err(|err| format!("could not open headless log {}: {err}", log_path.display()))?;

    let installer_language = platform::installer_language();
    i18n::init(i18n::resolve_language(
        None,
        installer_language.as_deref(),
        platform::os_is_japanese(),
    ));
    if !instance::check_single_instance() {
        logger.push(i18n::t("instance.already_running"));
        return Ok(());
    }

    // Start watching before loading settings or preparing runtime services.
    // The event is manual-reset, so a Setup request arriving just before
    // this thread begins waiting remains available to the watcher.
    let stop_requested = Arc::new(AtomicBool::new(false));
    if !instance::spawn_headless_exit_request_watcher(Arc::clone(&stop_requested)) {
        logger.push(i18n::t("log.instance.exit_event_failed"));
    }

    let loaded = config::load_config();
    let config_needs_save = loaded.needs_save;
    let mut settings = loaded.config;
    let ui_language = settings.ui_language.as_str();
    let config_language = if ui_language.is_empty() {
        None
    } else {
        Some(ui_language)
    };
    let installer_language = if config_language.is_none() {
        installer_language
    } else {
        None
    };
    i18n::init(i18n::resolve_language(
        config_language,
        installer_language.as_deref(),
        platform::os_is_japanese(),
    ));

    if !console_attached {
        logger.push(i18n::t("log.headless.no_console"));
    }

    if let Some(warning) = loaded.warning {
        logger.push(warning);
    }

    let ids_assigned = settings.assign_missing_ids();
    let defaults_normalized = settings.normalize_profile_defaults();
    if ids_assigned > 0 || defaults_normalized || config_needs_save {
        if let Err(err) = config::save_config(&loaded.path, &settings) {
            logger.push(err);
        }
    }

    let signal_flag = Arc::clone(&stop_requested);
    if let Err(err) = ctrlc::set_handler(move || signal_flag.store(true, Ordering::SeqCst)) {
        let message = i18n::tf("log.headless.ctrlc_failed", &[("error", &err.to_string())]);
        logger.push(&message);
        return Err(message);
    }
    if handoff.is_none()
        && decide_headless_flow(exit_request_pending(&stop_requested), false) == HeadlessFlow::Stop
    {
        logger.push(i18n::t("log.headless.stopped"));
        return Ok(());
    }

    logger.push(i18n::t("log.headless.started"));

    let mut relay = RelayController::new(logger.clone(), None);
    let targets: Vec<RelayTarget> = settings
        .destinations
        .iter()
        .filter(|destination| destination.use_osc && destination.enabled)
        .map(|destination| {
            RelayTarget::new(
                destination.name.clone(),
                destination.host.clone(),
                destination.port,
                destination.enabled,
            )
        })
        .collect();
    relay.update_targets(targets);

    let watcher = HmdWatcher::start(settings.watch_interval_ms, logger.clone(), None);
    let mut launcher = Launcher::default();
    if let Some(handoff) = &handoff {
        let destination_ids: Vec<(String, u64)> = settings
            .destinations
            .iter()
            .enumerate()
            .map(|(index, destination)| (destination.id.clone(), runtime_entry_id(index)))
            .collect();
        for (entry_id, pid, job_name) in &handoff.processes {
            let Some(runtime_id) =
                handoff::runtime_id_for_entry(entry_id, u64::MAX, &destination_ids)
            else {
                continue;
            };
            let (name, exe_path) = match entry_id {
                HandoffEntryId::VrChat => ("VRChat".to_string(), "VRChat.exe".to_string()),
                HandoffEntryId::Destination(config_id) => {
                    let Some(destination) = settings
                        .destinations
                        .iter()
                        .find(|destination| &destination.id == config_id)
                    else {
                        continue;
                    };
                    (destination.name.clone(), destination.exe_path.clone())
                }
            };
            if let Err(error) =
                launcher.adopt_existing(runtime_id, *pid, name, exe_path, job_name.clone())
            {
                logger.push(i18n::tf(
                    "log.launcher.handoff_adopt_failed",
                    &[("pid", &pid.to_string()), ("error", &error)],
                ));
            }
        }
    }

    if settings.destinations.is_empty() {
        logger.push(i18n::t("log.app.no_apps"));
    }

    // Keep startup ordering aligned with the GUI: the relay comes up
    // before any app that may read its OSC ports from launch arguments.
    if decide_headless_flow(exit_request_pending(&stop_requested), false) != HeadlessFlow::Stop {
        match handoff.as_ref() {
            Some(state) => match state.relay_mode {
                Some(RelayMode::Fixed) => start_relay_on_launch(&settings, &mut relay, &logger),
                Some(RelayMode::OscQueryFallback) => start_fallback(&settings, &mut relay, &logger),
                None => {}
            },
            None if settings.auto_start_relay => {
                start_relay_on_launch(&settings, &mut relay, &logger)
            }
            None => {}
        }
    }
    if handoff.is_none() {
        for (index, destination) in settings.destinations.iter().enumerate() {
            if decide_headless_flow(exit_request_pending(&stop_requested), false)
                == HeadlessFlow::Stop
            {
                break;
            }
            if destination.start_on_launch {
                launcher.start(
                    runtime_entry_id(index),
                    destination,
                    settings.listen_port,
                    &logger,
                );
            }
        }
    }

    let mut scheduler = TriggerScheduler::new();
    if handoff.is_some() {
        watcher.wait_for_initial_poll(Duration::from_secs(2));
    }
    let mut previous = if handoff.is_some() {
        source_states(watcher.status())
    } else {
        SourceStates::default()
    };
    let started_at = Instant::now();
    let mut relay_start_mark: Option<(Instant, u64)> = None;
    let mut relay_rx_hint_done = false;
    let open_gui_event = instance::create_open_gui_request_event();
    let headless_tray = if settings.minimize_to_tray {
        let tray =
            crate::tray::TrayIcon::spawn_headless(Arc::clone(&stop_requested), logger.clone());
        if tray.is_none() {
            logger.push(i18n::t("log.app.tray_icon_failed"));
        }
        tray
    } else {
        None
    };
    let mut transition_to_gui = false;
    let mut gui_request_pending = false;
    let mut gui_wait_logged = false;

    loop {
        if decide_headless_flow(exit_request_pending(&stop_requested), false) == HeadlessFlow::Stop
        {
            break;
        }
        if open_gui_event.as_ref().is_some_and(|event| event.poll()) {
            gui_request_pending = true;
        }
        if gui_request_pending && scheduler.has_pending_actions() && !gui_wait_logged {
            logger.push(i18n::t("log.headless.gui_handoff_waiting"));
            gui_wait_logged = true;
        }
        if gui_request_pending && !scheduler.has_pending_actions() {
            if decide_headless_flow(exit_request_pending(&stop_requested), true)
                == HeadlessFlow::Stop
            {
                break;
            }
            let relay_mode = if relay.is_running() {
                relay.mode()
            } else {
                None
            };
            let destination_ids: Vec<(u64, String)> = settings
                .destinations
                .iter()
                .enumerate()
                .map(|(index, destination)| (runtime_entry_id(index), destination.id.clone()))
                .collect();
            let state = RuntimeHandoff {
                relay_mode,
                processes: handoff::stable_processes(
                    launcher.running_processes(),
                    u64::MAX,
                    &destination_ids,
                ),
            };
            match instance::spawn_after_current_exit(false, &state) {
                Ok(()) => {
                    if decide_headless_flow(exit_request_pending(&stop_requested), true)
                        == HeadlessFlow::Stop
                    {
                        stop_requested.store(true, Ordering::SeqCst);
                    } else {
                        transition_to_gui = true;
                    }
                    break;
                }
                Err(error) => logger.push(i18n::tf(
                    "log.headless.gui_handoff_failed",
                    &[("error", &error)],
                )),
            }
            if !transition_to_gui {
                gui_request_pending = false;
                gui_wait_logged = false;
            }
        }
        launcher.poll_exits(&logger);
        let status = watcher.status();
        let now = started_at.elapsed();

        handle_trigger_transition(
            &mut scheduler,
            TriggerTransition {
                source: TriggerSource::Hmd,
                was_active: previous.hmd,
                is_active: status.hmd_connected,
                rise_label: i18n::t("ctx.hmd_connect"),
                fall_label: i18n::t("ctx.hmd_disconnect"),
                destinations: &settings.destinations,
                now,
                listen_port: settings.listen_port,
            },
            &mut launcher,
            &logger,
            |destination| {
                (
                    destination.on_hmd_connect,
                    destination.on_hmd_connect_delay_secs,
                )
            },
            |destination| {
                (
                    destination.on_hmd_disconnect,
                    destination.on_hmd_disconnect_delay_secs,
                )
            },
        );
        handle_trigger_transition(
            &mut scheduler,
            TriggerTransition {
                source: TriggerSource::SteamVr,
                was_active: previous.steamvr,
                is_active: status.steamvr_running,
                rise_label: i18n::t("ctx.steamvr_start"),
                fall_label: i18n::t("ctx.steamvr_stop"),
                destinations: &settings.destinations,
                now,
                listen_port: settings.listen_port,
            },
            &mut launcher,
            &logger,
            |destination| {
                (
                    destination.on_steamvr_start,
                    destination.on_steamvr_start_delay_secs,
                )
            },
            |destination| {
                (
                    destination.on_steamvr_stop,
                    destination.on_steamvr_stop_delay_secs,
                )
            },
        );
        handle_trigger_transition(
            &mut scheduler,
            TriggerTransition {
                source: TriggerSource::VrChat,
                was_active: previous.vrchat,
                is_active: status.vrchat_running,
                rise_label: i18n::t("ctx.vrchat_start"),
                fall_label: i18n::t("ctx.vrchat_exit"),
                destinations: &settings.destinations,
                now,
                listen_port: settings.listen_port,
            },
            &mut launcher,
            &logger,
            |destination| {
                (
                    destination.on_vrchat_start,
                    destination.on_vrchat_start_delay_secs,
                )
            },
            |destination| {
                (
                    destination.on_vrchat_stop,
                    destination.on_vrchat_stop_delay_secs,
                )
            },
        );
        previous = source_states(status);

        let condition_context = i18n::t("row.conditions");
        let rules: Vec<(u64, &crate::config::ConditionRule)> = settings
            .destinations
            .iter()
            .enumerate()
            .flat_map(|(index, destination)| {
                destination
                    .conditions
                    .iter()
                    .map(move |rule| (runtime_entry_id(index), rule))
            })
            .collect();
        let condition_outcome =
            scheduler.evaluate_conditions(rules, source_states(status), condition_context, now);
        for item in &condition_outcome.scheduled {
            if let Some(destination) = destination_for_id(&settings.destinations, item.entry_id) {
                let seconds = item.delay_secs.to_string();
                logger.push(i18n::tf(
                    "log.app.trigger_delayed",
                    &[
                        ("name", &destination.name),
                        ("context", condition_context),
                        ("action", item.action.label()),
                        ("seconds", &seconds),
                    ],
                ));
            }
        }
        for item in condition_outcome.due {
            apply_trigger_action(
                item.entry_id,
                item.action,
                Some(&item.context),
                &settings.destinations,
                settings.listen_port,
                &mut launcher,
                &logger,
            );
        }

        for item in scheduler.take_due(now) {
            apply_trigger_action(
                item.entry_id,
                item.action,
                Some(&item.context),
                &settings.destinations,
                settings.listen_port,
                &mut launcher,
                &logger,
            );
        }
        for item in scheduler.take_due_rules(now) {
            apply_trigger_action(
                item.entry_id,
                item.action,
                Some(&item.context),
                &settings.destinations,
                settings.listen_port,
                &mut launcher,
                &logger,
            );
        }

        update_no_packet_hint(
            &mut relay,
            &logger,
            &mut relay_start_mark,
            &mut relay_rx_hint_done,
        );
        thread::sleep(LOOP_INTERVAL);
    }

    // A request may arrive just after the child was spawned. Keep the
    // normal shutdown path in that case; the child also opened the same
    // latched event before waiting for this process to exit.
    if exit_request_pending(&stop_requested) {
        transition_to_gui = false;
    }
    if settings.stop_apps_on_exit && !transition_to_gui {
        launcher.stop_all(&logger);
    }
    if let Some(tray) = headless_tray {
        tray.shutdown();
    }
    relay.stop();
    logger.push(i18n::t("log.headless.stopped"));
    drop(watcher);
    Ok(())
}

fn start_relay_on_launch(settings: &AppConfig, relay: &mut RelayController, logger: &Logger) {
    match relay.start(settings.listen_port) {
        StartOutcome::Started => {
            logger.push(i18n::t("log.app.auto_started"));
            log_no_relay_targets_hint(settings, logger);
        }
        StartOutcome::PortInUse(conflict) => {
            if conflict.owner_is_self {
                logger.push(i18n::t("log.app.auto_skipped_self"));
            } else if settings.auto_oscquery_fallback {
                logger.push(i18n::t("log.app.auto_fallback"));
                start_fallback(settings, relay, logger);
            } else {
                logger.push(i18n::t("log.app.auto_skipped_confirm"));
            }
        }
        StartOutcome::Failed => logger.push(i18n::t("log.app.auto_failed")),
    }
}

fn start_fallback(settings: &AppConfig, relay: &mut RelayController, logger: &Logger) {
    let resolved = oscquery::resolve_advertised(&settings.advertised_address_override);
    if let Some(text) = &resolved.invalid {
        logger.push(i18n::tf("log.app.invalid_override", &[("text", text)]));
    }
    match relay.start_fallback(settings.listen_port, resolved.ip, resolved.is_override) {
        Ok(_) => log_no_relay_targets_hint(settings, logger),
        Err(message) => logger.push(message),
    }
}

fn log_no_relay_targets_hint(settings: &AppConfig, logger: &Logger) {
    if !settings
        .destinations
        .iter()
        .any(|destination| destination.use_osc && destination.enabled)
    {
        logger.push(i18n::t("log.app.no_targets"));
    }
}

struct TriggerTransition<'a> {
    source: TriggerSource,
    was_active: bool,
    is_active: bool,
    rise_label: &'a str,
    fall_label: &'a str,
    destinations: &'a [DestinationConfig],
    now: Duration,
    listen_port: u16,
}

fn handle_trigger_transition<OnRise, OnFall>(
    scheduler: &mut TriggerScheduler,
    transition: TriggerTransition<'_>,
    launcher: &mut Launcher,
    logger: &Logger,
    on_rise: OnRise,
    on_fall: OnFall,
) where
    OnRise: Fn(&DestinationConfig) -> (TriggerAction, u32),
    OnFall: Fn(&DestinationConfig) -> (TriggerAction, u32),
{
    let TriggerTransition {
        source,
        was_active,
        is_active,
        rise_label,
        fall_label,
        destinations,
        now,
        listen_port,
    } = transition;
    let (label, action_of) = if !was_active && is_active {
        (
            rise_label,
            &on_rise as &dyn Fn(&DestinationConfig) -> (TriggerAction, u32),
        )
    } else if was_active && !is_active {
        (
            fall_label,
            &on_fall as &dyn Fn(&DestinationConfig) -> (TriggerAction, u32),
        )
    } else {
        return;
    };
    let entries = destinations
        .iter()
        .enumerate()
        .map(|(index, destination)| {
            let (action, delay_secs) = action_of(destination);
            (runtime_entry_id(index), action, delay_secs)
        })
        .collect::<Vec<_>>();
    let outcome = scheduler.on_transition(source, label, entries, now);
    for item in &outcome.scheduled {
        if let Some(destination) = destination_for_id(destinations, item.entry_id) {
            let seconds = item.delay_secs.to_string();
            logger.push(i18n::tf(
                "log.app.trigger_delayed",
                &[
                    ("name", &destination.name),
                    ("context", label),
                    ("action", item.action.label()),
                    ("seconds", &seconds),
                ],
            ));
        }
    }
    for item in outcome.due {
        apply_trigger_action(
            item.entry_id,
            item.action,
            Some(&item.context),
            destinations,
            listen_port,
            launcher,
            logger,
        );
    }
}

fn apply_trigger_action(
    entry_id: u64,
    action: TriggerAction,
    context: Option<&str>,
    destinations: &[DestinationConfig],
    listen_port: u16,
    launcher: &mut Launcher,
    logger: &Logger,
) {
    let Some(destination) = destination_for_id(destinations, entry_id) else {
        return;
    };
    match action {
        TriggerAction::None => {}
        TriggerAction::Start => {
            if !launcher.is_running(entry_id) {
                launcher.start(entry_id, destination, listen_port, logger);
            } else if let Some(context) = context {
                logger.push(i18n::tf(
                    "log.app.start_skipped",
                    &[("name", &destination.name), ("context", context)],
                ));
            }
        }
        TriggerAction::Stop => {
            if launcher.is_running(entry_id) {
                launcher.stop(entry_id, &destination.name, logger);
            } else if let Some(context) = context {
                logger.push(i18n::tf(
                    "log.app.stop_skipped",
                    &[("name", &destination.name), ("context", context)],
                ));
            }
        }
    }
}

fn destination_for_id(
    destinations: &[DestinationConfig],
    entry_id: u64,
) -> Option<&DestinationConfig> {
    destinations
        .iter()
        .enumerate()
        .find(|(index, _)| runtime_entry_id(*index) == entry_id)
        .map(|(_, destination)| destination)
}

fn runtime_entry_id(index: usize) -> u64 {
    index as u64 + 1
}

fn exit_request_pending(stop_requested: &AtomicBool) -> bool {
    if stop_requested.load(Ordering::SeqCst) || instance::exit_request_is_signaled() {
        stop_requested.store(true, Ordering::SeqCst);
        true
    } else {
        false
    }
}

fn source_states(status: HmdStatus) -> SourceStates {
    SourceStates {
        hmd: status.hmd_connected,
        steamvr: status.steamvr_running,
        vrchat: status.vrchat_running,
    }
}

fn update_no_packet_hint(
    relay: &mut RelayController,
    logger: &Logger,
    start_mark: &mut Option<(Instant, u64)>,
    hint_done: &mut bool,
) {
    if relay.is_running() {
        match start_mark {
            None => {
                *start_mark = Some((Instant::now(), relay.stats().rx()));
                *hint_done = false;
            }
            Some((started, rx_at_start)) if !*hint_done => {
                if started.elapsed() >= Duration::from_secs(30) {
                    if relay.stats().rx() == *rx_at_start {
                        logger.push(i18n::t("log.app.no_packets"));
                    }
                    *hint_done = true;
                }
            }
            Some(_) => {}
        }
    } else {
        *start_mark = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_entry_ids_are_stable_one_based_indices() {
        assert_eq!(runtime_entry_id(0), 1);
        assert_eq!(runtime_entry_id(2), 3);
    }

    #[test]
    fn source_states_map_all_watcher_flags() {
        assert_eq!(
            source_states(HmdStatus {
                hmd_connected: true,
                steamvr_running: false,
                vrchat_running: true,
                method: None,
            }),
            SourceStates {
                hmd: true,
                steamvr: false,
                vrchat: true,
            }
        );
    }
}
