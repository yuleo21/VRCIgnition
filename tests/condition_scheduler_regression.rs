#[allow(dead_code)]
#[path = "../src/config.rs"]
mod config;
#[allow(dead_code)]
#[path = "../src/i18n.rs"]
mod i18n;
#[allow(dead_code)]
#[path = "../src/triggers.rs"]
mod triggers;

use config::{ConditionRule, Requirement, TriggerAction};
use std::time::Duration;
use triggers::{SourceStates, TriggerScheduler};

fn states(hmd: bool) -> SourceStates {
    SourceStates {
        hmd,
        steamvr: false,
        vrchat: false,
    }
}

fn active_hmd_rule(delay_secs: u32) -> ConditionRule {
    ConditionRule {
        id: "rule-hmd".to_owned(),
        hmd: Requirement::MustBeActive,
        steamvr: Requirement::Any,
        vrchat: Requirement::Any,
        action: TriggerAction::Start,
        delay_secs,
    }
}

#[test]
fn condition_rule_fires_once_per_false_to_true_edge_and_rearms() {
    let mut scheduler = TriggerScheduler::new();
    let rule = active_hmd_rule(0);
    let context = "Conditions";

    let baseline =
        scheduler.evaluate_conditions([(1, &rule)], states(false), context, Duration::ZERO);
    assert!(baseline.due.is_empty());

    let rising =
        scheduler.evaluate_conditions([(1, &rule)], states(true), context, Duration::from_secs(1));
    assert_eq!(rising.due.len(), 1);
    assert_eq!(rising.due[0].context, context);

    let sustained =
        scheduler.evaluate_conditions([(1, &rule)], states(true), context, Duration::from_secs(2));
    assert!(sustained.due.is_empty());

    scheduler.evaluate_conditions([(1, &rule)], states(false), context, Duration::from_secs(3));
    let rearmed =
        scheduler.evaluate_conditions([(1, &rule)], states(true), context, Duration::from_secs(4));
    assert_eq!(rearmed.due.len(), 1);
}

#[test]
fn removing_a_condition_rule_cancels_its_delayed_action() {
    let mut scheduler = TriggerScheduler::new();
    let rule = active_hmd_rule(10);
    let context = "Conditions";

    scheduler.evaluate_conditions([(1, &rule)], states(false), context, Duration::ZERO);
    let rising =
        scheduler.evaluate_conditions([(1, &rule)], states(true), context, Duration::from_secs(1));
    assert_eq!(rising.scheduled.len(), 1);

    let no_rules: [(u64, &ConditionRule); 0] = [];
    scheduler.evaluate_conditions(no_rules, states(true), context, Duration::from_secs(2));
    assert!(scheduler.take_due_rules(Duration::from_secs(11)).is_empty());
}
