// The menu-bar (macOS) or notification-area (Windows) item and its menu.
// Invariants: Stop is enabled exactly while a session is running; the first item always shows
// the current shortcut; nothing here blocks (windows are opened on the async runtime).

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::state::Shared;
use crate::{session, shortcut, update, windows};

/// The menu items that change while the app runs.
pub struct TrayItems {
    open: MenuItem<Wry>,
    stop: MenuItem<Wry>,
}

const OPEN: &str = "open";
const STOP: &str = "stop";
const SETTINGS: &str = "settings";
const UPDATE: &str = "update";
const QUIT: &str = "quit";

/// The shortcut as the menu can show it beside "Open OpenDive", when it is a valid one.
fn accelerator(hotkey: &str) -> Option<String> {
    shortcut::parse(hotkey)
        .ok()
        .map(|_| hotkey.trim().to_string())
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let state = app.state::<Shared>();
    let hotkey = state.cfg.lock().hotkey.clone();
    // The shortcut is shown beside the item; a shortcut the menu cannot draw is left out.
    let open = match MenuItem::with_id(app, OPEN, "Open OpenDive", true, accelerator(&hotkey)) {
        Ok(item) => item,
        Err(_) => MenuItem::with_id(app, OPEN, "Open OpenDive", true, None::<&str>)?,
    };
    let stop = MenuItem::with_id(app, STOP, "Stop", false, None::<&str>)?;
    let settings = MenuItem::with_id(app, SETTINGS, "Settings…", true, None::<&str>)?;
    let check = MenuItem::with_id(app, UPDATE, "Check for updates…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, QUIT, "Quit OpenDive", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &open,
            &stop,
            &PredefinedMenuItem::separator(app)?,
            &settings,
            &check,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )?;

    // macOS tints a template image for the light or dark menu bar; Windows shows the colours.
    let icon = if cfg!(target_os = "macos") {
        Image::from_bytes(include_bytes!("../icons/tray-template.png"))?
    } else {
        Image::from_bytes(include_bytes!("../icons/tray.png"))?
    };

    let builder = TrayIconBuilder::with_id("opendive");
    let builder = if cfg!(target_os = "macos") {
        builder.icon_templated(icon)
    } else {
        builder.icon(icon)
    };
    builder
        .tooltip("OpenDive")
        .menu(&menu)
        // macOS: a click opens the menu. Windows: a left click opens the bar, a right click the menu.
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id().as_ref() {
            OPEN => windows::show_bar(app, true),
            STOP => session::stop(app),
            SETTINGS => windows::open_settings(app, "general"),
            UPDATE => check_now(app),
            QUIT => crate::quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if cfg!(windows) {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    windows::toggle_bar(tray.app_handle());
                }
            }
        })
        .build(app)?;

    app.manage(TrayItems { open, stop });
    Ok(())
}

/// "Check for updates…": the answer appears in the bar's status line.
fn check_now(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<Shared>().inner().clone();
        windows::notice(&app, "Checking for updates…");
        let download = state.cfg.lock().auto_update;
        let status = update::check(&app, &state, download).await;
        if let Some(line) = status.line() {
            windows::notice(&app, line);
        }
    });
}

/// Enable Stop while a session runs.
pub fn set_running(app: &AppHandle, running: bool) {
    if let Some(items) = app.try_state::<TrayItems>() {
        let _ = items.stop.set_enabled(running);
    }
}

/// Show the current shortcut next to "Open OpenDive".
pub fn set_shortcut(app: &AppHandle, hotkey: &str) {
    if let Some(items) = app.try_state::<TrayItems>() {
        if items.open.set_accelerator(accelerator(hotkey)).is_err() {
            let _ = items.open.set_accelerator(None::<&str>);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_valid_shortcut_is_shown_in_the_menu() {
        assert_eq!(accelerator(" Alt+Space ").as_deref(), Some("Alt+Space"));
        assert_eq!(accelerator("KeyK"), None);
        assert_eq!(accelerator(""), None);
    }
}
