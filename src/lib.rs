pub mod config;
pub mod exit_lifecycle;
pub mod i18n;
pub mod triggers;

/// The product display name, in one place so a rename touches this
/// constant, the installer script's PRODUCT_NAME define, the
/// PowerShell install scripts' copies of the name, and the
/// places SPEC section 8 lists — not the whole tree.
pub const PRODUCT_NAME: &str = "VRC Ignition";
