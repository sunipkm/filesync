//! System tray icon and menu: the window closes to the tray so the device
//! keeps receiving files, Telegram/AirDrop style.
//!
//! Unlike kicad-auto-importer (GTK AppIndicator on a dedicated GTK thread),
//! this uses `tray-icon`'s KSNI backend on Linux: a pure D-Bus
//! StatusNotifierItem that runs its own worker thread. That means one code
//! path on every OS (build it inside the eframe app-creator closure, once
//! winit's event loop is running, as macOS/Windows require), and no GTK or
//! libappindicator system dependency on Linux. A desktop without a
//! StatusNotifier host (stock GNOME without the AppIndicator extension)
//! simply shows no icon. The `close_to_tray` setting exists for those.
//!
//! Menu and icon clicks arrive on `tray-icon`'s global receivers, which
//! `gui::App` polls each frame.

use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::icon_render::render_icon_rgba;

pub const MENU_SHOW: &str = "show";
pub const MENU_SEND: &str = "send";
pub const MENU_QUIT: &str = "quit";

const TRAY_ICON_SIZE: u32 = 32;

fn build_icon() -> Icon {
    let rgba = render_icon_rgba(TRAY_ICON_SIZE);
    Icon::from_rgba(rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .expect("render_icon_rgba returns exactly SIZE*SIZE*4 bytes")
}

pub fn build() -> Option<TrayIcon> {
    let menu = Menu::new();
    let _ = menu.append_items(&[
        &MenuItem::with_id(MENU_SHOW, "Show FileSync", true, None),
        &MenuItem::with_id(MENU_SEND, "Send Files…", true, None),
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id(MENU_QUIT, "Quit", true, None),
    ]);
    let builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_icon(build_icon())
        .with_tooltip("FileSync")
        // Left click shows the window; right click opens the menu.
        .with_menu_on_left_click(false);
    match builder.build() {
        Ok(t) => Some(t),
        Err(err) => {
            log::warn!("tray icon unavailable: {err}");
            None
        }
    }
}
