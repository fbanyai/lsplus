#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod args;
mod config;
mod engine;
mod format;
mod icons;
mod instance;
mod launcher;
mod mft;
mod query;
mod restricted;
mod results;
mod selection;
mod session;
mod theme;
mod tray;
mod view;
mod walk_sink;
mod widgets;

use std::sync::Arc;

fn main() -> eframe::Result {
    let args = args::parse(std::env::args_os().skip(1));
    let mut instance = None;
    let mut notice = None;
    match config::lock_path() {
        Some(lock) => match instance::acquire(&lock) {
            Ok(instance::Acquired::First(guard)) => instance = Some(guard),
            Ok(instance::Acquired::Running) => {
                let message = instance::Message { path: args.path.clone(), pattern: args.pattern.clone() };
                match instance::hand_over(&lock, &message) {
                    Ok(()) => return Ok(()),
                    Err(e) => notice = Some(format!("Cannot reach the running instance ({e}): starting a new window")),
                }
            }
            Err(e) => notice = Some(format!("Cannot use the lock file ({e}): one window only is not enforced")),
        },
        None => notice = Some("LOCALAPPDATA is not set: one window only is not enforced".into()),
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("lsplus")
            .with_inner_size([1180.0, 760.0])
            // Below about 492 the table has no room and touches the selection bar: a double-click
            // at the end of the last row then hits a button of the bar.
            .with_min_inner_size([760.0, 520.0])
            .with_icon(Arc::new(tray::window_icon())),
        ..Default::default()
    };
    eframe::run_native("lsplus", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, args, instance, notice)))))
}
