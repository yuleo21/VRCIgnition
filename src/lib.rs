pub mod app;
pub mod app_state;
pub mod automation;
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

/// Maps full-width digits (U+FF10..=U+FF19), as typed with a
/// Japanese IME in full-width mode, to ASCII digits. Every
/// other character passes through unchanged. The numeric
/// fields normalize their buffers with this before parsing,
/// so a port typed as full-width digits is accepted instead
/// of being silently ignored.
pub(crate) fn normalize_fullwidth_digits(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{FF10}'..='\u{FF19}' => char::from_u32(c as u32 - 0xFF10 + 0x30).unwrap_or(c),
            _ => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullwidth_digits_become_ascii() {
        assert_eq!(normalize_fullwidth_digits("９００１"), "9001");
        assert_eq!(normalize_fullwidth_digits("９０a１"), "90a1");
        assert_eq!(normalize_fullwidth_digits("9001"), "9001");
        assert_eq!(normalize_fullwidth_digits(""), "");
        assert_eq!(normalize_fullwidth_digits("ポート"), "ポート");
    }
}
