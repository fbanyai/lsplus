#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod args;
mod config;
mod engine;
mod format;
mod launcher;
mod mft;
mod query;
mod results;
mod session;
mod theme;
mod tray;
mod view;
mod walk_sink;
mod widgets;

use std::sync::Arc;

fn main() -> eframe::Result {
    let args = args::parse(std::env::args_os().skip(1));
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("lsplus")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([760.0, 480.0])
            .with_icon(Arc::new(tray::window_icon())),
        ..Default::default()
    };
    eframe::run_native("lsplus", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, args)))))
}
