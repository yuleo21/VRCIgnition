pub mod app;
pub mod automation;
pub mod app_state;
pub mod config;
pub mod exit_lifecycle;
pub mod fonts;
pub mod handoff;
pub mod headless;
pub mod i18n;
pub mod icon;
pub mod instance;
pub mod launcher;
pub mod logger;
pub mod model;
pub mod oscquery;
pub mod platform;
pub mod portowner;
pub mod relay;
pub mod tray;
pub mod triggers;
pub mod update;
pub mod vrchat;
pub mod watcher;

/// The product display name, in one place so a rename touches this
/// constant, the installer script's PRODUCT_NAME define, the
/// PowerShell install scripts' copies of the name, and the
/// places SPEC section 8 lists — not the whole tree.
pub const PRODUCT_NAME: &str = "VRC Ignition";
