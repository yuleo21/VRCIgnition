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
