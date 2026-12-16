// The commands the windows call. Each is a thin step from a page to the modules that do the
// work.
// Invariants: no command returns or logs an API key; nothing here blocks the main thread
// (anything that waits is an async command); errors are plain sentences a person can act on;
// with OPENDIVE_FAKE=1 no command reaches the network, the login items or the system's
// permission prompts.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use opendive_core::types::PermissionKind;
use opendive_model::Service;
use opendive_runtime::config::config_path;
use opendive_runtime::{build_model, doctor, keys};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State, WebviewWindow};
use tauri_plugin_autostart::ManagerExt;

use crate::session::{self, StartError};
use crate::state::{key_for, key_state as key_state_of, AppState, KeyState, Shared};
use crate::uiconfig::{self, ServiceRow, UiConfig};
use crate::{fake, shortcut, update, voice, windows};

/// Facts about the app the pages show next to the settings.
#[derive(Clone, Debug, Serialize)]
pub struct AppInfo {
    pub version: String,
    pub first_run: bool,
    pub fake: bool,
    /// "mac", "windows" or "other".
    pub os: &'static str,
    /// The shortcut as a person reads it.
    pub hotkey_label: String,
    /// Why the shortcut is not working, or empty.
    pub hotkey_error: String,
    /// The push-to-talk shortcut as a person reads it, or empty when there is none.
    pub talk_hotkey_label: String,
    /// The model as the bar names it.
    pub model_label: String,
    pub config_path: String,
    pub launch_at_login: bool,
    pub running: bool,
    /// Whether the on-screen overlay shows sessions. When it does not, the bar does.
    pub overlay: bool,
    pub update: update::Status,
}

#[derive(Clone, Debug, Serialize)]
pub struct ConfigReply {
    pub config: UiConfig,
    pub info: AppInfo,
}

fn os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(windows) {
        "windows"
    } else {
        "other"
    }
}

fn launch_at_login(app: &AppHandle, state: &AppState) -> bool {
    if state.fake {
        return state.fake_autostart.load(Ordering::SeqCst);
    }
    app.autolaunch().is_enabled().unwrap_or(false)
}

fn reply(app: &AppHandle, state: &AppState) -> ConfigReply {
    let cfg = state.cfg.lock().clone();
    ConfigReply {
        config: uiconfig::to_ui(&cfg),
        info: AppInfo {
            version: app.package_info().version.to_string(),
            first_run: state.first_run.load(Ordering::SeqCst),
            fake: state.fake,
            os: os_name(),
            hotkey_label: shortcut::label(&cfg.hotkey, cfg!(target_os = "macos")),
            hotkey_error: state.hotkey_error.lock().clone(),
            talk_hotkey_label: shortcut::label(&cfg.voice.talk_hotkey, cfg!(target_os = "macos")),
            model_label: uiconfig::model_label(&cfg),
            config_path: config_path().display().to_string(),
            launch_at_login: launch_at_login(app, state),
            running: state.is_running(),
            overlay: state.overlay_on(),
            update: state.update.status(),
        },
    }
}

#[tauri::command]
pub fn get_config(app: AppHandle, state: State<'_, Shared>) -> ConfigReply {
    reply(&app, &state)
}

/// Save what a window changed. The settings file is written at once; the shortcut is
/// re-registered when it changed; the next task picks up everything else.
#[tauri::command]
pub async fn save_config(
    app: AppHandle,
    state: State<'_, Shared>,
    config: UiConfig,
    launch_at_login: Option<bool>,
) -> Result<ConfigReply, String> {
    let mut next = state.cfg.lock().clone();
    let previous = next.clone();
    let changed = uiconfig::apply(&mut next, &config)?;
    if changed.hotkey {
        shortcut::parse(&next.hotkey)?;
        shortcut::check_talk(&next)?;
        if let Err(e) = shortcut::register(&app, &next) {
            // Keep the old shortcuts working.
            let _ = shortcut::register(&app, &previous);
            return Err(e);
        }
        state.hotkey_error.lock().clear();
        crate::tray::set_shortcut(&app, &next.hotkey);
    }
    next.provider.api_key.clear();
    next.save()
        .map_err(|e| format!("The settings could not be saved. {}", session::plain(&e)))?;
    *state.cfg.lock() = next;
    state.first_run.store(false, Ordering::SeqCst);
    if changed.session {
        state.mark_dirty();
    }
    if let Some(enabled) = launch_at_login {
        set_launch_at_login(&app, &state, enabled)?;
    }
    let reply = reply(&app, &state);
    let _ = app.emit("config", &reply);
    Ok(reply)
}

fn set_launch_at_login(app: &AppHandle, state: &AppState, enabled: bool) -> Result<(), String> {
    if state.fake {
        state.fake_autostart.store(enabled, Ordering::SeqCst);
        return Ok(());
    }
    let manager = app.autolaunch();
    if manager.is_enabled().unwrap_or(false) == enabled {
        return Ok(());
    }
    let result = if enabled {
        manager.enable()
    } else {
        manager.disable()
    };
    result.map_err(|_| "OpenDive could not change the login setting.".to_string())
}

#[tauri::command]
pub fn list_services(state: State<'_, Shared>) -> Vec<ServiceRow> {
    uiconfig::services(state.fake)
}

fn service_named(name: &str) -> Result<Service, String> {
    Service::from_name(name.trim()).ok_or_else(|| format!("Unknown service: {name}"))
}

/// Save an API key to the key file. The key is never echoed back.
#[tauri::command]
pub fn set_key(state: State<'_, Shared>, service: String, key: String) -> Result<KeyState, String> {
    let service = service_named(&service)?;
    let key = key.trim();
    if key.is_empty() {
        return Err("Paste a key first.".into());
    }
    if key.chars().any(char::is_whitespace) {
        return Err("That does not look like a key: it has spaces in it.".into());
    }
    keys::set(service.name(), key)
        .map_err(|e| format!("The key could not be saved. {}", session::plain(&e)))?;
    state.mark_dirty();
    Ok(key_state_of(service))
}

#[tauri::command]
pub fn remove_key(state: State<'_, Shared>, service: String) -> Result<KeyState, String> {
    let service = service_named(&service)?;
    keys::remove(service.name())
        .map_err(|e| format!("The key could not be removed. {}", session::plain(&e)))?;
    state.mark_dirty();
    Ok(key_state_of(service))
}

/// Whether a key is saved for a service. Only ever "saved" or "not set", never the key.
#[tauri::command]
pub fn key_state(service: String) -> Result<KeyState, String> {
    Ok(key_state_of(service_named(&service)?))
}

/// Which permissions the system has granted, read live.
#[derive(Clone, Debug, Serialize)]
pub struct PermissionState {
    /// False on Windows, where nothing has to be granted.
    pub needed: bool,
    pub accessibility: bool,
    pub screen_capture: bool,
    pub microphone: bool,
    /// Why the screen backend is unavailable, or empty.
    pub error: String,
}

#[tauri::command]
pub fn permissions(state: State<'_, Shared>) -> PermissionState {
    let needed = cfg!(target_os = "macos");
    match &state.platform {
        Ok(platform) => {
            let p = platform.permissions();
            PermissionState {
                needed,
                accessibility: p.accessibility,
                screen_capture: p.screen_capture,
                microphone: p.microphone,
                error: String::new(),
            }
        }
        Err(e) => PermissionState {
            needed,
            accessibility: false,
            screen_capture: false,
            microphone: false,
            error: e.clone(),
        },
    }
}

fn permission_kind(kind: &str) -> Result<PermissionKind, String> {
    match kind {
        "accessibility" => Ok(PermissionKind::Accessibility),
        "screen_capture" => Ok(PermissionKind::ScreenCapture),
        "microphone" => Ok(PermissionKind::Microphone),
        other => Err(format!("Unknown permission: {other}")),
    }
}

/// Ask the system for a permission (it shows its own prompt the first time).
#[tauri::command]
pub async fn request_permission(state: State<'_, Shared>, kind: String) -> Result<(), String> {
    let kind = permission_kind(&kind)?;
    if state.fake {
        fake::trace(&format!("request_permission {kind:?} (not sent: fake)"));
        return Ok(());
    }
    let platform = state.platform.clone()?;
    tauri::async_runtime::spawn_blocking(move || platform.request_permission(kind))
        .await
        .map_err(|e| e.to_string())
}

/// Open the pane of System Settings where a permission is switched on.
#[tauri::command]
pub async fn open_permission_settings(
    state: State<'_, Shared>,
    kind: String,
) -> Result<(), String> {
    let kind = permission_kind(&kind)?;
    if state.fake {
        fake::trace(&format!(
            "open_permission_settings {kind:?} (not opened: fake)"
        ));
        return Ok(());
    }
    open_pane(kind)
}

#[cfg(target_os = "macos")]
fn open_pane(kind: PermissionKind) -> Result<(), String> {
    let anchor = match kind {
        PermissionKind::Accessibility => "Privacy_Accessibility",
        PermissionKind::ScreenCapture => "Privacy_ScreenCapture",
        PermissionKind::Microphone => "Privacy_Microphone",
    };
    std::process::Command::new("/usr/bin/open")
        .arg(format!(
            "x-apple.systempreferences:com.apple.preference.security?{anchor}"
        ))
        .status()
        .map(|_| ())
        .map_err(|_| "System Settings could not be opened.".to_string())
}

#[cfg(windows)]
fn open_pane(kind: PermissionKind) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    if kind != PermissionKind::Microphone {
        return Ok(());
    }
    // CREATE_NO_WINDOW: no console window flashes up.
    std::process::Command::new("cmd")
        .args(["/C", "start", "", "ms-settings:privacy-microphone"])
        .creation_flags(0x0800_0000)
        .status()
        .map(|_| ())
        .map_err(|_| "Settings could not be opened.".to_string())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn open_pane(_kind: PermissionKind) -> Result<(), String> {
    Ok(())
}

/// The health check: permissions, displays, how fast the screen reads, whether the model answers.
#[tauri::command]
pub async fn doctor(state: State<'_, Shared>) -> Result<doctor::Report, String> {
    if state.fake {
        let cfg = state.cfg.lock().clone();
        let runtime = fake::runtime(&cfg, "note", Arc::new(opendive_core::overlay::NullOverlay));
        return Ok(doctor::run(runtime.platform.clone(), Some(fake::test_model()), None).await);
    }
    let platform = state.platform.clone()?;
    let cfg = state.cfg.lock().clone();
    let (model, model_error) = match build_model(&cfg) {
        Ok(m) => (Some(m), None),
        Err(e) => (None, Some(session::plain(&e))),
    };
    Ok(doctor::run(platform, model, model_error).await)
}

/// What the Test button shows.
#[derive(Clone, Debug, Serialize)]
pub struct ModelTest {
    pub ok: bool,
    /// The model that answered.
    pub id: String,
    /// Request sent to first text back, in milliseconds.
    pub first_text_ms: u32,
    pub total_ms: u32,
    /// Why it failed, in plain words, or empty.
    pub error: String,
}

/// Ask the configured model for one word and time the answer.
#[tauri::command]
pub async fn test_model(state: State<'_, Shared>) -> Result<ModelTest, String> {
    let cfg = state.cfg.lock().clone();
    let model: Arc<dyn opendive_core::model::ModelProvider> = if state.fake {
        fake::test_model()
    } else {
        if cfg.missing_key() {
            return Err(format!(
                "{} needs an API key.",
                uiconfig::label(cfg.provider.service)
            ));
        }
        build_model(&cfg).map_err(|e| session::plain(&e))?
    };
    let probe = doctor::probe_model(model).await;
    let error = if probe.ok {
        String::new()
    } else if probe.error.is_empty() {
        "The model answered with nothing.".to_string()
    } else {
        probe.error.trim_start_matches("model error: ").to_string()
    };
    Ok(ModelTest {
        ok: probe.ok,
        id: probe.id,
        first_text_ms: probe.first_text_ms.round() as u32,
        total_ms: probe.total_ms.round() as u32,
        error,
    })
}

#[tauri::command]
pub async fn start_task(app: AppHandle, task: String) -> Result<(), StartError> {
    session::start(&app, task).await
}

/// Tell the running session something: a change of direction, or the answer to its question.
#[tauri::command]
pub fn say(state: State<'_, Shared>, text: String) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    match state.engine.lock().as_ref() {
        Some(engine) if state.is_running() => {
            engine.say(text);
            Ok(())
        }
        _ => Err("Nothing is running.".into()),
    }
}

#[tauri::command]
pub fn stop(app: AppHandle) {
    session::stop(&app);
}

#[tauri::command]
pub fn review(state: State<'_, Shared>, approve: bool) {
    if let Some(engine) = state.engine.lock().as_ref() {
        engine.review(approve);
    }
}

#[tauri::command]
pub fn pause(state: State<'_, Shared>) {
    if let Some(engine) = state.engine.lock().as_ref() {
        engine.pause();
    }
}

#[tauri::command]
pub fn resume(state: State<'_, Shared>) {
    if let Some(engine) = state.engine.lock().as_ref() {
        engine.resume();
    }
}

#[tauri::command]
pub fn is_running(state: State<'_, Shared>) -> bool {
    state.is_running()
}

/// Whether the microphone button can work, and why not when it cannot.
#[derive(Clone, Debug, Serialize)]
pub struct VoiceState {
    pub enabled: bool,
    pub ready: bool,
    /// The service recordings go to, as a person knows it.
    pub service: String,
    pub model: String,
    pub reason: String,
}

#[tauri::command]
pub fn voice_state(state: State<'_, Shared>) -> VoiceState {
    let cfg = state.cfg.lock().clone();
    if state.fake {
        return VoiceState {
            enabled: cfg.voice.enabled,
            ready: cfg.voice.enabled,
            service: "Fake".into(),
            model: "none".into(),
            reason: String::new(),
        };
    }
    match voice::resolve(&cfg, &key_for) {
        Ok(t) => VoiceState {
            enabled: true,
            ready: true,
            service: uiconfig::label(t.service).into(),
            model: t.model,
            reason: String::new(),
        },
        Err(reason) => VoiceState {
            enabled: cfg.voice.enabled,
            ready: false,
            service: String::new(),
            model: String::new(),
            reason,
        },
    }
}

/// Turn a recording into text. The audio arrives as the raw request body, its type in the
/// `x-audio-type` header.
#[tauri::command]
pub async fn transcribe(
    state: State<'_, Shared>,
    request: tauri::ipc::Request<'_>,
) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(audio) = request.body() else {
        return Err("The recording did not arrive.".into());
    };
    let audio = audio.clone();
    let mime = request
        .headers()
        .get("x-audio-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("audio/webm")
        .to_string();
    let cfg = state.cfg.lock().clone();
    if state.fake {
        fake::trace(&format!(
            "transcribe {} bytes {mime} (not sent: fake)",
            audio.len()
        ));
        return Ok("Create a new note titled Groceries".into());
    }
    let target = voice::resolve(&cfg, &key_for)?;
    voice::transcribe(&state.http, &target, audio, &mime).await
}

/// Look for a newer version now. With automatic updates on it is also downloaded and installed.
#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    state: State<'_, Shared>,
) -> Result<update::Status, String> {
    let download = state.cfg.lock().auto_update;
    Ok(update::check(&app, state.inner(), download).await)
}

/// Download and install the newest version (the Install button when automatic updates are off).
#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    state: State<'_, Shared>,
) -> Result<update::Status, String> {
    Ok(update::check(&app, state.inner(), true).await)
}

#[tauri::command]
pub async fn show_settings(app: AppHandle, section: Option<String>) -> Result<(), String> {
    windows::open_settings(&app, section.as_deref().unwrap_or("general"));
    Ok(())
}

#[tauri::command]
pub fn hide_bar(app: AppHandle) {
    windows::hide_bar(&app);
}

/// Show the bar and give it the keyboard ("Try it" at the end of first-run setup).
#[tauri::command]
pub async fn show_bar(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if window.label() == windows::ONBOARDING {
        let _ = window.close();
    }
    windows::show_bar(&app, true);
    Ok(())
}

/// A page has drawn and wants its window shown.
#[tauri::command]
pub async fn page_ready(window: WebviewWindow) -> Result<(), String> {
    windows::page_ready(&window);
    Ok(())
}

/// The last tasks, newest first, for arrow-up in the bar.
#[tauri::command]
pub fn history(state: State<'_, Shared>) -> Vec<String> {
    state.history.lock().clone()
}

/// Stop listening for the shortcut while the settings window records a new one.
#[tauri::command]
pub fn pause_shortcut(app: AppHandle) {
    shortcut::pause(&app);
}

#[tauri::command]
pub fn resume_shortcut(app: AppHandle) -> Result<(), String> {
    shortcut::apply(&app)
}

/// Restart the app (Screen Recording only takes effect in a fresh process).
#[tauri::command]
pub fn restart(app: AppHandle, state: State<'_, Shared>) {
    if state.fake {
        fake::trace("restart (not done: fake)");
        return;
    }
    session::stop(&app);
    app.request_restart();
}

/// A note from a page for the developer trace. Does nothing without OPENDIVE_FAKE=1.
#[tauri::command]
pub fn trace(window: WebviewWindow, line: String) {
    fake::trace(&format!("page {} {line}", window.label()));
}

#[tauri::command]
pub fn quit(app: AppHandle) {
    crate::quit(&app);
}
