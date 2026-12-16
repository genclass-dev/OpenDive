// OpenDive desktop app: a prompt bar summoned by a global shortcut, a tray item, settings and
// first-run setup, around the shared runtime (screen backend, model, overlay, engine).
// Invariants: an accessory app (no Dock icon, no taskbar button for the bar); the native
// overlay is created from the setup hook and never runs its own event loop; closing a window
// never quits the app, only Quit does; with OPENDIVE_FAKE=1 nothing touches the real screen,
// a model, or the network.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod fake;
mod os;
mod session;
mod shortcut;
mod state;
mod talk;
mod tray;
mod uiconfig;
mod update;
mod voice;
mod windows;

use std::sync::Arc;

use opendive_core::engine::Engine;
use opendive_core::overlay::{Overlay, OverlayCmd};
use opendive_overlay::{NativeOverlay, OverlayEvent};
use opendive_runtime::native_platform;
use parking_lot::Mutex;
use tauri::webview::{PermissionKind, PermissionResponse};
use tauri::{AppHandle, Manager, RunEvent};
use tauri_plugin_autostart::MacosLauncher;

use crate::state::{AppState, Shared};

/// Leave: stop the session, take the overlay down, exit.
pub fn quit(app: &AppHandle) {
    if let Some(state) = app.try_state::<Shared>() {
        session::stop(app);
        state.overlay.send(OverlayCmd::Hide);
    }
    app.exit(0);
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let fake = fake::enabled();

    // The overlay's Stop, Approve and Cancel act on whichever engine is current.
    let engine: Arc<Mutex<Option<Engine>>> = Arc::new(Mutex::new(None));
    let slot = engine.clone();
    let on_overlay = Arc::new(move |event: OverlayEvent| {
        if let Some(engine) = slot.lock().as_ref() {
            match event {
                OverlayEvent::Stop => engine.stop(),
                OverlayEvent::ReviewApproved => engine.review(true),
                OverlayEvent::ReviewCancelled => engine.review(false),
            }
        }
    });
    let overlay: Option<Arc<dyn Overlay>> = if fake::quiet() {
        None
    } else {
        match NativeOverlay::new(on_overlay) {
            Ok(overlay) => Some(overlay),
            Err(e) => {
                eprintln!("opendive: the on-screen overlay is unavailable ({e}); the bar shows the session instead");
                None
            }
        }
    };

    let platform = native_platform().map_err(|e| session::plain(&e));
    let state: Shared = Arc::new(AppState::new(fake, platform, overlay, engine));
    app.manage(state.clone());

    windows::create_bar(&handle)?;
    tray::create(&handle)?;
    if let Err(e) = shortcut::apply(&handle) {
        eprintln!("opendive: {e}");
    }
    update::schedule(handle.clone());
    talk::warm(&handle);

    if state.first_run.load(std::sync::atomic::Ordering::SeqCst) {
        windows::open_onboarding(&handle);
    }
    fake::trace(&format!(
        "started version={} first_run={}",
        app.package_info().version,
        state.first_run.load(std::sync::atomic::Ordering::SeqCst)
    ));
    fake::run_script(handle);
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = update::cli(&args) {
        std::process::exit(code);
    }

    let builder = tauri::Builder::default();
    // Starting up (at login, say) must not take the keyboard from the app in use.
    #[cfg(target_os = "macos")]
    let builder = builder.activate_ignoring_other_apps(false);

    let app = builder
        // The pages ask the webview for one thing only: the microphone, in the bar. Anything
        // else a page could ask for (camera, location, notifications) is refused.
        .on_permission_request(|webview, kind| match kind {
            PermissionKind::Microphone if webview.label() == windows::BAR => {
                PermissionResponse::Allow
            }
            _ => PermissionResponse::Deny,
        })
        .plugin(shortcut::plugin())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config,
            commands::list_services,
            commands::set_key,
            commands::remove_key,
            commands::key_state,
            commands::permissions,
            commands::request_permission,
            commands::open_permission_settings,
            commands::doctor,
            commands::test_model,
            commands::start_task,
            commands::say,
            commands::stop,
            commands::review,
            commands::pause,
            commands::resume,
            commands::is_running,
            commands::voice_state,
            commands::transcribe,
            commands::check_update,
            commands::install_update,
            commands::show_settings,
            commands::hide_bar,
            commands::show_bar,
            commands::page_ready,
            commands::history,
            commands::pause_shortcut,
            commands::resume_shortcut,
            commands::restart,
            commands::trace,
            commands::quit,
        ])
        .setup(setup)
        .build(tauri::generate_context!());

    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut app = match app {
        Ok(app) => app,
        Err(e) => {
            eprintln!("opendive: could not start: {e}");
            std::process::exit(1);
        }
    };
    // Set before the event loop starts, so there is never a Dock icon, not even for the
    // moment a later switch would leave.
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    app.run(|_app, event| {
        // Closing the last window is not quitting: OpenDive lives in the tray.
        if let RunEvent::ExitRequested {
            code: None, api, ..
        } = event
        {
            api.prevent_exit();
        }
    });
}
