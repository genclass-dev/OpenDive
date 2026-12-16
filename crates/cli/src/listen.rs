// `opendive listen`: say what you want done instead of typing it.
// Role: opens the microphone (or plays a recording), feeds the speech pipeline of
// opendive-voice, prints the words as they are recognised, and follows the session the
// pipeline starts exactly as `opendive run` follows a typed one.
// Invariants: the microphone is open only while a request is being heard; nothing acts
// before the recogniser's final text; with --practice nothing on this computer is touched;
// the API key goes only to the transcription service the settings name.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use opendive_bench::scenarios;
use opendive_core::clock::now_ms;
use opendive_core::engine::{EngineEvent, Status, Vision};
use opendive_core::fake::FakePlatform;
use opendive_core::overlay::{NullOverlay, Overlay, OverlayCmd, Phase};
use opendive_model::Service;
use opendive_runtime::{build_model, Config, Runtime};
use opendive_voice::mic::Mic;
use opendive_voice::setup::Recogniser;
use opendive_voice::{Ending, Transcriber, Turn, TurnOpts, TurnTiming, VoiceEvent};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

use crate::term::{exit_code, Ui};

pub struct ListenArgs {
    /// A recording to use in place of the microphone.
    pub file: Option<PathBuf>,
    /// A practice task: its made-up desktop is used instead of the real screen.
    pub practice: Option<String>,
    /// Take one request and exit.
    pub once: bool,
}

/// Listen for spoken requests and exit the process.
pub fn listen(cfg: Config, args: ListenArgs, ui: Ui) -> ! {
    let real = args.practice.is_none();
    if real && crate::screen_is_off() {
        std::process::exit(2);
    }
    let overlay = real && cfg.overlay && !ui.json;
    if overlay {
        opendive_overlay::run_app(move || std::process::exit(block(cfg, args, ui, true)))
    } else {
        std::process::exit(block(cfg, args, ui, false))
    }
}

fn block(cfg: Config, args: ListenArgs, ui: Ui, native_overlay: bool) -> i32 {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(session(cfg, args, ui, native_overlay)),
        Err(e) => {
            eprintln!("opendive: cannot start: {e}");
            1
        }
    }
}

/// The key for a service: the one the settings already resolved for the model's own
/// service, else the service's environment variables, else the key file.
fn key_of(cfg: &Config, service: Service) -> Option<String> {
    if service == cfg.provider.service && !cfg.provider.api_key.trim().is_empty() {
        return Some(cfg.provider.api_key.trim().to_string());
    }
    service
        .info()
        .key_env
        .iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .or_else(|| opendive_runtime::keys::get(service.name()))
}

/// How speech is recognised under these settings.
pub fn recogniser(cfg: &Config) -> Result<Recogniser, String> {
    let target =
        opendive_runtime::voice::resolve(cfg, &|s| key_of(cfg, s), &|s| s.info().name.to_string())?;
    Ok(Recogniser {
        base_url: target.base_url,
        key: target.key,
        model: target.model,
        streaming: cfg.voice.streaming,
        double_check: cfg.voice.double_check,
        language: String::new(),
    })
}

/// Where a request is carried out.
struct Stage {
    runtime: Runtime,
    overlay: Arc<dyn Overlay>,
    /// The practice desktop and the name of its task, when there is one.
    practice: Option<(FakePlatform, &'static str)>,
}

fn stage(mut cfg: Config, args: &ListenArgs, ui: Ui, native_overlay: bool) -> Result<Stage, i32> {
    let Some(name) = &args.practice else {
        let (runtime, overlay) = crate::run::open(cfg, ui, native_overlay)?;
        return Ok(Stage {
            runtime,
            overlay,
            practice: None,
        });
    };
    let all = scenarios();
    let Some(s) = all.iter().find(|s| s.name == name.as_str()) else {
        eprintln!(
            "opendive: no such practice task. Available: {}",
            all.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")
        );
        return Err(2);
    };
    // The practice desktop has no pixels to send and nobody to ask.
    cfg.vision = Vision::Off;
    cfg.review = false;
    let model = build_model(&cfg).map_err(|e| {
        eprintln!("{} {e}", ui.bad());
        2
    })?;
    let platform = (s.build)();
    let overlay: Arc<dyn Overlay> = Arc::new(NullOverlay);
    let runtime = Runtime::with_parts(cfg, Arc::new(platform.clone()), model, overlay.clone());
    Ok(Stage {
        runtime,
        overlay,
        practice: Some((platform, s.name)),
    })
}

async fn session(cfg: Config, args: ListenArgs, ui: Ui, native_overlay: bool) -> i32 {
    let recogniser = match recogniser(&cfg) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{} {e}", ui.bad());
            return 2;
        }
    };
    let early = cfg.voice.early_start;
    let stage = match stage(cfg, &args, ui, native_overlay) {
        Ok(stage) => stage,
        Err(code) => return code,
    };
    let stt = recogniser.build();
    if !ui.json {
        let place = match &stage.practice {
            Some((_, name)) => {
                format!("practice desktop \"{name}\" (nothing on your computer is touched)")
            }
            None => stage.runtime.platform.os().code().to_string(),
        };
        println!(
            "{} {} · {} · speech: {} · {}",
            ui.bold("OpenDive"),
            env!("CARGO_PKG_VERSION"),
            stage.runtime.model.id(),
            recogniser.describe(),
            place
        );
    }
    // Both connections are open before the first word.
    stage.runtime.engine.warm();
    stt.warm().await;

    let mut lines = crate::run::stdin_lines();
    let mut lines_open = true;
    let repeat = !args.once && args.file.is_none() && stage.practice.is_none();
    let mut code;
    loop {
        code = one(
            &stage,
            stt.as_ref(),
            &args,
            early,
            ui,
            &mut lines,
            &mut lines_open,
        )
        .await;
        if !repeat || code == 130 || code == 2 {
            break;
        }
    }
    stage.overlay.send(OverlayCmd::Hide);
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    code
}

/// Rewrite the line of words heard so far.
fn show_heard(ui: Ui, live: bool, text: &str) {
    if ui.json || !live {
        return;
    }
    let shown: String = text
        .chars()
        .rev()
        .take(100)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    print!("\r\x1b[2K{} {}", ui.dim("…"), ui.dim(&shown));
    let _ = std::io::stdout().flush();
}

fn clear_heard(ui: Ui, live: bool) {
    if !ui.json && live {
        print!("\r\x1b[2K");
        let _ = std::io::stdout().flush();
    }
}

/// When the first action began, on the clock of `now_ms`; zero until then.
fn first_action_clock(runtime: &Runtime) -> (Arc<AtomicU64>, tokio::task::JoinHandle<()>) {
    let at = Arc::new(AtomicU64::new(0));
    let slot = at.clone();
    let mut events = runtime.engine.subscribe();
    let task = tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(EngineEvent::Phase(Phase::Acting)) => {
                    let _ = slot.compare_exchange(
                        0,
                        now_ms().max(1),
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    );
                }
                Ok(EngineEvent::Finished(_)) | Err(RecvError::Closed) => break,
                Ok(_) | Err(RecvError::Lagged(_)) => {}
            }
        }
    });
    (at, task)
}

/// "0.61 s" for a time after the end of speech, or "-" when it did not happen.
fn after(t: u64, speech_end: u64) -> String {
    if t == 0 || speech_end == 0 {
        return "-".into();
    }
    format!("{:.2} s", t.saturating_sub(speech_end) as f64 / 1000.0)
}

/// The timing of one spoken request in words.
pub fn timing_line(t: &TurnTiming, first_action_ms: u64) -> String {
    format!(
        "after you stopped speaking: words confirmed {} · first action {}{}",
        after(t.final_ms, t.speech_end_ms),
        after(first_action_ms, t.speech_end_ms),
        if t.early_starts > 0 {
            " · the model was asked before the words were confirmed"
        } else {
            ""
        }
    )
}

/// Hear one request and carry it out. Returns the exit code it would end the process with.
async fn one(
    stage: &Stage,
    stt: &dyn Transcriber,
    args: &ListenArgs,
    early: bool,
    ui: Ui,
    lines: &mut mpsc::UnboundedReceiver<String>,
    lines_open: &mut bool,
) -> i32 {
    let runtime = &stage.runtime;
    let live = std::io::stdout().is_terminal();
    let events = runtime.engine.subscribe();
    let (first_action, clock) = first_action_clock(runtime);

    let (tx, mut heard) = mpsc::unbounded_channel();
    let mut opts = if args.file.is_some() {
        TurnOpts::default()
    } else {
        TurnOpts::hands_free()
    };
    opts.speculate = early;
    let turn = Turn::begin(&runtime.engine, stt, opts, Some(tx));
    let sink = turn.sink();

    // The source of the audio: a recording played at the speed it was spoken, or the microphone.
    let mut mic = None;
    let mut playing = None;
    match &args.file {
        Some(path) => {
            let samples = match opendive_voice::audio::read_file(path) {
                Ok(samples) => samples,
                Err(e) => {
                    sink.cancel();
                    clock.abort();
                    eprintln!("{} {e}", ui.bad());
                    return 2;
                }
            };
            let into = sink.clone();
            playing = Some(tokio::spawn(async move {
                opendive_voice::mic::play(&samples, 150, |a| into.push(a)).await;
                // The talk key comes up.
                into.end();
            }));
        }
        None => {
            let into = sink.clone();
            match Mic::open(move |a| into.push(a)) {
                Ok(m) => mic = Some(m),
                Err(e) => {
                    sink.cancel();
                    clock.abort();
                    eprintln!("{} {e}", ui.bad());
                    return 2;
                }
            }
        }
    }
    if !ui.json {
        match (&mic, &args.file) {
            (Some(m), _) => println!(
                "{} Listening on {}. Say what you want done. Ctrl-C to quit.",
                ui.accent("●"),
                m.device
            ),
            (None, Some(path)) => println!("{} Playing {}", ui.accent("●"), path.display()),
            _ => {}
        }
    }
    if !runtime.engine.is_running() {
        stage.overlay.send(OverlayCmd::Phase(Phase::Listening));
    }

    let result = turn.result();
    tokio::pin!(result);
    let result = loop {
        tokio::select! {
            r = &mut result => break r,
            Some(ev) = heard.recv() => {
                if let VoiceEvent::Partial(text) = ev {
                    show_heard(ui, live, &text);
                    if !runtime.engine.is_running() {
                        stage.overlay.send(OverlayCmd::Caption(Some(text)));
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                sink.cancel();
                clear_heard(ui, live);
                clock.abort();
                return 130;
            }
        }
    };
    // The words are final: the microphone is closed.
    drop(mic);
    if let Some(playing) = playing {
        playing.abort();
    }
    clear_heard(ui, live);

    if let Some(error) = &result.error {
        clock.abort();
        eprintln!("{} {error}", ui.bad());
        return 1;
    }
    let Some(handle) = result.session else {
        clock.abort();
        if result.ending == Ending::Empty || result.text.trim().is_empty() {
            if !ui.json {
                println!("{}", ui.dim("Heard nothing."));
            }
            stage.overlay.send(OverlayCmd::Hide);
            return if args.file.is_some() || args.once {
                1
            } else {
                0
            };
        }
        // The words went to a task that was already running.
        return 0;
    };
    if !ui.json {
        println!("{} {}", ui.accent("›"), result.text);
    }
    let outcome = crate::run::follow(runtime, events, handle, lines, lines_open, ui).await;
    clock.abort();
    let first = first_action.load(Ordering::SeqCst);
    let t = result.timing;
    if ui.json {
        let line = serde_json::json!({
            "heard": result.text,
            "early_starts": t.early_starts,
            "confirmed_after_speech_ms": (t.final_ms > 0).then(|| t.final_ms.saturating_sub(t.speech_end_ms)),
            "first_action_after_speech_ms": (first > 0).then(|| first.saturating_sub(t.speech_end_ms)),
        });
        println!("{line}");
    }
    ui.outcome(&outcome);
    if !ui.json && (ui.timing || stage.practice.is_some()) {
        println!("  {}", ui.dim(&timing_line(&t, first)));
    }
    if let Some((platform, name)) = &stage.practice {
        let scenario = scenarios().into_iter().find(|s| s.name == *name);
        if let Some(s) = scenario {
            let checked = (s.check)(platform);
            if !ui.json {
                match &checked {
                    Ok(()) => println!("{} The practice task was done correctly.", ui.ok()),
                    Err(why) => println!(
                        "{} The practice desktop is not in the state its task asks for: {why}",
                        ui.amber("!")
                    ),
                }
            }
            if outcome.status == Status::Done && checked.is_err() {
                return 1;
            }
        }
    }
    exit_code(outcome.status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_given_from_the_end_of_speech() {
        let t = TurnTiming {
            speech_end_ms: 10_000,
            final_ms: 10_610,
            early_starts: 1,
            ..TurnTiming::default()
        };
        let line = timing_line(&t, 10_950);
        assert!(line.contains("words confirmed 0.61 s"), "{line}");
        assert!(line.contains("first action 0.95 s"), "{line}");
        assert!(
            line.contains("asked before the words were confirmed"),
            "{line}"
        );
        let none = timing_line(&TurnTiming::default(), 0);
        assert!(none.contains("words confirmed -"), "{none}");
        assert!(!none.contains("asked before"), "{none}");
    }

    #[test]
    fn voice_turned_off_is_said_plainly() {
        let mut cfg = Config::default();
        cfg.voice.enabled = false;
        let e = recogniser(&cfg).unwrap_err();
        assert!(e.contains("turned off"), "{e}");
    }
}
