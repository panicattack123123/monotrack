use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::win_api::{hide_hwnd, show_hwnd};

pub enum TrayAction {
    TogglePause,
    OpenDataFolder,
    Quit,
}

pub struct AppTray {
    tray: TrayIcon,
    rx: Receiver<TrayAction>,
}

impl AppTray {
    pub fn new(
        ctx: egui::Context,
        visible_flag: Arc<AtomicBool>,
        hwnd: isize,
    ) -> Result<Self, String> {
        let menu = Menu::new();
        let item_open = MenuItem::new("Открыть monotrack", true, None);
        let item_pause = MenuItem::new("Пауза / Продолжить", true, None);
        let item_folder = MenuItem::new("Папка данных", true, None);
        let item_quit = MenuItem::new("Выход", true, None);

        let id_open = item_open.id().clone();
        let id_pause = item_pause.id().clone();
        let id_folder = item_folder.id().clone();
        let id_quit = item_quit.id().clone();

        let _ = menu.append(&item_open);
        let _ = menu.append(&item_pause);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_folder);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        let rgba = include_bytes!("../assets/icon_32.rgba").to_vec();
        let icon = Icon::from_rgba(rgba, 32, 32).map_err(|e| e.to_string())?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("monotrack — трекер времени")
            .with_icon(icon)
            .build()
            .map_err(|e| e.to_string())?;

        let (tx, rx) = mpsc::channel::<TrayAction>();

        // Left-click tray icon: toggle visibility directly via Win32 ShowWindow!
        let ctx_icon = ctx.clone();
        let vis_icon = visible_flag.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let was_visible = vis_icon.load(Ordering::Relaxed);
                if was_visible {
                    vis_icon.store(false, Ordering::Relaxed);
                    hide_hwnd(hwnd);
                } else {
                    vis_icon.store(true, Ordering::Relaxed);
                    show_hwnd(hwnd);
                    ctx_icon.request_repaint();
                }
            }
        }));

        let ctx_menu = ctx.clone();
        let vis_menu = visible_flag;
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == id_open {
                vis_menu.store(true, Ordering::Relaxed);
                show_hwnd(hwnd);
                ctx_menu.request_repaint();
            } else if event.id == id_pause {
                let _ = tx.send(TrayAction::TogglePause);
                ctx_menu.request_repaint();
            } else if event.id == id_folder {
                let _ = tx.send(TrayAction::OpenDataFolder);
                ctx_menu.request_repaint();
            } else if event.id == id_quit {
                // Ensure window wakes up so Quit processes immediately
                show_hwnd(hwnd);
                let _ = tx.send(TrayAction::Quit);
                ctx_menu.request_repaint();
            }
        }));

        Ok(Self { tray, rx })
    }

    pub fn set_tooltip(&self, text: &str) {
        let _ = self.tray.set_tooltip(Some(text));
    }

    pub fn poll_actions(&self) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(a) = self.rx.try_recv() {
            actions.push(a);
        }
        actions
    }
}
