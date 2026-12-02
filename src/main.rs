#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod app_state;
mod config;
mod instance;
mod launcher;
mod logger;
mod oscquery;
mod platform;
mod portowner;
mod relay;
mod tray;
mod watcher;

use eframe::egui;

fn main() -> eframe::Result<()> {
    if !instance::check_single_instance() {
        instance::notify_already_running();
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VRC Tool Switcher")
            .with_inner_size([960.0, 640.0])
            // The app rows are a fixed set of controls next to an
            // expanding name field; below about 960 px the row's tail
            // (Start/Stop, Remove, grip) is pushed out of the box.
            // Full layout-driven sizing stays in SPEC section 7.
            .with_min_inner_size([960.0, 420.0]),
        ..Default::default()
    };

    eframe::run_native(
        "VRC Tool Switcher",
        options,
        Box::new(|cc| Ok(Box::new(app::OscRelayApp::new(cc)))),
    )
}
