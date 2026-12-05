//! Automation execution shared by the GUI and the headless
//! runtime: applying one trigger action, running a source
//! transition through the scheduler, and evaluating condition
//! rules. The two runtimes differ only in how an entry id maps
//! to a config, so both pass a flat (id, config) list and this
//! module does the rest.

use std::time::Duration;

use crate::config::{DestinationConfig, TriggerAction};
use crate::i18n;
use crate::launcher::Launcher;
use crate::logger::Logger;
use crate::triggers::{SourceStates, TriggerScheduler, TriggerSource};

/// The config an entry id stands for in the flat list both
/// runtimes pass in.
pub fn config_for<'a>(
    entries: &[(u64, &'a DestinationConfig)],
    entry_id: u64,
) -> Option<&'a DestinationConfig> {
    entries
        .iter()
        .find(|(id, _)| *id == entry_id)
        .map(|(_, config)| *config)
}

/// Applies a Start/Stop to one app. `context` names the event
/// behind an automatic (trigger) action; when it is set, a skipped
/// action is logged with its reason, so a trigger that did nothing
/// is visible instead of silent. Manual actions pass None: the
/// user clicked the button and sees the result directly. A manual
/// action also supersedes whatever the app's triggers were still
/// waiting to do (SPEC 2.4), which is why the scheduler is here.
#[allow(clippy::too_many_arguments)]
pub fn apply_trigger_action(
    scheduler: &mut TriggerScheduler,
    launcher: &mut Launcher,
    logger: &Logger,
    listen_port: u16,
    entries: &[(u64, &DestinationConfig)],
    entry_id: u64,
    action: TriggerAction,
    context: Option<&str>,
) {
    if context.is_none() {
        scheduler.cancel_app(entry_id);
    }
    let Some(config) = config_for(entries, entry_id) else {
        return;
    };
    match action {
        TriggerAction::None => {}
        TriggerAction::Start => {
            if !launcher.is_running(entry_id) {
                launcher.start(entry_id, config, listen_port, logger);
            } else if let Some(context) = context {
                logger.push(i18n::tf(
                    "log.app.start_skipped",
                    &[("name", &config.name), ("context", context)],
                ));
            }
        }
        TriggerAction::Stop => {
            if launcher.is_running(entry_id) {
                launcher.stop(entry_id, &config.name, logger);
            } else if let Some(context) = context {
                // "Not running" alone reads as if the app were
                // closed; it may well be running, just not started
                // by this launcher (which is why it is not stopped).
                logger.push(i18n::tf(
                    "log.app.stop_skipped",
                    &[("name", &config.name), ("context", context)],
                ));
            }
        }
    }
}

/// Logs the actions a scheduler pass just scheduled, naming the
/// configured delay itself rather than a remainder recomputed
/// against a second clock reading (the recompute truncated: a
/// 30-second delay logged as 29). The deadline was always right;
/// only the log line was off.
fn log_scheduled(
    logger: &Logger,
    entries: &[(u64, &DestinationConfig)],
    scheduled: &[(u64, TriggerAction, u32)],
    context: &str,
) {
    for (entry_id, action, delay_secs) in scheduled {
        if let Some(config) = config_for(entries, *entry_id) {
            let seconds = delay_secs.to_string();
            logger.push(i18n::tf(
                "log.app.trigger_delayed",
                &[
                    ("name", &config.name),
                    ("context", context),
                    ("action", action.label()),
                    ("seconds", &seconds),
                ],
            ));
        }
    }
}

/// Runs one source's rise/fall transition through the scheduler
/// and applies whatever came due at once.
#[allow(clippy::too_many_arguments)]
pub fn handle_trigger_transition(
    scheduler: &mut TriggerScheduler,
    launcher: &mut Launcher,
    logger: &Logger,
    listen_port: u16,
    entries: &[(u64, &DestinationConfig)],
    source: TriggerSource,
    was_active: bool,
    is_active: bool,
    rise_label: &str,
    fall_label: &str,
    on_rise: impl Fn(&DestinationConfig) -> (TriggerAction, u32),
    on_fall: impl Fn(&DestinationConfig) -> (TriggerAction, u32),
    now: Duration,
) {
    let (setting_of, label): (&dyn Fn(&DestinationConfig) -> (TriggerAction, u32), &str) =
        if !was_active && is_active {
            (&on_rise, rise_label)
        } else if was_active && !is_active {
            (&on_fall, fall_label)
        } else {
            return;
        };
    let settings: Vec<(u64, TriggerAction, u32)> = entries
        .iter()
        .map(|(id, config)| {
            let (action, delay_secs) = setting_of(config);
            (*id, action, delay_secs)
        })
        .collect();
    let outcome = scheduler.on_transition(source, label, settings, now);
    let scheduled: Vec<(u64, TriggerAction, u32)> = outcome
        .scheduled
        .iter()
        .map(|item| (item.entry_id, item.action, item.delay_secs))
        .collect();
    log_scheduled(logger, entries, &scheduled, label);
    for item in outcome.due {
        apply_trigger_action(
            scheduler,
            launcher,
            logger,
            listen_port,
            entries,
            item.entry_id,
            item.action,
            Some(&item.context),
        );
    }
}

/// Evaluates every app's condition rules against the current
/// source states (SPEC 2.4). The scheduler owns the edge
/// detection, so a rule fires on the pass where its combination
/// starts holding, and the full rule set is passed each time so
/// deleted rules and apps reconcile. An empty set is fine to
/// pass: it reconciles the state of rules and apps that were
/// deleted since the last pass.
pub fn evaluate_condition_rules(
    scheduler: &mut TriggerScheduler,
    launcher: &mut Launcher,
    logger: &Logger,
    listen_port: u16,
    entries: &[(u64, &DestinationConfig)],
    states: SourceStates,
    now: Duration,
) {
    // The translation table is process-lifetime storage; borrow
    // this label instead of allocating a new String every pass.
    let context = i18n::t("row.conditions");
    let rules = entries
        .iter()
        .flat_map(|(id, config)| config.conditions.iter().map(move |rule| (*id, rule)));
    let outcome = scheduler.evaluate_conditions(rules, states, context, now);
    let scheduled: Vec<(u64, TriggerAction, u32)> = outcome
        .scheduled
        .iter()
        .map(|item| (item.entry_id, item.action, item.delay_secs))
        .collect();
    log_scheduled(logger, entries, &scheduled, context);
    for item in outcome.due {
        apply_trigger_action(
            scheduler,
            launcher,
            logger,
            listen_port,
            entries,
            item.entry_id,
            item.action,
            Some(&item.context),
        );
    }
}
