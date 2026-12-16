// Running a task: building the runtime, starting the engine, forwarding its events to the
// windows, and tidying up when the session ends.
// Invariants: one session at a time (starting a task stops the one before it); every
// `EngineEvent` reaches the windows as the Tauri event "engine"; the engine is only ever
// started on the async runtime, never on the main thread; a session never starts without the
// Accessibility permission or without a model.

use std::sync::atomic::Ordering;
use std::time::Duration;

use opendive_core::engine::{EngineEvent, Outcome, Status, Who};
use opendive_core::overlay::{OverlayCmd, Phase};
use opendive_runtime::{build_model, Runtime};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::broadcast::error::RecvError;

use crate::state::{AppState, Shared};
use crate::{fake, tray, uiconfig, update, windows};

/// Why a task could not start, with the screen that fixes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StartError {
    /// "no_key", "no_permission", "no_model" or "failed".
    pub code: &'static str,
    /// One plain sentence.
    pub message: String,
    /// The settings section to open, and the label of the button that opens it.
    pub section: &'static str,
    pub action: &'static str,
}

impl StartError {
    fn new(
        code: &'static str,
        message: impl Into<String>,
        section: &'static str,
        action: &'static str,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            section,
            action,
        }
    }

    fn no_key(service: &str) -> Self {
        Self::new(
            "no_key",
            format!("{service} needs an API key."),
            "model",
            "Add key",
        )
    }

    fn no_permission() -> Self {
        Self::new(
            "no_permission",
            "OpenDive needs the Accessibility permission to work your apps.",
            "permissions",
            "Open Permissions",
        )
    }
}

/// What the windows are told when a session starts or ends (the Tauri event "session").
#[derive(Clone, Debug, Serialize)]
pub struct SessionEvent {
    pub running: bool,
    pub task: Option<String>,
    pub outcome: Option<Outcome>,
}

/// A core error as one plain sentence, without the internal prefix.
pub fn plain(e: &opendive_core::Error) -> String {
    use opendive_core::Error as E;
    match e {
        E::Permission(kind) => format!("The {} permission is off.", permission_name(*kind)),
        E::Model(m) | E::Os(m) | E::NotFound(m) | E::Timeout(m) | E::Blocked(m) => {
            let mut text = m.trim().to_string();
            if let Some(first) = text.chars().next() {
                text = first.to_uppercase().collect::<String>() + &text[first.len_utf8()..];
            }
            text
        }
        E::Unsupported(what) => format!("Not supported here: {what}."),
        E::Cancelled => "Stopped.".into(),
    }
}

pub fn permission_name(kind: opendive_core::types::PermissionKind) -> &'static str {
    use opendive_core::types::PermissionKind as K;
    match kind {
        K::Accessibility => "Accessibility",
        K::ScreenCapture => "Screen Recording",
        K::Microphone => "Microphone",
    }
}

/// Build the runtime the settings ask for.
fn build(state: &AppState, task: &str) -> Result<Runtime, StartError> {
    let cfg = state.cfg.lock().clone();
    let overlay = state.session_overlay();
    let service = uiconfig::label(cfg.provider.service);
    if state.fake {
        // Two task texts stand in for the start failures, so the bar's handling can be seen.
        return match task {
            "fail:no_key" => Err(StartError::no_key(service)),
            "fail:no_permission" => Err(StartError::no_permission()),
            _ => Ok(fake::runtime(&cfg, task, overlay)),
        };
    }
    let platform = state
        .platform
        .clone()
        .map_err(|e| StartError::new("failed", e, "permissions", "Open Settings"))?;
    if cfg.missing_key() {
        return Err(StartError::no_key(service));
    }
    if cfg.provider.effective_base_url().is_empty() {
        return Err(StartError::new(
            "no_model",
            format!("{service} needs a server address."),
            "model",
            "Open Settings",
        ));
    }
    let model = build_model(&cfg)
        .map_err(|e| StartError::new("no_model", plain(&e), "model", "Open Settings"))?;
    // The app stays open, so it serves the pages of mini apps itself.
    Ok(Runtime::with_parts(cfg, platform, model, overlay)
        .remembering()
        .with_apps(opendive_runtime::apps::Host::Here { runner: None }))
}

/// Send every engine event to the windows until the engine goes away.
fn forward(app: AppHandle, state: Shared, runtime: &Runtime) {
    let mut events = runtime.engine.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    match &event {
                        EngineEvent::Phase(phase) => *state.phase.lock() = phase.clone(),
                        EngineEvent::Say {
                            who: Who::Agent,
                            text,
                        } if state.is_running() && !state.fake && state.cfg.lock().voice.speak => {
                            state.speaker.say(text);
                        }
                        _ => {}
                    }
                    fake::trace_event(&event);
                    let _ = app.emit("engine", &event);
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// The runtime the next task runs on: the current one, or a fresh one when the settings
/// changed. Checks the Accessibility permission and connects a fresh engine to the windows.
pub(crate) fn acquire(app: &AppHandle, state: &Shared, task: &str) -> Result<Runtime, StartError> {
    let (runtime, fresh) = {
        let mut slot = state.session.lock();
        let rebuild = state.fake || slot.dirty || slot.runtime.is_none();
        if rebuild {
            let runtime = build(state, task)?;
            if let Some(old) = slot.runtime.replace(runtime.clone()) {
                old.engine.stop();
            }
            slot.dirty = false;
            (runtime, true)
        } else {
            match slot.runtime.clone() {
                Some(runtime) => (runtime, false),
                None => {
                    return Err(StartError::new(
                        "failed",
                        "OpenDive could not start the task.",
                        "",
                        "",
                    ))
                }
            }
        }
    };
    if !state.fake && !runtime.platform.permissions().accessibility {
        return Err(StartError::no_permission());
    }
    if fresh {
        *state.engine.lock() = Some(runtime.engine.clone());
        forward(app.clone(), state.clone(), &runtime);
    }
    Ok(runtime)
}

/// A task is starting: the flags, the tray and the history say so. Returns its generation.
pub(crate) fn mark_started(app: &AppHandle, state: &Shared, task: &str) -> u64 {
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    state.running.store(true, Ordering::SeqCst);
    *state.phase.lock() = Phase::Thinking;
    state.speaker.stop();
    state.remember(task);
    tray::set_running(app, true);
    generation
}

/// Tell the windows that the task of `generation` is running.
pub(crate) fn announce(app: &AppHandle, generation: u64, task: &str) {
    let _ = app.emit(
        "session",
        SessionEvent {
            running: true,
            task: Some(task.to_string()),
            outcome: None,
        },
    );
    fake::trace(&format!("session start gen={generation} task={task:?}"));
}

/// Wait for a started session and report how it ended.
pub(crate) fn watch(
    app: &AppHandle,
    state: &Shared,
    generation: u64,
    handle: tokio::task::JoinHandle<Outcome>,
) {
    let app = app.clone();
    let state = state.clone();
    tauri::async_runtime::spawn(async move {
        let outcome = match handle.await {
            Ok(outcome) => outcome,
            Err(e) => Outcome {
                status: Status::Failed,
                summary: format!("The session ended unexpectedly ({e})."),
                turns: 0,
                actions: 0,
                total_ms: 0,
            },
        };
        finished(&app, &state, generation, outcome).await;
    });
}

/// Start `task`, stopping whatever was running. Returns once the engine has been started.
pub async fn start(app: &AppHandle, task: String) -> Result<(), StartError> {
    let state = app.state::<Shared>().inner().clone();
    let task = task.trim().to_string();
    if task.is_empty() {
        return Err(StartError::new(
            "failed",
            "Type what you want done.",
            "",
            "",
        ));
    }
    let runtime = acquire(app, &state, &task)?;
    let generation = mark_started(app, &state, &task);
    windows::yield_to_session(app);
    // Give the app the bar covered a moment to take the keyboard back before the first read.
    tokio::time::sleep(Duration::from_millis(160)).await;
    if state.generation.load(Ordering::SeqCst) != generation {
        return Ok(());
    }
    announce(app, generation, &task);
    let handle = runtime.start(task);
    watch(app, &state, generation, handle);
    Ok(())
}

fn linger(status: Status) -> Duration {
    Duration::from_millis(match status {
        Status::Done => 900,
        Status::Stopped => 600,
        Status::Failed | Status::OutOfTurns => 1100,
    })
}

async fn finished(app: &AppHandle, state: &Shared, generation: u64, outcome: Outcome) {
    fake::trace(&format!(
        "session end gen={generation} status={:?} summary={:?}",
        outcome.status, outcome.summary
    ));
    if state.generation.load(Ordering::SeqCst) != generation {
        // A newer task took over; this one's ending is not news.
        return;
    }
    state.running.store(false, Ordering::SeqCst);
    *state.phase.lock() = Phase::Idle;
    tray::set_running(app, false);
    if outcome.status != Status::Done {
        state.speaker.stop();
    }
    let _ = app.emit(
        "session",
        SessionEvent {
            running: false,
            task: None,
            outcome: Some(outcome.clone()),
        },
    );

    // The pill keeps its final word for a moment; without the overlay the bar already has it.
    if state.overlay_on() {
        tokio::time::sleep(linger(outcome.status)).await;
    }
    if state.generation.load(Ordering::SeqCst) != generation || state.is_running() {
        return;
    }
    state.overlay.send(OverlayCmd::Hide);
    windows::show_result(app, &outcome);
    update::install_when_idle(app, state).await;
}

/// Stop the running session now.
pub fn stop(app: &AppHandle) {
    crate::talk::cancel(app);
    let state = app.state::<Shared>();
    state.speaker.stop();
    let engine = state.engine.lock().clone();
    if let Some(engine) = engine {
        engine.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_errors_read_as_sentences() {
        assert_eq!(
            plain(&opendive_core::Error::Model("no API key for openai".into())),
            "No API key for openai"
        );
        assert_eq!(
            plain(&opendive_core::Error::Permission(
                opendive_core::types::PermissionKind::ScreenCapture
            )),
            "The Screen Recording permission is off."
        );
        assert_eq!(plain(&opendive_core::Error::Cancelled), "Stopped.");
    }

    #[test]
    fn start_failures_name_the_screen_that_fixes_them() {
        let key = StartError::no_key("OpenAI");
        assert_eq!(
            (key.code, key.section, key.action),
            ("no_key", "model", "Add key")
        );
        assert_eq!(key.message, "OpenAI needs an API key.");
        let permission = StartError::no_permission();
        assert_eq!(
            (permission.code, permission.section),
            ("no_permission", "permissions")
        );
        let json = serde_json::to_value(&key).unwrap();
        assert_eq!(json["section"], "model");
    }

    #[test]
    fn the_pill_keeps_its_final_word_under_a_second_and_a_half() {
        for s in [
            Status::Done,
            Status::Stopped,
            Status::Failed,
            Status::OutOfTurns,
        ] {
            assert!(linger(s) <= Duration::from_millis(1500));
        }
    }
}
