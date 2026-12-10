//! Automation execution shared by the GUI and the background loop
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

/// The execution context both runtimes hand to every entry point
/// in this module: the scheduler, the launcher, the log, the
/// relay listen port, and the flat (id, config) entry list.
/// Bundling them keeps the entry points from repeating the same
/// five arguments; each runtime builds one per automation pass.
pub struct AutomationEnv<'a> {
    pub scheduler: &'a mut TriggerScheduler,
    pub launcher: &'a mut Launcher,
    pub logger: &'a Logger,
    pub listen_port: u16,
    pub entries: &'a [(u64, &'a DestinationConfig)],
}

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
pub fn apply_trigger_action(
    env: &mut AutomationEnv,
    entry_id: u64,
    action: TriggerAction,
    context: Option<&str>,
) {
    if context.is_none() {
        env.scheduler.cancel_app(entry_id);
    }
    let Some(config) = config_for(env.entries, entry_id) else {
        return;
    };
    match action {
        TriggerAction::None => {}
        TriggerAction::Start => {
            if !env.launcher.is_running(entry_id) {
                env.launcher
                    .start(entry_id, config, env.listen_port, env.logger);
            } else if let Some(context) = context {
                env.logger.push(i18n::tf(
                    "log.app.start_skipped",
                    &[("name", &config.name), ("context", context)],
                ));
            }
        }
        TriggerAction::Stop => {
            if env.launcher.is_running(entry_id) {
                env.launcher.stop(entry_id, &config.name, env.logger);
            } else if let Some(context) = context {
                // "Not running" alone reads as if the app were
                // closed; it may well be running, just not started
                // by this launcher (which is why it is not stopped).
                env.logger.push(i18n::tf(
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

/// Applies one scheduler outcome: logs what was scheduled, under
/// the pass's own context label, then runs what is already due.
/// The transition path and the condition-rule path produce
/// different outcome types whose items carry the same (entry,
/// action, delay) and (entry, action, context) facts, so both map
/// their outcome into these tuples and share this tail.
fn apply_outcome(
    env: &mut AutomationEnv,
    scheduled: Vec<(u64, TriggerAction, u32)>,
    due: Vec<(u64, TriggerAction, String)>,
    scheduled_context: &str,
) {
    log_scheduled(env.logger, env.entries, &scheduled, scheduled_context);
    for (entry_id, action, context) in due {
        apply_trigger_action(env, entry_id, action, Some(&context));
    }
}

/// Runs the delayed actions that came due at `now`: event actions
/// first, then rule actions, each in the order it was scheduled.
/// Both runtimes call this once per pass, after the transitions
/// and the rule evaluation.
pub fn fire_due(env: &mut AutomationEnv, now: Duration) {
    for item in env.scheduler.take_due(now) {
        apply_trigger_action(env, item.entry_id, item.action, Some(&item.context));
    }
    for item in env.scheduler.take_due_rules(now) {
        apply_trigger_action(env, item.entry_id, item.action, Some(&item.context));
    }
}

/// Runs one source's rise/fall transition through the scheduler
/// and applies whatever came due at once.
pub fn handle_trigger_transition(
    env: &mut AutomationEnv,
    source: TriggerSource,
    was_active: bool,
    is_active: bool,
    rise_label: &str,
    fall_label: &str,
    now: Duration,
) {
    let (rising, label) = if !was_active && is_active {
        (true, rise_label)
    } else if was_active && !is_active {
        (false, fall_label)
    } else {
        return;
    };
    let settings: Vec<(u64, TriggerAction, u32)> = env
        .entries
        .iter()
        .map(|(id, config)| {
            let setting = config.event(source, rising);
            (*id, setting.action, setting.delay_secs)
        })
        .collect();
    let outcome = env.scheduler.on_transition(source, label, settings, now);
    let scheduled: Vec<(u64, TriggerAction, u32)> = outcome
        .scheduled
        .iter()
        .map(|item| (item.entry_id, item.action, item.delay_secs))
        .collect();
    let due: Vec<(u64, TriggerAction, String)> = outcome
        .due
        .into_iter()
        .map(|item| (item.entry_id, item.action, item.context))
        .collect();
    apply_outcome(env, scheduled, due, label);
}

/// Evaluates every app's condition rules against the current
/// source states (SPEC 2.4). The scheduler owns the edge
/// detection, so a rule fires on the pass where its combination
/// starts holding, and the full rule set is passed each time so
/// deleted rules and apps reconcile. An empty set is fine to
/// pass: it reconciles the state of rules and apps that were
/// deleted since the last pass.
pub fn evaluate_condition_rules(env: &mut AutomationEnv, states: SourceStates, now: Duration) {
    // The translation table is process-lifetime storage; borrow
    // this label instead of allocating a new String every pass.
    let context = i18n::t("row.conditions");
    let rules = env
        .entries
        .iter()
        .flat_map(|(id, config)| config.conditions.iter().map(move |rule| (*id, rule)));
    let outcome = env
        .scheduler
        .evaluate_conditions(rules, states, context, now);
    let scheduled: Vec<(u64, TriggerAction, u32)> = outcome
        .scheduled
        .iter()
        .map(|item| (item.entry_id, item.action, item.delay_secs))
        .collect();
    let due: Vec<(u64, TriggerAction, String)> = outcome
        .due
        .into_iter()
        .map(|item| (item.entry_id, item.action, item.context))
        .collect();
    apply_outcome(env, scheduled, due, context);
}
