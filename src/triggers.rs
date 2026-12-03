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

use std::time::Duration;

use crate::config::TriggerAction;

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

#[derive(Debug, Default)]
pub struct TriggerScheduler {
    pending: Vec<PendingTrigger>,
}

impl TriggerScheduler {
    pub fn new() -> Self {
        Self::default()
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

    /// Drops every waiting entry for one app: a manual Start/Stop
    /// of the app supersedes what its triggers were waiting to do,
    /// and a deleted app has nothing left to run.
    pub fn cancel_app(&mut self, entry_id: u64) {
        self.pending.retain(|p| p.entry_id != entry_id);
    }

    /// Time until the next deadline, for scheduling a repaint; None
    /// when nothing is waiting. An overdue entry reports zero.
    pub fn next_delay(&self, now: Duration) -> Option<Duration> {
        self.pending
            .iter()
            .map(|p| p.deadline.saturating_sub(now))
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
            [
                (1, TriggerAction::Start, 60),
                (2, TriggerAction::Stop, 60),
            ],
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
