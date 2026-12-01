#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod launcher;
mod logger;
mod relay;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("OSC 中継ツール")
            .with_inner_size([960.0, 640.0])
            .with_min_inner_size([720.0, 420.0]),
        ..Default::default()
    };

    eframe::run_native(
        "OSC 中継ツール",
        options,
        Box::new(|cc| Ok(Box::new(app::OscRelayApp::new(cc)))),
    )
}
