use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{self, AppConfig, DestinationConfig};
use crate::exit_lifecycle::{decide_headless_flow, HeadlessFlow};
use crate::handoff::{self, HandoffEntryId, RuntimeHandoff};
use crate::i18n;
use crate::instance;
use crate::launcher::Launcher;
use crate::logger::Logger;
use crate::oscquery;
use crate::platform;
use crate::relay::{RelayController, RelayMode, RelayTarget};
use crate::triggers::{SourceStates, TriggerScheduler, TriggerSource};
use crate::watcher::HmdWatcher;

/// The longest the main loop sleeps between iterations when
/// nothing is due sooner: state changes arrive through the
/// watcher's own polling thread, so the loop only has to notice
/// them, the exit and open-GUI events, exited processes and
/// scheduler deadlines.
const MAX_LOOP_INTERVAL: Duration = Duration::from_millis(500);

/// Runs the existing runtime services without creating an eframe window.
/// Settings are read from and (only when migrations require it) saved to
/// the same config.json used by the GUI.
pub fn run(handoff: Option<RuntimeHandoff>) -> Result<(), String> {
    let console_attached = platform::attach_parent_console();
    let logger = Logger::new();
    logger.disable_in_memory_buffering();
    let config_path = config::config_file_path();
    let log_path = config_path.with_file_name("headless.log");
    rotate_headless_log_if_oversized(&log_path);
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
    let exit_watcher_active =
        instance::spawn_headless_exit_request_watcher(Arc::clone(&stop_requested));
    if !exit_watcher_active {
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
        && decide_headless_flow(
            exit_request_pending(&stop_requested, exit_watcher_active),
            false,
        ) == HeadlessFlow::Stop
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
            match launcher.adopt_existing(runtime_id, *pid, name, exe_path, job_name.clone()) {
                Ok(()) => {
                    if matches!(entry_id, HandoffEntryId::VrChat) {
                        launcher.mark_vrchat_entry(runtime_id);
                    }
                }
                Err(error) => {
                    logger.push(i18n::tf(
                        "log.launcher.handoff_adopt_failed",
                        &[("pid", &pid.to_string()), ("error", &error)],
                    ));
                }
            }
        }
    }

    if settings.destinations.is_empty() {
        logger.push(i18n::t("log.app.no_apps"));
    }

    // Keep startup ordering aligned with the GUI: the relay comes up
    // before any app that may read its OSC ports from launch arguments.
    if decide_headless_flow(
        exit_request_pending(&stop_requested, exit_watcher_active),
        false,
    ) != HeadlessFlow::Stop
    {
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
            if decide_headless_flow(
                exit_request_pending(&stop_requested, exit_watcher_active),
                false,
            ) == HeadlessFlow::Stop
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
        watcher.status().source_states()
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
    // A first-run tray notice can arrive over the handoff: the
    // GUI closed into this process before ever hiding into the
    // tray itself, so the notice is shown here, on the headless
    // tray icon. The flag is persisted before the balloon is
    // shown, so it fires at most once; with no tray icon the
    // notice stays owed and is carried back over the next
    // handoff instead.
    let tray_notice_pending_in = handoff
        .as_ref()
        .is_some_and(|state| state.tray_notice_pending);
    let tray_notice_fired =
        match tray_notice_action(tray_notice_pending_in, headless_tray.is_some()) {
            TrayNoticeAction::Fire => {
                settings.tray_notice_shown = true;
                if let Err(err) = config::save_config(&loaded.path, &settings) {
                    logger.push(err);
                }
                if let Some(tray) = &headless_tray {
                    tray.show_balloon(i18n::t("tray.notice_title"), i18n::t("tray.notice_text"));
                }
                logger.push(i18n::t("log.app.tray_notice"));
                true
            }
            TrayNoticeAction::SkipNoTray => {
                logger.push(i18n::t("log.headless.tray_notice_skipped"));
                false
            }
            TrayNoticeAction::NotPending => false,
        };
    let tray_notice_pending = tray_notice_pending_in && !tray_notice_fired;
    let mut transition_to_gui = false;
    let mut gui_request_pending = false;
    let mut gui_wait_logged = false;
    // The settings cannot change while this loop runs (nothing
    // reloads the config here), so the port list and the entry
    // list are built once instead of on every iteration.
    let app_ports: Vec<u16> = settings.destinations.iter().map(|d| d.port).collect();
    let entries: Vec<(u64, &DestinationConfig)> = settings
        .destinations
        .iter()
        .enumerate()
        .map(|(index, destination)| (runtime_entry_id(index), destination))
        .collect();

    loop {
        if decide_headless_flow(
            exit_request_pending(&stop_requested, exit_watcher_active),
            false,
        ) == HeadlessFlow::Stop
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
            if decide_headless_flow(
                exit_request_pending(&stop_requested, exit_watcher_active),
                true,
            ) == HeadlessFlow::Stop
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
                tray_notice_pending,
            };
            match instance::spawn_after_current_exit(false, &state) {
                Ok(()) => {
                    if decide_headless_flow(
                        exit_request_pending(&stop_requested, exit_watcher_active),
                        true,
                    ) == HeadlessFlow::Stop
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
        let status = watcher.status();
        launcher.poll_exits(
            &logger,
            &status.vrchat_pids,
            status.vrchat_launch_busy(),
            settings.listen_port,
            &app_ports,
        );
        let now = started_at.elapsed();

        crate::automation::handle_trigger_transition(
            &mut scheduler,
            &mut launcher,
            &logger,
            settings.listen_port,
            &entries,
            TriggerSource::Hmd,
            previous.hmd,
            status.hmd_connected,
            i18n::t("ctx.hmd_connect"),
            i18n::t("ctx.hmd_disconnect"),
            now,
        );
        crate::automation::handle_trigger_transition(
            &mut scheduler,
            &mut launcher,
            &logger,
            settings.listen_port,
            &entries,
            TriggerSource::SteamVr,
            previous.steamvr,
            status.steamvr_running,
            i18n::t("ctx.steamvr_start"),
            i18n::t("ctx.steamvr_stop"),
            now,
        );
        crate::automation::handle_trigger_transition(
            &mut scheduler,
            &mut launcher,
            &logger,
            settings.listen_port,
            &entries,
            TriggerSource::VrChat,
            previous.vrchat,
            status.vrchat_running,
            i18n::t("ctx.vrchat_start"),
            i18n::t("ctx.vrchat_exit"),
            now,
        );
        previous = status.source_states();

        crate::automation::evaluate_condition_rules(
            &mut scheduler,
            &mut launcher,
            &logger,
            settings.listen_port,
            &entries,
            status.source_states(),
            now,
        );

        for item in scheduler.take_due(now) {
            crate::automation::apply_trigger_action(
                &mut scheduler,
                &mut launcher,
                &logger,
                settings.listen_port,
                &entries,
                item.entry_id,
                item.action,
                Some(&item.context),
            );
        }
        for item in scheduler.take_due_rules(now) {
            crate::automation::apply_trigger_action(
                &mut scheduler,
                &mut launcher,
                &logger,
                settings.listen_port,
                &entries,
                item.entry_id,
                item.action,
                Some(&item.context),
            );
        }

        update_no_packet_hint(
            &mut relay,
            &logger,
            &mut relay_start_mark,
            &mut relay_rx_hint_done,
        );
        // Sleep until the next scheduler deadline when one is
        // waiting, and at most MAX_LOOP_INTERVAL otherwise, so an
        // idle headless run wakes about twice a second instead of
        // ten times.
        let sleep_for = match scheduler.next_deadline() {
            Some(deadline) => deadline
                .saturating_sub(now)
                .clamp(Duration::from_millis(20), MAX_LOOP_INTERVAL),
            None => MAX_LOOP_INTERVAL,
        };
        thread::sleep(sleep_for);
    }

    // A request may arrive just after the child was spawned. Keep the
    // normal shutdown path in that case; the child also opened the same
    // latched event before waiting for this process to exit.
    if exit_request_pending(&stop_requested, exit_watcher_active) {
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

/// The size headless.log may reach before it rotates.
const HEADLESS_LOG_CAP_BYTES: u64 = crate::logger::LOG_FILE_CAP_BYTES;

/// Keeps one previous log: when headless.log has grown past the
/// cap it is renamed to headless.log.old (replacing the older
/// one) before this run opens the file, so the pair stays bounded
/// however many runs accumulate.
fn rotate_headless_log_if_oversized(path: &std::path::Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() <= HEADLESS_LOG_CAP_BYTES {
        return;
    }
    let _ = std::fs::rename(path, path.with_extension("log.old"));
}

fn start_relay_on_launch(settings: &AppConfig, relay: &mut RelayController, logger: &Logger) {
    let has_targets = crate::relay::any_relay_targets(settings.destinations.iter());
    if crate::relay::start_auto_on_launch(
        relay,
        settings.listen_port,
        settings.auto_oscquery_fallback,
        has_targets,
        logger,
    ) {
        start_fallback(settings, relay, logger);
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
    if !crate::relay::any_relay_targets(settings.destinations.iter()) {
        logger.push(i18n::t("log.app.no_targets"));
    }
}

/// What the headless runtime does with a first-run tray notice
/// carried over the handoff: show it on its own tray icon, skip
/// it when there is no tray icon to show it on (the notice stays
/// owed), or nothing when no notice is owed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayNoticeAction {
    Fire,
    SkipNoTray,
    NotPending,
}

fn tray_notice_action(notice_pending: bool, tray_available: bool) -> TrayNoticeAction {
    match (notice_pending, tray_available) {
        (true, true) => TrayNoticeAction::Fire,
        (true, false) => TrayNoticeAction::SkipNoTray,
        (false, _) => TrayNoticeAction::NotPending,
    }
}

fn runtime_entry_id(index: usize) -> u64 {
    index as u64 + 1
}

fn exit_request_pending(stop_requested: &AtomicBool, exit_watcher_active: bool) -> bool {
    // The watcher thread sets stop_requested when the event fires, so
    // the event itself is only polled directly when that thread could
    // not be started.
    if stop_requested.load(Ordering::SeqCst)
        || (!exit_watcher_active && instance::exit_request_is_signaled())
    {
        stop_requested.store(true, Ordering::SeqCst);
        true
    } else {
        false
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
    fn tray_notice_fires_only_when_owed_and_a_tray_icon_exists() {
        assert_eq!(tray_notice_action(true, true), TrayNoticeAction::Fire);
        assert_eq!(
            tray_notice_action(true, false),
            TrayNoticeAction::SkipNoTray
        );
        assert_eq!(
            tray_notice_action(false, true),
            TrayNoticeAction::NotPending
        );
        assert_eq!(
            tray_notice_action(false, false),
            TrayNoticeAction::NotPending
        );
    }

    #[test]
    fn runtime_entry_ids_are_stable_one_based_indices() {
        assert_eq!(runtime_entry_id(0), 1);
        assert_eq!(runtime_entry_id(2), 3);
    }

    #[test]
    fn source_states_map_all_watcher_flags() {
        assert_eq!(
            crate::watcher::HmdStatus {
                hmd_connected: true,
                steamvr_running: false,
                vrchat_running: true,
                vrchat_pid: Some(42),
                vrchat_pids: vec![42],
                bootstrapper_running: false,
                vrchat_newest_pid: Some(42),
                vrchat_main_window_size: None,
                vrchat_main_window_ready: false,
                method: None,
            }
            .source_states(),
            SourceStates {
                hmd: true,
                steamvr: false,
                vrchat: true,
            }
        );
    }
}
