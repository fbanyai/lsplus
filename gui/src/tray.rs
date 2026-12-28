//! The tray icon and the global hotkey. Their event handlers run on other threads. They queue a
//! command and wake the UI, which reads the queue in `App::logic`.

use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use eframe::egui;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use crate::theme;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    ShowMain,
    ToggleLauncher,
    Quit,
}

/// Keeps the tray icon and the hotkey registered while it lives.
pub struct Tray {
    icon: Option<TrayIcon>,
    _hotkeys: Option<GlobalHotKeyManager>,
    commands: Receiver<Command>,
    /// Why the tray icon or the hotkey is not active.
    pub problems: Vec<String>,
}

const ICON_SIZE: u32 = 32;
/// Corner radius of the icon square, in pixels.
const ICON_RADIUS: f32 = 7.0;

/// Distance from the point to the segment.
fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
}

/// A blue rounded square with a white magnifier, as RGBA pixels. The corners are transparent.
pub fn icon_rgba() -> Vec<u8> {
    let size = ICON_SIZE as f32;
    let (center, radius, handle) = ((13.5, 13.5), 6.5, ((18.5, 18.5), (25.0, 25.0)));
    let mut pixels = Vec::with_capacity((ICON_SIZE * ICON_SIZE * 4) as usize);
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let p = (x as f32 + 0.5, y as f32 + 0.5);
            // The distance outside the rounded square: it is above 0 in a cut corner.
            let (cx, cy) = (p.0.clamp(ICON_RADIUS, size - ICON_RADIUS), p.1.clamp(ICON_RADIUS, size - ICON_RADIUS));
            let outside = ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt() > ICON_RADIUS;
            let ring = (((p.0 - center.0).powi(2) + (p.1 - center.1).powi(2)).sqrt() - radius).abs() < 1.5;
            let glass = ring || segment_distance(p, handle.0, handle.1) < 1.75;
            let color = if outside {
                [0, 0, 0, 0]
            } else if glass {
                theme::WHITE.to_array()
            } else {
                theme::ACCENT.to_array()
            };
            pixels.extend_from_slice(&color);
        }
    }
    pixels
}

/// The icon for the main window.
pub fn window_icon() -> egui::IconData {
    egui::IconData { rgba: icon_rgba(), width: ICON_SIZE, height: ICON_SIZE }
}

impl Tray {
    /// Creates the tray icon and registers the hotkey. This must run on the thread of the event
    /// loop, which is the thread of the `run_native` creator closure.
    pub fn start(ctx: &egui::Context, hotkey_text: &str) -> Self {
        let (sender, commands) = mpsc::channel();
        let mut problems = Vec::new();

        let hotkeys = match register_hotkey(hotkey_text) {
            Ok((manager, id)) => {
                let (tx, ctx) = (sender.clone(), ctx.clone());
                GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
                    if event.id == id && event.state == HotKeyState::Pressed {
                        let _ = tx.send(Command::ToggleLauncher);
                        ctx.request_repaint();
                    }
                }));
                Some(manager)
            }
            Err(e) => {
                problems.push(format!("Hotkey {hotkey_text} is not active: {e}"));
                None
            }
        };

        let icon = match build_icon() {
            Ok((icon, open_id, quit_id)) => {
                let (tx, ctx_menu) = (sender.clone(), ctx.clone());
                let _ = MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
                    let command = if event.id == open_id {
                        Command::ShowMain
                    } else if event.id == quit_id {
                        Command::Quit
                    } else {
                        return;
                    };
                    let _ = tx.send(command);
                    ctx_menu.request_repaint();
                })));
                let (tx, ctx_click) = (sender, ctx.clone());
                TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        let _ = tx.send(Command::ShowMain);
                        ctx_click.request_repaint();
                    }
                }));
                Some(icon)
            }
            Err(e) => {
                problems.push(format!("Tray icon is not active: {e}"));
                None
            }
        };
        Self { icon, _hotkeys: hotkeys, commands, problems }
    }

    /// `true` when the tray icon exists, so a hidden window can be shown again.
    pub fn has_icon(&self) -> bool {
        self.icon.is_some()
    }

    pub fn commands(&self) -> impl Iterator<Item = Command> + '_ {
        self.commands.try_iter()
    }
}

fn register_hotkey(text: &str) -> anyhow::Result<(GlobalHotKeyManager, u32)> {
    let hotkey: HotKey = text.parse().map_err(|e| anyhow::anyhow!("cannot read it ({e})"))?;
    let manager = GlobalHotKeyManager::new().map_err(|e| anyhow::anyhow!("{e}"))?;
    manager.register(hotkey).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok((manager, hotkey.id()))
}

fn build_icon() -> anyhow::Result<(TrayIcon, tray_icon::menu::MenuId, tray_icon::menu::MenuId)> {
    let open = MenuItem::new("Open", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append_items(&[&open, &quit])?;
    let icon = Icon::from_rgba(icon_rgba(), ICON_SIZE, ICON_SIZE)?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("lsplus")
        .with_icon(icon)
        .build()?;
    Ok((tray, open.id().clone(), quit.id().clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use global_hotkey::hotkey::{Code, Modifiers};

    #[test]
    fn the_icon_is_a_blue_rounded_square_with_a_white_magnifier() {
        let px = icon_rgba();
        assert_eq!(px.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        let at = |x: u32, y: u32| {
            let i = ((y * ICON_SIZE + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        assert_eq!(at(0, 0)[3], 0, "the corner is cut");
        assert_eq!(at(ICON_SIZE - 1, ICON_SIZE - 1)[3], 0);
        assert_eq!(at(16, 1), theme::ACCENT.to_array());
        assert_eq!(at(13, 7), theme::WHITE.to_array(), "the top of the lens ring");
        assert_eq!(at(13, 13), theme::ACCENT.to_array(), "inside the lens");
        assert_eq!(at(22, 22), theme::WHITE.to_array(), "the handle");
    }

    #[test]
    fn the_default_hotkey_text_parses_and_garbage_does_not() {
        let hotkey: HotKey = crate::config::DEFAULT_HOTKEY.parse().unwrap();
        assert_eq!(hotkey, HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Space));
        assert!("Ctrl+Alt+Nonsense".parse::<HotKey>().is_err());
        assert!("".parse::<HotKey>().is_err());
    }
}
