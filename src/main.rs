#![windows_subsystem = "windows"]

mod i18n;
mod model;
mod tracker;
mod tray;
mod ui;
mod win_api;

use eframe::egui;
use model::TrackerData;
use std::sync::Arc;
use tracker::{spawn_tracker, SharedState};
use ui::MonotrackApp;
use win_api::SingleInstanceGuard;

fn main() -> eframe::Result<()> {
    mono_core::updater::cleanup_old_update_files();
    mono_core::win::enable_per_monitor_dpi();

    // Prevent duplicate instances; if already running, signals the running instance to reveal its window!
    let guard = match SingleInstanceGuard::acquire() {
        Some(g) => g,
        None => return Ok(()),
    };

    let start_minimized = std::env::args().any(|a| a == "--minimized");

    let data = TrackerData::load();
    let shared = SharedState::new(data);
    spawn_tracker(shared.clone());

    let app_icon = Arc::new(egui::IconData {
        rgba: include_bytes!("../assets/icon_64.rgba").to_vec(),
        width: 64,
        height: 64,
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("mono.track")
            .with_icon(app_icon)
            .with_inner_size([900.0, 640.0])
            .with_min_inner_size([780.0, 520.0])
            .with_decorations(false)
            .with_transparent(false)
            .with_active(!start_minimized)
            .with_visible(false),
        ..Default::default()
    };

    eframe::run_native(
        "mono.track",
        options,
        Box::new(move |cc| Ok(Box::new(MonotrackApp::new(cc, shared, guard, start_minimized)))),
    )
}
