//! Pure scheduling for delayed trigger actions (SPEC 2.4). Each
//! (app, event) pair carries a delay in seconds beside its action;
//! a delay of 0 runs at once, and a positive delay waits here until
//! its deadline. The scheduler owns no clock: every function takes
//! the current time as a `Duration` since an arbitrary fixed point
//! (the app passes the time since its own start), so the rules are
//! unit-tested without the UI or the wall clock.
//!
//! Rules:
//! - A transition of a source first drops every waiting entry for
//!   that source: the opposite event cancels what was waiting, and
//!   a repeated event replaces it (its deadline restarts).
//! - An entry whose deadline has been reached is handed back by
//!   `take_due` and runs through the same start/stop path as an
//!   immediate action.
//! - A manual Start/Stop of an app cancels its waiting entries
//!   (`cancel_app`), as does deleting the app. Waiting entries are
//!   runtime state only: nothing here is saved, and quitting the
//!   app drops them with the process.
//!
//! The same scheduler also evaluates the AND-style condition rules
//! (SPEC 2.4): each rule combines one requirement per source and
//! fires on the false-to-true edge of the combination, with the
//! same delay, cancellation, and manual-supersede rules. See
//! `evaluate_conditions`.

use std::time::Duration;

use crate::config::{ConditionRule, Requirement, TriggerAction};

/// One automation event source. The two directions of a source
/// (connect/disconnect, start/stop) share one scheduler slot per
/// app, which is what makes the opposite event cancel a waiting
/// action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerSource {
    Hmd,
    SteamVr,
    VrChat,
}

/// One trigger action waiting for its deadline (or due at once).
/// `context` is the event's display label, kept so the action runs
/// with the same skip logging an immediate action gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTrigger {
    pub entry_id: u64,
    pub source: TriggerSource,
    pub action: TriggerAction,
    pub context: String,
    /// The configured delay, kept beside the deadline so the
    /// scheduling log can name it exactly: deriving it back from
    /// the deadline against a fresh clock reading loses a second
    /// whenever the reading lands past a whole-second boundary.
    pub delay_secs: u32,
    pub deadline: Duration,
}

/// What a transition produced: the actions to run at once, and the
/// ones now waiting (with their deadlines) for later frames.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TransitionOutcome {
    pub due: Vec<PendingTrigger>,
    pub scheduled: Vec<PendingTrigger>,
}

/// The watcher's current source states as one snapshot: whether
/// each source is active (HMD connected, SteamVR running, VRChat
/// running). Condition rules are evaluated against this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SourceStates {
    pub hmd: bool,
    pub steamvr: bool,
    pub vrchat: bool,
}

fn requirement_met(requirement: Requirement, active: bool) -> bool {
    match requirement {
        Requirement::Any => true,
        Requirement::MustBeActive => active,
        Requirement::MustBeInactive => !active,
    }
}

/// Whether a rule's combined condition holds under `states`: every
/// non-Any requirement must be met (the AND the owner asked for,
/// e.g. "HMD disconnected and SteamVR stopped"). A rule whose
/// requirements are all Any has no condition at all and never
/// holds, so it can never fire.
pub fn condition_holds(rule: &ConditionRule, states: SourceStates) -> bool {
    let any_set = rule.hmd != Requirement::Any
        || rule.steamvr != Requirement::Any
        || rule.vrchat != Requirement::Any;
    any_set
        && requirement_met(rule.hmd, states.hmd)
        && requirement_met(rule.steamvr, states.steamvr)
        && requirement_met(rule.vrchat, states.vrchat)
}

/// One condition rule's action waiting for its deadline, keyed by
/// the rule's stable id within its app. `context` is the display
/// label the action runs under, kept for the same skip logging an
/// event action gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRuleAction {
    pub entry_id: u64,
    pub rule_id: String,
    pub action: TriggerAction,
    pub context: String,
    /// The configured delay, kept beside the deadline for the same
    /// reason as on PendingTrigger: the scheduling log names it
    /// exactly.
    pub delay_secs: u32,
    pub deadline: Duration,
}

/// What one condition evaluation produced: rule actions to run at
/// once, and the ones now waiting for their deadline.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ConditionOutcome {
    pub due: Vec<PendingRuleAction>,
    pub scheduled: Vec<PendingRuleAction>,
}

#[derive(Debug, Default)]
pub struct TriggerScheduler {
    pending: Vec<PendingTrigger>,
    rule_pending: Vec<PendingRuleAction>,
    /// The last evaluated truth of each rule's condition, grouped by
    /// app and keyed by rule id. A rule absent here has not been
    /// evaluated yet: its first evaluation only records the truth,
    /// so a condition that already holds at startup (or creation) is
    /// the baseline and does not fire until the next false-to-true edge.
    rule_states: Vec<RuleState>,
    /// The source states and rule set the last condition
    /// evaluation ran on. Rules fire on false-to-true edges, so an
    /// evaluation where both are unchanged can neither fire nor
    /// reconcile anything, and is skipped; forgetting an app's
    /// rule states clears this too, so the re-baseline the forget
    /// asks for happens at the next evaluation.
    last_condition_eval: Option<(SourceStates, Vec<(u64, crate::config::ConditionRule)>)>,
}

#[derive(Debug)]
struct RuleState {
    entry_id: u64,
    rule_id: String,
    holds: bool,
}

impl TriggerScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a delayed event or condition action is still waiting.
    /// The deadlines live in the app state, so closing the window
    /// into a background phase does not discard them.
    pub fn has_pending_actions(&self) -> bool {
        !self.pending.is_empty() || !self.rule_pending.is_empty()
    }

    /// The earliest waiting deadline across event and rule
    /// actions, if any. A caller with nothing else to wait for can
    /// sleep until it instead of polling.
    pub fn next_deadline(&self) -> Option<Duration> {
        let from_events = self.pending.iter().map(|item| item.deadline).min();
        let from_rules = self.rule_pending.iter().map(|item| item.deadline).min();
        match (from_events, from_rules) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Source `source` transitioned; `entries` is every app's
    /// (id, action, delay in seconds) for the direction that just
    /// happened, in list order. Waiting entries for the source are
    /// dropped first (see the module rules), then each entry with
    /// an action is either due at once (delay 0) or stored with
    /// deadline `now + delay`.
    pub fn on_transition(
        &mut self,
        source: TriggerSource,
        context: &str,
        entries: impl IntoIterator<Item = (u64, TriggerAction, u32)>,
        now: Duration,
    ) -> TransitionOutcome {
        self.pending.retain(|p| p.source != source);
        let mut outcome = TransitionOutcome::default();
        for (entry_id, action, delay_secs) in entries {
            if action == TriggerAction::None {
                continue;
            }
            let item = PendingTrigger {
                entry_id,
                source,
                action,
                context: context.to_string(),
                delay_secs,
                deadline: now + Duration::from_secs(u64::from(delay_secs)),
            };
            if delay_secs == 0 {
                outcome.due.push(item);
            } else {
                self.pending.push(item.clone());
                outcome.scheduled.push(item);
            }
        }
        outcome
    }

    /// Evaluates every rule against the current source states.
    /// `rules` is every app's rules as (app id, rule) pairs, in list
    /// order; the app passes the full set on every frame, which is
    /// also how deletions reconcile: a rule (or app) missing from
    /// the set loses its recorded state and its waiting action.
    ///
    /// A rule fires on the false-to-true edge of its combined
    /// condition only: while the condition stays true it does not
    /// refire, and going false re-arms it. On the edge, a delay of
    /// 0 runs at once and a positive delay waits until its
    /// deadline; if the condition goes false first, the waiting
    /// action is cancelled. Editing a rule's action or delay while
    /// its action waits drops the waiting entry (built from the old
    /// values); the edited rule fires on its next edge.
    pub fn evaluate_conditions<'a, I>(
        &mut self,
        rules: I,
        states: SourceStates,
        context: &str,
        now: Duration,
    ) -> ConditionOutcome
    where
        I: IntoIterator<Item = (u64, &'a ConditionRule)>,
        I::IntoIter: Clone,
    {
        let rules = rules.into_iter();
        // Compare the incoming rules against the stored fingerprint
        // element by element first; the fingerprint (with a clone of
        // every rule) is only built when something actually differs.
        let unchanged =
            self.last_condition_eval
                .as_ref()
                .is_some_and(|(last_states, last_rules)| {
                    if *last_states != states {
                        return false;
                    }
                    let mut incoming = rules.clone();
                    for (last_id, last_rule) in last_rules {
                        match incoming.next() {
                            Some((id, rule)) if id == *last_id && rule == last_rule => {}
                            _ => return false,
                        }
                    }
                    incoming.next().is_none()
                });
        if unchanged {
            return ConditionOutcome::default();
        }
        let fingerprint: Vec<(u64, crate::config::ConditionRule)> =
            rules.clone().map(|(id, rule)| (id, rule.clone())).collect();
        self.rule_states.retain(|state| {
            rules.clone().any(|(entry_id, rule)| {
                entry_id == state.entry_id && rule.id.as_str() == state.rule_id.as_str()
            })
        });
        self.rule_pending.retain(|p| {
            rules.clone().any(|(entry_id, rule)| {
                entry_id == p.entry_id && rule.id.as_str() == p.rule_id.as_str()
            })
        });

        let mut outcome = ConditionOutcome::default();
        for (entry_id, rule) in rules {
            // A waiting entry built from values the rule no longer
            // has (the user edited the action or the delay) is
            // dropped, not run.
            self.rule_pending.retain(|p| {
                !(p.entry_id == entry_id
                    && p.rule_id == rule.id
                    && (p.action != rule.action || p.delay_secs != rule.delay_secs))
            });
            let holds = condition_holds(rule, states);
            let was = if let Some(state) = self.rule_states.iter_mut().find(|state| {
                state.entry_id == entry_id && state.rule_id.as_str() == rule.id.as_str()
            }) {
                let was = state.holds;
                state.holds = holds;
                Some(was)
            } else {
                self.rule_states.push(RuleState {
                    entry_id,
                    rule_id: rule.id.clone(),
                    holds,
                });
                None
            };
            match was {
                // First evaluation: record the baseline, never fire.
                None => {}
                Some(false) if holds => {
                    if rule.action != TriggerAction::None {
                        let item = PendingRuleAction {
                            entry_id,
                            rule_id: rule.id.clone(),
                            action: rule.action,
                            context: context.to_string(),
                            delay_secs: rule.delay_secs,
                            deadline: now + Duration::from_secs(u64::from(rule.delay_secs)),
                        };
                        if rule.delay_secs == 0 {
                            outcome.due.push(item);
                        } else {
                            self.rule_pending.push(item.clone());
                            outcome.scheduled.push(item);
                        }
                    }
                }
                Some(true) if !holds => {
                    self.rule_pending
                        .retain(|p| !(p.entry_id == entry_id && p.rule_id == rule.id));
                }
                _ => {}
            }
        }
        self.last_condition_eval = Some((states, fingerprint));
        outcome
    }

    /// Removes and returns the waiting rule actions whose deadline
    /// has been reached at `now`, in the order they were scheduled.
    pub fn take_due_rules(&mut self, now: Duration) -> Vec<PendingRuleAction> {
        let mut due = Vec::new();
        let mut kept = Vec::new();
        for item in self.rule_pending.drain(..) {
            if item.deadline <= now {
                due.push(item);
            } else {
                kept.push(item);
            }
        }
        self.rule_pending = kept;
        due
    }

    /// Removes and returns the waiting entries whose deadline has
    /// been reached at `now`, in the order they were scheduled.
    pub fn take_due(&mut self, now: Duration) -> Vec<PendingTrigger> {
        let mut due = Vec::new();
        let mut kept = Vec::new();
        for item in self.pending.drain(..) {
            if item.deadline <= now {
                due.push(item);
            } else {
                kept.push(item);
            }
        }
        self.pending = kept;
        due
    }

    /// Drops every waiting entry for one app, event and rule
    /// alike: a manual Start/Stop of the app supersedes what its
    /// automation was waiting to do, and a deleted app has nothing
    /// left to run. Rule states are kept: cancelling a wait does
    /// not re-arm a rule whose condition still holds (a deleted
    /// app's states are reconciled away at the next evaluation,
    /// whose rule set no longer contains them).
    pub fn cancel_app(&mut self, entry_id: u64) {
        self.pending.retain(|p| p.entry_id != entry_id);
        self.rule_pending.retain(|p| p.entry_id != entry_id);
    }

    /// Forgets the recorded condition truth of every rule of one
    /// app, so the next evaluation treats each as a first
    /// evaluation: the states at that moment become the baseline
    /// and nothing fires from them. Used when the app's automation
    /// settings are applied (SPEC 2.4): the applied values start
    /// from the states at apply time, not from an edge the draft
    /// edits straddled.
    pub fn forget_app_rule_states(&mut self, entry_id: u64) {
        self.rule_states.retain(|state| state.entry_id != entry_id);
        self.last_condition_eval = None;
    }

    /// Time until the next deadline, for scheduling a repaint; None
    /// when nothing is waiting. An overdue entry reports zero.
    pub fn next_delay(&self, now: Duration) -> Option<Duration> {
        self.pending
            .iter()
            .map(|p| p.deadline.saturating_sub(now))
            .chain(
                self.rule_pending
                    .iter()
                    .map(|p| p.deadline.saturating_sub(now)),
            )
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn zero_delay_is_due_at_once_and_not_stored() {
        let mut scheduler = TriggerScheduler::new();
        let outcome = scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [(1, TriggerAction::Start, 0), (2, TriggerAction::Stop, 0)],
            at(10),
        );
        assert_eq!(outcome.due.len(), 2);
        assert_eq!(outcome.due[0].entry_id, 1);
        assert_eq!(outcome.due[1].action, TriggerAction::Stop);
        assert!(outcome.scheduled.is_empty());
        assert_eq!(scheduler.next_delay(at(0)), None);
        assert_eq!(scheduler.next_delay(at(10)), None);
    }

    #[test]
    fn positive_delay_waits_until_its_deadline() {
        let mut scheduler = TriggerScheduler::new();
        let outcome = scheduler.on_transition(
            TriggerSource::SteamVr,
            "SteamVR start",
            [(1, TriggerAction::Start, 30)],
            at(100),
        );
        assert!(outcome.due.is_empty());
        assert_eq!(outcome.scheduled.len(), 1);
        assert_eq!(outcome.scheduled[0].deadline, at(130));
        assert_eq!(outcome.scheduled[0].context, "SteamVR start");

        assert!(scheduler.take_due(at(129)).is_empty());
        assert_eq!(scheduler.next_delay(at(120)), Some(at(10)));
        let due = scheduler.take_due(at(130));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].entry_id, 1);
        assert_eq!(scheduler.next_delay(at(0)), None);
        // A taken entry does not come due twice.
        assert!(scheduler.take_due(at(200)).is_empty());
    }

    #[test]
    fn scheduled_entry_keeps_its_configured_delay() {
        // Regression test for the scheduling log: it names the
        // entry's delay, so the entry must carry the configured
        // value itself. Deriving it from the deadline against a
        // later clock reading truncated a 30-second delay to 29
        // in the log (the deadline itself was always right).
        let mut scheduler = TriggerScheduler::new();
        let outcome = scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [(1, TriggerAction::Start, 30), (2, TriggerAction::Stop, 1)],
            at(100),
        );
        assert_eq!(outcome.scheduled.len(), 2);
        assert_eq!(outcome.scheduled[0].delay_secs, 30);
        assert_eq!(outcome.scheduled[0].deadline, at(130));
        assert_eq!(outcome.scheduled[1].delay_secs, 1);
        assert_eq!(outcome.scheduled[1].deadline, at(101));
    }

    #[test]
    fn none_action_schedules_nothing() {
        let mut scheduler = TriggerScheduler::new();
        let outcome = scheduler.on_transition(
            TriggerSource::VrChat,
            "VRChat start",
            [(1, TriggerAction::None, 30)],
            at(0),
        );
        assert!(outcome.due.is_empty());
        assert!(outcome.scheduled.is_empty());
        assert_eq!(scheduler.next_delay(at(0)), None);
    }

    #[test]
    fn opposite_event_cancels_the_waiting_action() {
        let mut scheduler = TriggerScheduler::new();
        scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [(1, TriggerAction::Start, 60)],
            at(0),
        );
        // The HMD disconnects 30 s later; its own direction has no
        // action for the app, but the transition still cancels the
        // waiting Start.
        let outcome = scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD disconnect",
            [(1, TriggerAction::None, 0)],
            at(30),
        );
        assert!(outcome.due.is_empty());
        assert_eq!(scheduler.next_delay(at(0)), None);
        assert!(scheduler.take_due(at(60)).is_empty());
    }

    #[test]
    fn repeated_event_replaces_and_restarts_the_deadline() {
        let mut scheduler = TriggerScheduler::new();
        scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [(1, TriggerAction::Start, 60)],
            at(0),
        );
        let outcome = scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [(1, TriggerAction::Start, 60)],
            at(50),
        );
        assert_eq!(outcome.scheduled.len(), 1);
        assert_eq!(outcome.scheduled[0].deadline, at(110));
        assert!(scheduler.take_due(at(60)).is_empty());
        assert_eq!(scheduler.take_due(at(110)).len(), 1);
    }

    #[test]
    fn another_sources_transition_leaves_entries_alone() {
        let mut scheduler = TriggerScheduler::new();
        scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [(1, TriggerAction::Start, 60)],
            at(0),
        );
        scheduler.on_transition(
            TriggerSource::SteamVr,
            "SteamVR start",
            [(2, TriggerAction::Start, 0)],
            at(10),
        );
        assert_eq!(scheduler.next_delay(at(10)), Some(at(50)));
        assert_eq!(scheduler.take_due(at(60)).len(), 1);
    }

    #[test]
    fn cancel_app_drops_only_that_app() {
        let mut scheduler = TriggerScheduler::new();
        scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [(1, TriggerAction::Start, 60), (2, TriggerAction::Stop, 60)],
            at(0),
        );
        scheduler.on_transition(
            TriggerSource::VrChat,
            "VRChat start",
            [(1, TriggerAction::Stop, 60)],
            at(0),
        );
        scheduler.cancel_app(1);
        let due = scheduler.take_due(at(60));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].entry_id, 2);
        // Cancelling an app with nothing waiting is a no-op.
        scheduler.cancel_app(99);
        assert_eq!(scheduler.next_delay(at(0)), None);
    }

    fn rule(
        id: &str,
        hmd: Requirement,
        steamvr: Requirement,
        vrchat: Requirement,
        action: TriggerAction,
        delay_secs: u32,
    ) -> ConditionRule {
        ConditionRule {
            id: id.to_string(),
            hmd,
            steamvr,
            vrchat,
            action,
            delay_secs,
        }
    }

    fn states(hmd: bool, steamvr: bool, vrchat: bool) -> SourceStates {
        SourceStates {
            hmd,
            steamvr,
            vrchat,
        }
    }

    #[test]
    fn condition_holds_is_an_and_of_the_set_requirements() {
        // The owner's example: both Virtual Desktop (seen as the
        // HMD source) and SteamVR down.
        let both_down = rule(
            "rule-1",
            Requirement::MustBeInactive,
            Requirement::MustBeInactive,
            Requirement::Any,
            TriggerAction::Stop,
            0,
        );
        assert!(condition_holds(&both_down, states(false, false, true)));
        assert!(condition_holds(&both_down, states(false, false, false)));
        // One unmet requirement blocks the combination.
        assert!(!condition_holds(&both_down, states(true, false, false)));
        assert!(!condition_holds(&both_down, states(false, true, false)));

        let vrchat_up = rule(
            "rule-2",
            Requirement::Any,
            Requirement::Any,
            Requirement::MustBeActive,
            TriggerAction::Start,
            0,
        );
        assert!(condition_holds(&vrchat_up, states(false, false, true)));
        assert!(!condition_holds(&vrchat_up, states(true, true, false)));

        // All-Any has no condition and never holds.
        let unset = rule(
            "rule-3",
            Requirement::Any,
            Requirement::Any,
            Requirement::Any,
            TriggerAction::Start,
            0,
        );
        assert!(!condition_holds(&unset, states(true, true, true)));
        assert!(!condition_holds(&unset, states(false, false, false)));
    }

    #[test]
    fn rule_fires_once_on_the_edge_and_rearms_after_false() {
        let mut scheduler = TriggerScheduler::new();
        let r = rule(
            "rule-1",
            Requirement::MustBeInactive,
            Requirement::MustBeInactive,
            Requirement::Any,
            TriggerAction::Stop,
            0,
        );
        let rules = [(1_u64, &r)];
        // Baseline: one source still up, the condition is false.
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(0));
        assert!(outcome.due.is_empty());
        // The edge: the last source goes down.
        let outcome =
            scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(10));
        assert_eq!(outcome.due.len(), 1);
        assert_eq!(outcome.due[0].entry_id, 1);
        assert_eq!(outcome.due[0].rule_id, "rule-1");
        assert_eq!(outcome.due[0].action, TriggerAction::Stop);
        // Staying true does not refire.
        let outcome =
            scheduler.evaluate_conditions(rules, states(false, false, true), "Conditions", at(20));
        assert!(outcome.due.is_empty());
        // Going false re-arms; the next edge fires again.
        let outcome =
            scheduler.evaluate_conditions(rules, states(false, true, false), "Conditions", at(30));
        assert!(outcome.due.is_empty());
        let outcome =
            scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(40));
        assert_eq!(outcome.due.len(), 1);
    }

    #[test]
    fn condition_true_at_first_evaluation_is_the_baseline() {
        let mut scheduler = TriggerScheduler::new();
        let r = rule(
            "rule-1",
            Requirement::MustBeActive,
            Requirement::Any,
            Requirement::Any,
            TriggerAction::Start,
            0,
        );
        let rules = [(1_u64, &r)];
        // Already true when first seen (the app just launched):
        // recorded, not fired.
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(0));
        assert!(outcome.due.is_empty());
        assert!(outcome.scheduled.is_empty());
        // And it does not fire later while it simply stays true.
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, true, true), "Conditions", at(10));
        assert!(outcome.due.is_empty());
    }

    #[test]
    fn unchanged_reevaluation_keeps_the_waiting_rule_action() {
        // Re-evaluating with the same rules and the same states
        // (what the app does on every frame while nothing changes)
        // must not reset the edge state: a waiting action keeps its
        // original deadline and comes due exactly once.
        let mut scheduler = TriggerScheduler::new();
        let r = rule(
            "rule-1",
            Requirement::MustBeActive,
            Requirement::Any,
            Requirement::Any,
            TriggerAction::Start,
            30,
        );
        let rules = [(1_u64, &r)];
        scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(0));
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(10));
        assert_eq!(outcome.scheduled.len(), 1);
        assert_eq!(outcome.scheduled[0].deadline, at(40));
        for now in [15, 20, 25] {
            let outcome = scheduler.evaluate_conditions(
                rules,
                states(true, false, false),
                "Conditions",
                at(now),
            );
            assert!(outcome.due.is_empty());
            assert!(outcome.scheduled.is_empty());
        }
        assert_eq!(scheduler.next_delay(at(25)), Some(at(15)));
        let due = scheduler.take_due_rules(at(40));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].rule_id, "rule-1");
    }

    #[test]
    fn forgetting_rule_states_rebaselines_at_the_current_states() {
        // The Apply path of SPEC 2.4: after the app's automation
        // settings are applied, its rules start over — a condition
        // that already holds at that moment is the new baseline,
        // not an edge.
        let mut scheduler = TriggerScheduler::new();
        let r = rule(
            "rule-1",
            Requirement::MustBeActive,
            Requirement::Any,
            Requirement::Any,
            TriggerAction::Start,
            0,
        );
        let rules = [(1_u64, &r)];
        scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(0));
        scheduler.forget_app_rule_states(1);
        // First evaluation after the forget, condition holding:
        // baseline, no fire.
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(10));
        assert!(outcome.due.is_empty());
        // The next real edge fires as usual.
        scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(20));
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(30));
        assert_eq!(outcome.due.len(), 1);
        // Forgetting another app's states changes nothing here.
        scheduler.forget_app_rule_states(2);
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(40));
        assert!(outcome.due.is_empty());
    }

    #[test]
    fn rule_delay_waits_and_is_cancelled_when_the_condition_drops() {
        let mut scheduler = TriggerScheduler::new();
        let r = rule(
            "rule-1",
            Requirement::MustBeActive,
            Requirement::Any,
            Requirement::Any,
            TriggerAction::Start,
            30,
        );
        let rules = [(1_u64, &r)];
        scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(0));
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(10));
        assert!(outcome.due.is_empty());
        assert_eq!(outcome.scheduled.len(), 1);
        assert_eq!(outcome.scheduled[0].deadline, at(40));
        assert_eq!(outcome.scheduled[0].delay_secs, 30);
        assert_eq!(scheduler.next_delay(at(10)), Some(at(30)));

        // The condition drops before the deadline: the wait is
        // cancelled.
        scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(20));
        assert_eq!(scheduler.next_delay(at(20)), None);
        assert!(scheduler.take_due_rules(at(40)).is_empty());

        // A fresh edge schedules again and this time it comes due.
        scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(50));
        assert!(scheduler.take_due_rules(at(79)).is_empty());
        let due = scheduler.take_due_rules(at(80));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].action, TriggerAction::Start);
    }

    #[test]
    fn manual_cancel_drops_a_waiting_rule_action() {
        let mut scheduler = TriggerScheduler::new();
        let r = rule(
            "rule-1",
            Requirement::MustBeActive,
            Requirement::Any,
            Requirement::Any,
            TriggerAction::Start,
            60,
        );
        let rules = [(7_u64, &r)];
        scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(0));
        scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(0));
        assert_eq!(scheduler.next_delay(at(0)), Some(at(60)));
        scheduler.cancel_app(7);
        assert_eq!(scheduler.next_delay(at(0)), None);
        assert!(scheduler.take_due_rules(at(60)).is_empty());
        // The condition still holds, so nothing refires; the rule
        // needs a fresh edge.
        let outcome =
            scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(70));
        assert!(outcome.due.is_empty());
        assert!(outcome.scheduled.is_empty());
    }

    #[test]
    fn deleting_a_rule_drops_its_waiting_action() {
        let mut scheduler = TriggerScheduler::new();
        let r = rule(
            "rule-1",
            Requirement::MustBeActive,
            Requirement::Any,
            Requirement::Any,
            TriggerAction::Start,
            60,
        );
        scheduler.evaluate_conditions(
            [(1_u64, &r)],
            states(false, false, false),
            "Conditions",
            at(0),
        );
        scheduler.evaluate_conditions(
            [(1_u64, &r)],
            states(true, false, false),
            "Conditions",
            at(0),
        );
        assert_eq!(scheduler.next_delay(at(0)), Some(at(60)));
        // The next evaluation no longer contains the rule.
        let no_rules: [(u64, &ConditionRule); 0] = [];
        scheduler.evaluate_conditions(no_rules, states(true, false, false), "Conditions", at(10));
        assert_eq!(scheduler.next_delay(at(10)), None);
        assert!(scheduler.take_due_rules(at(60)).is_empty());
    }

    #[test]
    fn event_and_rule_waits_are_independent() {
        let mut scheduler = TriggerScheduler::new();
        let r = rule(
            "rule-1",
            Requirement::MustBeActive,
            Requirement::Any,
            Requirement::Any,
            TriggerAction::Start,
            60,
        );
        let rules = [(1_u64, &r)];
        scheduler.evaluate_conditions(rules, states(false, false, false), "Conditions", at(0));
        scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(0));
        // An HMD event transition for the same app does not touch
        // the rule's wait, and the rule's evaluation does not touch
        // the event's.
        scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [(1, TriggerAction::Stop, 60)],
            at(0),
        );
        scheduler.evaluate_conditions(rules, states(true, false, false), "Conditions", at(10));
        assert_eq!(scheduler.take_due(at(60)).len(), 1);
        assert_eq!(scheduler.take_due_rules(at(60)).len(), 1);
    }

    #[test]
    fn due_entries_come_out_in_schedule_order() {
        let mut scheduler = TriggerScheduler::new();
        scheduler.on_transition(
            TriggerSource::Hmd,
            "HMD connect",
            [
                (1, TriggerAction::Start, 10),
                (2, TriggerAction::Start, 20),
                (3, TriggerAction::Start, 10),
            ],
            at(0),
        );
        let due = scheduler.take_due(at(15));
        assert_eq!(
            due.iter().map(|p| p.entry_id).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(scheduler.take_due(at(20)).len(), 1);
    }
}
