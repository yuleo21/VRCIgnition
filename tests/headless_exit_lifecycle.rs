#[path = "../src/exit_lifecycle.rs"]
mod exit_lifecycle;

use exit_lifecycle::{decide_headless_flow, HeadlessFlow};

#[test]
fn setup_exit_prevents_startup_work() {
    assert_eq!(
        decide_headless_flow(true, false),
        HeadlessFlow::Stop,
        "a latched Setup request must stop Headless before startup apps launch"
    );
}

#[test]
fn setup_exit_wins_over_a_simultaneous_gui_request() {
    assert_eq!(
        decide_headless_flow(true, true),
        HeadlessFlow::Stop,
        "an auto-reset-style GUI request must not hide a Setup exit request"
    );
}

#[test]
fn gui_request_hands_off_when_no_exit_is_pending() {
    assert_eq!(
        decide_headless_flow(false, true),
        HeadlessFlow::HandoffToGui
    );
}

#[test]
fn runtime_continues_when_neither_request_is_pending() {
    assert_eq!(decide_headless_flow(false, false), HeadlessFlow::Continue);
}

#[test]
fn setup_exit_during_gui_handoff_uses_headless_cleanup() {
    assert!(
        exit_lifecycle::should_cleanup_gui_handoff_headlessly(true, true),
        "the handoff child must adopt and stop handed-off apps without starting the GUI"
    );
}

#[test]
fn normal_gui_handoff_still_starts_the_gui() {
    assert!(!exit_lifecycle::should_cleanup_gui_handoff_headlessly(
        true, false
    ));
}

#[test]
fn an_exit_request_without_handoff_does_not_take_the_cleanup_route() {
    assert!(!exit_lifecycle::should_cleanup_gui_handoff_headlessly(
        false, true
    ));
}
