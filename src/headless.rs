//! The separate headless runtime lived here: a second process
//! that took the runtime over from the GUI through the handoff
//! payload. The same-process background mode replaced it — the
//! runtime now lives in the app state (see app.rs), the window
//! is destroyed and recreated around a windowless phase in the
//! same process, and `--headless` starts that phase directly.
//! This file remains only because the snapshot push route
//! cannot delete files; it is no longer a module (lib.rs does
//! not declare it) and holds no code.
