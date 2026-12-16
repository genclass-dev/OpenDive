// Push-to-talk: hold the shortcut, say what you want, let go.
// Role: opens the microphone for as long as the shortcut is held, feeds the speech pipeline
// (opendive_voice), shows the words on the overlay as they are recognised, and gives the
// session the pipeline started the same bookkeeping a typed task gets.
// Invariants: the microphone is open only between the press and the release; the audio goes
// only to the transcription service the settings name; nothing acts before the recogniser's
// final text (work started early stays unseen until then); one spoken request at a time; a
// failure is shown and leaves nothing running.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use opendive_core::engine::{Outcome, Status};
use opendive_core::overlay::{OverlayCmd, Phase};
use opendive_runtime::Config;
use opendive_voice::mic::Mic;
use opendive_voice::setup::Recogniser;
use opendive_voice::stt::Transcriber;
use opendive_voice::{AudioSink, Turn, TurnOpts, VoiceEvent};
use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;

use crate::state::{key_for, Shared};
use crate::{fake, session, voice, windows};

/// What the windows are told about a spoken request (event "talk").
#[derive(Clone, Debug, Serialize)]
pub struct TalkEvent {
    /// "listening", "heard" (words so far), "done" (the final words), "idle" or "error".
    pub state: &'static str,
    pub text: String,
}

#[derive(Default)]
pub struct Talk {
    /// The shortcut is down.
    pressed: AtomicBool,
    live: Mutex<Option<Live>>,
    /// The recogniser, kept between requests so that its connection stays open.
    recogniser: Mutex<Option<(Recogniser, Arc<dyn Transcriber>)>>,
    serial: AtomicU64,
}

struct Live {
    serial: u64,
    sink: AudioSink,
    /// Dropping it closes the microphone.
    mic: Option<Input>,
}

/// Where the audio comes from: the microphone, or (in the developer's scripted checks only)
/// a recording played at speaking pace.
struct Input {
    _mic: Option<Mic>,
    clip: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Input {
    fn drop(&mut self) {
        if let Some(clip) = self.clip.take() {
            clip.abort();
        }
    }
}

/// A recording that stands in for the microphone. Only read with `OPENDIVE_FAKE=1`.
fn stand_in() -> Option<std::path::PathBuf> {
    if !fake::enabled() {
        return None;
    }
    std::env::var_os("OPENDIVE_TALK_FILE").map(Into::into)
}

/// Start capturing into `sink`. Must run inside the async runtime.
fn open_input(sink: &AudioSink) -> Result<(Input, String), String> {
    let into = sink.clone();
    if let Some(path) = stand_in() {
        let samples = opendive_voice::audio::read_file(&path)?;
        let clip = tokio::spawn(async move {
            opendive_voice::mic::play(&samples, 3000, move |s| into.push(s)).await;
        });
        let input = Input {
            _mic: None,
            clip: Some(clip),
        };
        return Ok((input, format!("file {}", path.display())));
    }
    let mic = Mic::open(move |samples| into.push(samples))?;
    let device = mic.device.clone();
    Ok((
        Input {
            _mic: Some(mic),
            clip: None,
        },
        device,
    ))
}

/// How recordings are recognised under these settings.
fn recogniser_of(cfg: &Config) -> Result<Recogniser, String> {
    let target = voice::resolve(cfg, &key_for)?;
    Ok(Recogniser {
        base_url: target.base_url,
        key: target.key,
        model: target.model,
        streaming: cfg.voice.streaming,
        double_check: cfg.voice.double_check,
        language: opendive_runtime::voice::language(cfg),
    })
}

impl Talk {
    /// The recogniser for these settings, built once and reused while they stay the same.
    fn recogniser(&self, cfg: &Config) -> Result<Arc<dyn Transcriber>, String> {
        let wanted = recogniser_of(cfg)?;
        let mut slot = self.recogniser.lock();
        if let Some((have, built)) = slot.as_ref() {
            if *have == wanted {
                return Ok(built.clone());
            }
        }
        let built = wanted.build();
        *slot = Some((wanted, built.clone()));
        Ok(built)
    }
}

fn shared(app: &AppHandle) -> Shared {
    app.state::<Shared>().inner().clone()
}

/// Open the recogniser's connection ahead of the first request, so that the first words do
/// not wait for a handshake. Does nothing when voice is off or has no service.
pub fn warm(app: &AppHandle) {
    let state = shared(app);
    if state.fake && stand_in().is_none() {
        return;
    }
    let cfg = state.cfg.lock().clone();
    if !cfg.voice.enabled || cfg.voice.talk_hotkey.trim().is_empty() {
        return;
    }
    if let Ok(stt) = state.talk.recogniser(&cfg) {
        tauri::async_runtime::spawn(async move { stt.warm().await });
    }
}

/// The shortcut went down.
pub fn press(app: &AppHandle) {
    let state = shared(app);
    if state.talk.pressed.swap(true, Ordering::SeqCst) {
        // The key repeats while it is held.
        return;
    }
    let app = app.clone();
    // Opening the microphone can take a moment; the shortcut handler must not wait for it.
    let spawned = std::thread::Builder::new()
        .name("opendive-talk".into())
        .spawn(move || {
            let state = shared(&app);
            let started = tauri::async_runtime::block_on(async { begin(&app, &state) });
            match started {
                // Let go before the microphone was open: there is nothing to hear.
                Ok(()) if !state.talk.pressed.load(Ordering::SeqCst) => finish(&state),
                Ok(()) => {}
                Err(message) => fail(&app, &state, &message),
            }
        });
    if spawned.is_err() {
        state.talk.pressed.store(false, Ordering::SeqCst);
    }
}

/// The shortcut came up: the request is complete.
pub fn release(app: &AppHandle) {
    let state = shared(app);
    if state.talk.pressed.swap(false, Ordering::SeqCst) {
        finish(&state);
    }
}

/// Forget a request in progress (the app is quitting, or Stop was pressed).
pub fn cancel(app: &AppHandle) {
    let state = shared(app);
    state.talk.pressed.store(false, Ordering::SeqCst);
    let mut live = state.talk.live.lock();
    if let Some(live) = live.as_mut() {
        live.mic = None;
        live.sink.cancel();
    }
}

/// Close the microphone and tell the pipeline the speaker is done.
fn finish(state: &Shared) {
    if let Some(live) = state.talk.live.lock().as_mut() {
        live.mic = None;
        live.sink.end();
    }
}

/// Start listening. Must run inside the async runtime.
fn begin(app: &AppHandle, state: &Shared) -> Result<(), String> {
    if state.talk.live.lock().is_some() {
        return Ok(());
    }
    if state.fake && stand_in().is_none() {
        return Err(
            "Push-to-talk needs a real microphone and is off in the developer's fake mode.".into(),
        );
    }
    let cfg = state.cfg.lock().clone();
    let stt = state.talk.recogniser(&cfg)?;
    let runtime = session::acquire(app, state, "").map_err(|e| e.message)?;
    // The request is about the app in front, not about OpenDive's own bar.
    if windows::bar_visible(app) {
        windows::yield_to_session(app);
    }

    let (tx, rx) = mpsc::unbounded_channel();
    let opts = TurnOpts {
        speculate: cfg.voice.early_start,
        ..TurnOpts::default()
    };
    let turn = Turn::begin(&runtime.engine, stt.as_ref(), opts, Some(tx));
    let sink = turn.sink();
    let (input, device) = match open_input(&sink) {
        Ok(opened) => opened,
        Err(e) => {
            sink.cancel();
            return Err(e);
        }
    };
    let serial = state.talk.serial.fetch_add(1, Ordering::SeqCst) + 1;
    fake::trace(&format!("talk listening serial={serial} device={device:?}"));
    *state.talk.live.lock() = Some(Live {
        serial,
        sink,
        mic: Some(input),
    });
    if !state.is_running() {
        state
            .session_overlay()
            .send(OverlayCmd::Phase(Phase::Listening));
    }
    tell(app, "listening", "");
    tauri::async_runtime::spawn(follow(app.clone(), state.clone(), serial, turn, rx));
    Ok(())
}

fn tell(app: &AppHandle, state: &'static str, text: &str) {
    let _ = app.emit(
        "talk",
        TalkEvent {
            state,
            text: text.to_string(),
        },
    );
}

/// Show the words as they arrive, then hand over the session the pipeline started.
async fn follow(
    app: AppHandle,
    state: Shared,
    serial: u64,
    turn: Turn,
    mut events: mpsc::UnboundedReceiver<VoiceEvent>,
) {
    let overlay = state.session_overlay();
    let result = turn.result();
    tokio::pin!(result);
    let result = loop {
        tokio::select! {
            r = &mut result => break r,
            Some(event) = events.recv() => {
                if let VoiceEvent::Partial(text) = event {
                    let text = text.trim();
                    if !text.is_empty() {
                        if !state.is_running() {
                            overlay.send(OverlayCmd::Caption(Some(text.to_string())));
                        }
                        tell(&app, "heard", text);
                    }
                }
            }
        }
    };
    {
        let mut live = state.talk.live.lock();
        if live.as_ref().is_some_and(|l| l.serial == serial) {
            *live = None;
        }
    }
    let t = result.timing;
    fake::trace(&format!(
        "talk end serial={serial} ending={:?} early_starts={} final_after_end_ms={} text={:?}",
        result.ending,
        t.early_starts,
        t.final_ms.saturating_sub(t.end_ms),
        result.text
    ));
    if let Some(error) = result.error {
        fail(&app, &state, &sentence(&error));
        return;
    }
    if let Some(handle) = result.session {
        tell(&app, "done", &result.text);
        let generation = session::mark_started(&app, &state, &result.text);
        session::announce(&app, generation, &result.text);
        session::watch(&app, &state, generation, handle);
    } else {
        // Words for a task that was already running, or nothing was said.
        tell(
            &app,
            if result.said { "done" } else { "idle" },
            &result.text,
        );
        if !state.is_running() {
            overlay.send(OverlayCmd::Hide);
        }
    }
    // The connection is reused by the next request while it is fresh.
    warm(&app);
}

/// An error from the pipeline as a sentence for a person.
fn sentence(error: &str) -> String {
    let mut text = error.trim().trim_end_matches('.').to_string();
    if let Some(first) = text.chars().next() {
        text = first.to_uppercase().collect::<String>() + &text[first.len_utf8()..];
    }
    format!("{text}.")
}

/// Show why a spoken request did not start, and leave nothing listening.
fn fail(app: &AppHandle, state: &Shared, message: &str) {
    state.talk.pressed.store(false, Ordering::SeqCst);
    if let Some(mut live) = state.talk.live.lock().take() {
        live.mic = None;
        live.sink.cancel();
    }
    fake::trace(&format!("talk failed: {message}"));
    tell(app, "error", message);
    if state.is_running() {
        return;
    }
    state.overlay.send(OverlayCmd::Hide);
    windows::show_result(
        app,
        &Outcome {
            status: Status::Failed,
            summary: message.to_string(),
            turns: 0,
            actions: 0,
            total_ms: 0,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_errors_read_as_sentences() {
        assert_eq!(
            sentence("the recogniser stopped"),
            "The recogniser stopped."
        );
        assert_eq!(
            sentence("No microphone was found."),
            "No microphone was found."
        );
    }

    #[test]
    fn the_recogniser_follows_the_settings() {
        let mut cfg = Config::default();
        cfg.voice.enabled = false;
        assert!(
            recogniser_of(&cfg).is_err(),
            "voice off means no recogniser"
        );
    }
}
