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
            .with_min_inner_size([720.0, 420.0]),
        ..Default::default()
    };

    eframe::run_native(
        "VRC Tool Switcher",
        options,
        Box::new(|cc| Ok(Box::new(app::OscRelayApp::new(cc)))),
    )
}
