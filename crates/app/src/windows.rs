// The app's three windows: the prompt bar, settings and first-run setup.
// Invariants: the bar is created once at start and only ever hidden, never closed; it never
// takes the keyboard unless the user asked for it (shortcut, tray, "Try it"); hiding it gives
// the keyboard back to the app the user was in; windows are built off the main thread (a
// WebView2 rule on Windows) and every function here may be called from any thread.

use std::time::Duration;

use opendive_core::engine::Outcome;
use opendive_core::overlay::Phase;
use serde::Serialize;
use tauri::window::Color;
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

use crate::os;
use crate::state::Shared;

pub const BAR: &str = "bar";
pub const SETTINGS: &str = "settings";
pub const ONBOARDING: &str = "onboarding";

/// The graphite panel, in logical pixels. The stylesheet (ui/css/bar.css) uses the same numbers.
pub const PANEL_W: f64 = 620.0;
pub const PANEL_H: f64 = 60.0;
/// Transparent room around the panel for its shadow.
pub const MARGIN_X: f64 = 24.0;
pub const MARGIN_TOP: f64 = 8.0;
pub const MARGIN_BOTTOM: f64 = 40.0;
/// Gap between the top of the usable screen and the panel: the overlay pill's own (theme::PILL_TOP).
pub const TOP_GAP: f64 = 10.0;
/// Height of the overlay's pill and, roughly, of its review card; the bar sits below them
/// while a session is running.
const PILL_H: f64 = 40.0;
const REVIEW_H: f64 = 176.0;
const BELOW_GAP: f64 = 8.0;

pub fn window_size() -> (f64, f64) {
    (
        PANEL_W + 2.0 * MARGIN_X,
        MARGIN_TOP + PANEL_H + MARGIN_BOTTOM,
    )
}

/// Where the bar window goes (physical pixels) on a display whose usable area starts at
/// (`work_x`, `work_y`) and is `work_w` wide, so the panel is centred `TOP_GAP + below` logical
/// pixels under the top edge.
pub fn bar_origin(work_x: i32, work_y: i32, work_w: u32, scale: f64, below: f64) -> (i32, i32) {
    let (w, _) = window_size();
    let x = work_x as f64 + (work_w as f64 - w * scale) / 2.0;
    let y = work_y as f64 + (TOP_GAP + below - MARGIN_TOP) * scale;
    (x.round() as i32, y.round() as i32)
}

/// How far below its usual place the bar sits: under the pill (or the review card) while the
/// overlay is showing one.
pub fn below_for(running: bool, overlay_on: bool, phase: &Phase) -> f64 {
    if !running || !overlay_on {
        0.0
    } else if *phase == Phase::Review {
        REVIEW_H + BELOW_GAP
    } else {
        PILL_H + BELOW_GAP
    }
}

/// What the bar's page is told when its window changes.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BarEvent {
    /// The window came up. `focus`: the user asked for it, put the caret in the field.
    Shown {
        focus: bool,
        running: bool,
    },
    Hidden,
    /// A session ended; show its result line for a moment.
    Result {
        outcome: Outcome,
        was_visible: bool,
    },
    /// A line for the status row that did not come from a session.
    Notice {
        text: String,
    },
}

pub fn create_bar(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    let (w, h) = window_size();
    let window = WebviewWindowBuilder::new(app, BAR, WebviewUrl::App("bar.html".into()))
        .title("OpenDive")
        .inner_size(w, h)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .closable(false)
        .accept_first_mouse(true)
        .focused(false)
        .visible(false)
        .build()?;
    let handle = window.clone();
    let _ = app.run_on_main_thread(move || os::tune_bar(os::handle(&handle)));
    Ok(window)
}

fn bar(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(BAR)
}

pub fn bar_visible(app: &AppHandle) -> bool {
    bar(app).is_some_and(|w| w.is_visible().unwrap_or(false))
}

/// Whether any of the app's windows is on screen.
pub fn any_visible(app: &AppHandle) -> bool {
    [BAR, SETTINGS, ONBOARDING].iter().any(|label| {
        app.get_webview_window(label)
            .is_some_and(|w| w.is_visible().unwrap_or(false))
    })
}

/// Move the bar to the top centre of the display the pointer is on.
fn place(app: &AppHandle, window: &WebviewWindow) {
    let state = app.state::<Shared>();
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else { return };
    let area = monitor.work_area();
    let below = below_for(state.is_running(), state.overlay_on(), &state.phase.lock());
    let (x, y) = bar_origin(
        area.position.x,
        area.position.y,
        area.size.width,
        monitor.scale_factor(),
        below,
    );
    let _ = window.set_position(PhysicalPosition::new(x, y));
}

/// Remember which app has the keyboard, so it can have it back.
fn remember_front(app: &AppHandle) {
    let state = app.state::<Shared>();
    if let Some(front) = os::frontmost() {
        *state.front.lock() = Some(front);
    }
}

/// Show the bar. With `focus` it takes the keyboard; without, the app the user is in keeps it.
pub fn show_bar(app: &AppHandle, focus: bool) {
    let Some(window) = bar(app) else { return };
    let state = app.state::<Shared>();
    // Quiet mode (a scripted developer check) never takes the keyboard.
    let focus = focus && !crate::fake::quiet();
    if focus {
        remember_front(app);
    }
    place(app, &window);
    if focus {
        let _ = window.show();
        let _ = window.set_focus();
    } else {
        let handle = window.clone();
        let _ = app.run_on_main_thread(move || os::show_inactive(os::handle(&handle)));
    }
    let _ = app.emit_to(
        BAR,
        "bar",
        BarEvent::Shown {
            focus,
            running: state.is_running(),
        },
    );
}

/// Hide the bar and hand the keyboard back to the app that had it.
pub fn hide_bar(app: &AppHandle) {
    let Some(window) = bar(app) else { return };
    let was_visible = window.is_visible().unwrap_or(false);
    let _ = window.hide();
    if !was_visible {
        return;
    }
    let _ = app.emit_to(BAR, "bar", BarEvent::Hidden);
    let state = app.state::<Shared>();
    let front = state.front.lock().take();
    let others_open = [SETTINGS, ONBOARDING].iter().any(|l| {
        app.get_webview_window(l)
            .is_some_and(|w| w.is_visible().unwrap_or(false))
    });
    if let (Some(front), false) = (front, others_open) {
        let _ = app.run_on_main_thread(move || {
            // Only when the bar really had the keyboard; a bar that was shown for a result
            // never took it.
            if os::is_active() {
                os::activate(front);
            }
        });
    }
}

/// The shortcut and the tray's first item: show and focus, or hide when it already has focus.
pub fn toggle_bar(app: &AppHandle) {
    let Some(window) = bar(app) else { return };
    let visible = window.is_visible().unwrap_or(false);
    let focused = window.is_focused().unwrap_or(false);
    if visible && focused {
        hide_bar(app);
    } else {
        show_bar(app, true);
    }
}

/// A session ended: bring the bar up (without the keyboard) to show the result line.
pub fn show_result(app: &AppHandle, outcome: &Outcome) {
    let was_visible = bar_visible(app);
    if !was_visible {
        if let Some(window) = bar(app) {
            place(app, &window);
            let handle = window.clone();
            let _ = app.run_on_main_thread(move || os::show_inactive(os::handle(&handle)));
        }
    }
    let _ = app.emit_to(
        BAR,
        "bar",
        BarEvent::Result {
            outcome: outcome.clone(),
            was_visible,
        },
    );
}

/// Show a line in the bar's status row, bringing the bar up without the keyboard if needed.
pub fn notice(app: &AppHandle, text: impl Into<String>) {
    if !bar_visible(app) {
        show_bar(app, false);
    }
    let _ = app.emit_to(BAR, "bar", BarEvent::Notice { text: text.into() });
}

/// Before a session starts: the overlay's pill takes the bar's place (when the overlay is
/// on), and the app the user was in gets the keyboard back either way.
pub fn yield_to_session(app: &AppHandle) {
    let state = app.state::<Shared>();
    if state.overlay_on() {
        hide_bar(app);
        return;
    }
    // No overlay: the bar stays up as the only sign of the session, without the keyboard.
    let front = state.front.lock().take();
    if let Some(front) = front {
        let _ = app.run_on_main_thread(move || {
            if os::is_active() {
                os::activate(front);
            }
        });
    }
}

/// Bring a decorated window up and give it the keyboard. In the developer's quiet mode it
/// comes up without the keyboard, so a scripted check never takes it from whoever is typing.
fn present(app: &AppHandle, window: &WebviewWindow) {
    if crate::fake::quiet() {
        let handle = window.clone();
        let _ = app.run_on_main_thread(move || os::show_inactive(os::handle(&handle)));
    } else {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn open(
    app: &AppHandle,
    label: &'static str,
    page: &str,
    title: &str,
    size: (f64, f64),
    min: Option<(f64, f64)>,
    section: &str,
) {
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.unminimize();
        present(app, &window);
        if !section.is_empty() {
            let _ = app.emit_to(label, "goto", section.to_string());
        }
        return;
    }
    let section_json = serde_json::to_string(section).unwrap_or_else(|_| "\"\"".into());
    // The window's own colour is the page's, so nothing flashes before the first frame.
    let dark = bar(app)
        .and_then(|w| w.theme().ok())
        .is_none_or(|t| t == tauri::Theme::Dark);
    let background = if dark {
        Color(0x16, 0x18, 0x1D, 0xFF)
    } else {
        Color(0xF4, 0xF1, 0xEA, 0xFF)
    };
    let mut builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .title(title)
        .background_color(background)
        .inner_size(size.0, size.1)
        .resizable(min.is_some())
        .maximizable(min.is_some())
        .center()
        .visible(false)
        .initialization_script(format!("window.__OPENDIVE_SECTION__ = {section_json};"));
    if let Some((w, h)) = min {
        builder = builder.min_inner_size(w, h);
    }
    let Ok(window) = builder.build() else { return };
    // The page asks to be shown once it has drawn (`page_ready`). If it never does, show it
    // anyway so a broken page is visible rather than a missing window.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        if !window.is_visible().unwrap_or(true) {
            present(&app, &window);
        }
    });
}

/// Open the settings window on `section` ("general", "model", "permissions", ...).
pub fn open_settings(app: &AppHandle, section: &str) {
    let (app, section) = (app.clone(), section.to_string());
    tauri::async_runtime::spawn(async move {
        hide_bar_keep_front(&app);
        open(
            &app,
            SETTINGS,
            "settings.html",
            "OpenDive Settings",
            (760.0, 560.0),
            Some((680.0, 480.0)),
            &section,
        );
    });
}

/// Open the first-run window.
pub fn open_onboarding(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        open(
            &app,
            ONBOARDING,
            "onboarding.html",
            "Welcome to OpenDive",
            (560.0, 520.0),
            None,
            "",
        );
    });
}

/// Hide the bar without handing the keyboard back: another OpenDive window is about to take it.
fn hide_bar_keep_front(app: &AppHandle) {
    if let Some(window) = bar(app) {
        if window.is_visible().unwrap_or(false) {
            let _ = window.hide();
            let _ = app.emit_to(BAR, "bar", BarEvent::Hidden);
        }
    }
    app.state::<Shared>().front.lock().take();
}

/// A page finished drawing: show its window. The bar decides for itself when to show.
pub fn page_ready(window: &WebviewWindow) {
    if window.label() == BAR {
        return;
    }
    if !window.is_visible().unwrap_or(false) {
        present(window.app_handle(), window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_is_centred_ten_points_under_the_top_edge() {
        let (w, h) = window_size();
        assert_eq!((w, h), (668.0, 108.0));
        // A 1440-wide display at 2x whose usable area starts under a 25-point menu bar.
        let (x, y) = bar_origin(0, 50, 2880, 2.0, 0.0);
        assert_eq!(x, (2880 - 1336) / 2);
        // Window top + the panel's margin = usable top + TOP_GAP, in physical pixels.
        assert_eq!(y as f64 + MARGIN_TOP * 2.0, 50.0 + TOP_GAP * 2.0);
    }

    #[test]
    fn placement_follows_the_display_offset_and_scale() {
        // A second display to the left of the main one, at 1x.
        let (x, y) = bar_origin(-1920, 0, 1920, 1.0, 0.0);
        assert_eq!(x, -1920 + (1920 - 668) / 2);
        assert_eq!(y, 2);
        let (_, y150) = bar_origin(0, 0, 2560, 1.5, 0.0);
        assert_eq!(y150, 3);
    }

    #[test]
    fn during_a_session_the_bar_sits_under_the_pill_or_the_review_card() {
        assert_eq!(below_for(false, true, &Phase::Idle), 0.0);
        assert_eq!(
            below_for(true, false, &Phase::Acting),
            0.0,
            "no overlay, nothing to stay clear of"
        );
        let pill = below_for(true, true, &Phase::Thinking);
        let card = below_for(true, true, &Phase::Review);
        assert!(pill >= 40.0 && card > pill);
        let (_, y) = bar_origin(0, 0, 1440, 1.0, pill);
        assert_eq!(y as f64, TOP_GAP + pill - MARGIN_TOP);
    }

    #[test]
    fn bar_events_have_a_stable_shape_for_the_page() {
        let shown = serde_json::to_value(BarEvent::Shown {
            focus: true,
            running: false,
        })
        .unwrap();
        assert_eq!(shown["kind"], "shown");
        assert_eq!(shown["focus"], true);
        assert_eq!(
            serde_json::to_value(BarEvent::Hidden).unwrap()["kind"],
            "hidden"
        );
    }
}
