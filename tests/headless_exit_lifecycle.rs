//! The exit-lifecycle decisions, exercised through the library's
//! public API. The file keeps its name from the two-process
//! headless era; the structure it pins now is the same-process
//! background mode: one process, whose window is destroyed and
//! recreated around a windowless phase, so a Setup exit request
//! and a window (Show) request are judged by the same pure
//! decisions the runtime loop uses.

use vrc_ignition::exit_lifecycle::{
    decide_background_flow, should_exit_before_startup, BackgroundFlow,
};

#[test]
fn setup_exit_prevents_startup_work() {
    assert!(
        should_exit_before_startup(true),
        "a latched Setup request must stop the launch before a window or services are created"
    );
    assert!(!should_exit_before_startup(false));
}

#[test]
fn setup_exit_wins_over_a_simultaneous_show_request() {
    assert_eq!(
        decide_background_flow(true, true),
        BackgroundFlow::Exit,
        "a show request must not hide a Setup exit request"
    );
}

#[test]
fn setup_exit_ends_the_background_phase() {
    assert_eq!(decide_background_flow(true, false), BackgroundFlow::Exit);
}

#[test]
fn show_request_recreates_the_window_when_no_exit_is_pending() {
    assert_eq!(
        decide_background_flow(false, true),
        BackgroundFlow::ShowWindow
    );
}

#[test]
fn background_continues_when_neither_request_is_pending() {
    assert_eq!(decide_background_flow(false, false), BackgroundFlow::Stay);
}
