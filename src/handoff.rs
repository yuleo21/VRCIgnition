//! The two-process runtime handoff lived here: the payload
//! (RuntimeHandoff and its encoding) the GUI and headless
//! processes used to pass running processes, the relay mode and
//! a pending tray notice between them, spawned with
//! --wait-for-parent / --handoff-state. The same-process
//! background mode replaced it — one process owns the runtime
//! throughout, so nothing is passed anywhere. This file remains
//! only because the snapshot push route cannot delete files; it
//! is no longer a module (lib.rs does not declare it) and holds
//! no code.
