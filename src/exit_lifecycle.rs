//! Pure decisions for the headless runtime's exit and GUI-handoff race handling.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadlessFlow {
    Continue,
    Stop,
    HandoffToGui,
}

/// An installer exit request always wins over a pending GUI request.
pub fn decide_headless_flow(exit_requested: bool, gui_requested: bool) -> HeadlessFlow {
    if exit_requested {
        HeadlessFlow::Stop
    } else if gui_requested {
        HeadlessFlow::HandoffToGui
    } else {
        HeadlessFlow::Continue
    }
}

/// A GUI handoff that wakes to a latched Setup exit must adopt and clean up
/// the handed-off runtime without initializing the much heavier GUI.
pub fn should_cleanup_gui_handoff_headlessly(has_handoff: bool, exit_requested: bool) -> bool {
    has_handoff && exit_requested
}
