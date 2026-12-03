#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod app_state;
mod config;
mod i18n;
mod instance;
mod launcher;
mod logger;
mod oscquery;
mod platform;
mod portowner;
mod relay;
mod tray;
mod triggers;
mod update;
mod vrchat;
mod watcher;

use eframe::egui;

/// The product display name, in one place so a rename touches this
/// constant, the installer script's PRODUCT_NAME define, the
/// PowerShell install scripts' copies of the name, and the
/// places SPEC section 8 lists — not the whole tree.
pub const PRODUCT_NAME: &str = "VRC Ignition";

fn main() -> eframe::Result<()> {
    if !instance::check_single_instance() {
        instance::notify_already_running();
        return Ok(());
    }
    // Capture the window the user is on now, before this process
    // creates its own window, as the tray focus hand-off's first
    // candidate (see tray.rs). At tray start the app's window may
    // already be the foreground, so this cannot wait until then.
    #[cfg(windows)]
    tray::capture_startup_foreground();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(PRODUCT_NAME)
            .with_inner_size([960.0, 640.0])
            // The app rows anchor their fixed controls to the
            // right edge and give the name field the width that
            // remains, so no window width pushes the row's tail
            // out of the box; 960 px is the design minimum the
            // rows are sized around.
            .with_min_inner_size([960.0, 420.0]),
        ..Default::default()
    };

    eframe::run_native(
        PRODUCT_NAME,
        options,
        Box::new(|cc| Ok(Box::new(app::OscRelayApp::new(cc)))),
    )
}
