//! Pure decisions for the background mode's exit and
//! show-request handling. One process owns the runtime
//! throughout: the window is destroyed and recreated around a
//! windowless background phase in the same process, so these
//! decisions judge the requests that can reach a process with
//! no window — the installer's exit request and the tray's
//! Show request.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundFlow {
    /// Neither request is pending: the background phase runs on.
    Stay,
    /// The window was asked for (the tray's Show, or a second
    /// launch routed to this process): recreate it.
    ShowWindow,
    /// The installer asked the app to exit: the whole process
    /// quits, whatever else is pending.
    Exit,
}

/// An installer exit request always wins over a pending show
/// request: recreating the window for a process that is about
/// to be uninstalled would only delay the exit it asked for.
pub fn decide_background_flow(exit_requested: bool, show_requested: bool) -> BackgroundFlow {
    if exit_requested {
        BackgroundFlow::Exit
    } else if show_requested {
        BackgroundFlow::ShowWindow
    } else {
        BackgroundFlow::Stay
    }
}

/// A launch that finds the installer's exit request already
/// latched exits before creating a window or starting services:
/// the request was made against this install, and honoring it
/// late (or not at all) would leave a process Setup believes
/// is gone.
pub fn should_exit_before_startup(exit_requested: bool) -> bool {
    exit_requested
}
