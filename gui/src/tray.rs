//! The tray icon and the global hotkey. Their event handlers run on other threads. They queue a
//! command and wake the UI, which reads the queue in `App::logic`.

use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use eframe::egui;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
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
const ICON_BORDER: u32 = 4;

/// A yellow square with a black border, as RGBA pixels.
pub fn icon_rgba() -> Vec<u8> {
    let mut pixels = Vec::with_capacity((ICON_SIZE * ICON_SIZE * 4) as usize);
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let edge = x < ICON_BORDER || y < ICON_BORDER || x >= ICON_SIZE - ICON_BORDER || y >= ICON_SIZE - ICON_BORDER;
            pixels.extend_from_slice(if edge { &[0x0A, 0x0A, 0x0A, 0xFF] } else { &[0xFF, 0xD4, 0x00, 0xFF] });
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
    fn the_icon_is_a_yellow_square_with_a_black_border() {
        let px = icon_rgba();
        assert_eq!(px.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        let at = |x: u32, y: u32| {
            let i = ((y * ICON_SIZE + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        assert_eq!(at(0, 0), [0x0A, 0x0A, 0x0A, 0xFF]);
        assert_eq!(at(ICON_SIZE - 1, 10), [0x0A, 0x0A, 0x0A, 0xFF]);
        assert_eq!(at(ICON_BORDER, ICON_BORDER), [0xFF, 0xD4, 0x00, 0xFF]);
        assert_eq!(at(16, 16), [0xFF, 0xD4, 0x00, 0xFF]);
    }

    #[test]
    fn the_default_hotkey_text_parses_and_garbage_does_not() {
        let hotkey: HotKey = crate::config::DEFAULT_HOTKEY.parse().unwrap();
        assert_eq!(hotkey, HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::Space));
        assert!("Ctrl+Alt+Nonsense".parse::<HotKey>().is_err());
        assert!("".parse::<HotKey>().is_err());
    }
}
