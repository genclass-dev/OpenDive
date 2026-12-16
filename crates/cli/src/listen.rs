// `opendive listen`: say what you want done instead of typing it.
// Role: opens the microphone (or plays a recording), feeds the speech pipeline of
// opendive-voice, prints the words as they are recognised, and follows the session the
// pipeline starts exactly as `opendive run` follows a typed one.
// While a task runs the microphone stays open, so the user can talk over it: a voice pauses
// the task at once, and the words, once confirmed, stop it, answer its question or change its
// direction. Sound goes to the transcription service only from the moment a voice is heard
// until the words are final; silence while a task works is checked on this computer alone.
// Invariants: nothing acts before the recogniser's final text; with --practice nothing on
// this computer is touched; the API key goes only to the transcription service the settings
// name; with --no-interrupt the microphone is closed while a task runs.

use std::collections::VecDeque;
use std::future::Future;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use opendive_bench::scenarios;
use opendive_core::clock::now_ms;
use opendive_core::engine::{EngineEvent, Heard, Outcome, Status, Vision};
use opendive_core::fake::FakePlatform;
use opendive_core::overlay::{NullOverlay, Overlay, OverlayCmd, Phase};
use opendive_model::Service;
use opendive_runtime::{build_model, Config, Runtime};
use opendive_voice::mic::Mic;
use opendive_voice::setup::Recogniser;
use opendive_voice::vad::Vad;
use opendive_voice::{
    AudioSink, Ending, Transcriber, Turn, TurnOpts, TurnResult, TurnTiming, VoiceEvent, SAMPLE_RATE,
};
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
    /// Keep the microphone closed while a task runs.
    pub no_interrupt: bool,
    /// A second recording, played while the task runs as if the user spoke over it.
    pub then: Option<PathBuf>,
    /// How long after the task's first action the second recording starts.
    pub then_after_ms: u64,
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
    // Nobody is there to ask, and most practice desktops have no pixels to send.
    let platform = (s.build)();
    if !opendive_core::platform::Platform::has_pixels(&platform) {
        cfg.vision = Vision::Off;
    }
    cfg.review = false;
    let model = build_model(&cfg).map_err(|e| {
        eprintln!("{} {e}", ui.bad());
        2
    })?;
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

/// Play a recording into the open microphone once the task has begun to act, as if the user
/// spoke over it. For tests, demonstrations and measurements.
fn speak_over(
    path: PathBuf,
    after_ms: u64,
    first_action: Arc<AtomicU64>,
    into: mpsc::UnboundedSender<Vec<i16>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let samples = match opendive_voice::audio::read_file(&path) {
            Ok(samples) => samples,
            Err(e) => {
                eprintln!("opendive: {e}");
                return;
            }
        };
        while first_action.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(after_ms)).await;
        opendive_voice::mic::play(&samples, 1500, |a| {
            let _ = into.send(a.to_vec());
        })
        .await;
    })
}

/// One time the user talked over a running task, with when things happened.
struct Cut {
    text: String,
    heard: Option<Heard>,
    /// When the voice was first heard, on the clock of `now_ms`.
    began_ms: u64,
    speech_end_ms: u64,
    confirmed_ms: u64,
    /// Steps that began between the voice being heard and the words being confirmed.
    steps_meanwhile: u32,
    /// When the first step after the words began; zero when there was none.
    next_step_ms: u64,
}

impl Cut {
    fn what(&self) -> &'static str {
        match self.heard {
            Some(Heard::Stopped) => "stopped",
            Some(Heard::Approved) => "approved",
            Some(Heard::Declined) => "declined",
            Some(Heard::Told) => "redirected",
            Some(Heard::Nothing) | None => "nothing",
        }
    }

    fn line(&self) -> String {
        format!(
            "you spoke over it ({}): steps begun while you spoke {} · words confirmed {} after you stopped · next step {}",
            self.what(),
            self.steps_meanwhile,
            after(self.confirmed_ms, self.speech_end_ms),
            after(self.next_step_ms, self.speech_end_ms),
        )
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "heard": self.text,
            "result": self.what(),
            "steps_while_speaking": self.steps_meanwhile,
            "speech_ms": self.speech_end_ms.saturating_sub(self.began_ms),
            "confirmed_after_speech_ms": (self.confirmed_ms > 0 && self.speech_end_ms > 0)
                .then(|| self.confirmed_ms.saturating_sub(self.speech_end_ms)),
            "next_step_after_speech_ms": (self.next_step_ms > 0 && self.speech_end_ms > 0)
                .then(|| self.next_step_ms.saturating_sub(self.speech_end_ms)),
        })
    }
}

/// Audio kept from just before a voice is noticed, so the first word is not clipped.
const LEAD_SAMPLES: usize = SAMPLE_RATE as usize * 4 / 10;

/// Follows a running task with the microphone open.
struct Ear<'a> {
    stage: &'a Stage,
    stt: &'a dyn Transcriber,
    ui: Ui,
    live: bool,
}

impl Ear<'_> {
    /// Follow the task to its end as `run::follow` does, and hear the user talk over it.
    /// Words that arrive just as the task ends start the next one, which is followed too.
    async fn follow(
        &self,
        mut events: tokio::sync::broadcast::Receiver<EngineEvent>,
        mut handle: tokio::task::JoinHandle<Outcome>,
        lines: &mut mpsc::UnboundedReceiver<String>,
        lines_open: &mut bool,
        audio: &mut mpsc::UnboundedReceiver<Vec<i16>>,
        cuts: &mut Vec<Cut>,
    ) -> Outcome {
        let engine = &self.stage.runtime.engine;
        let ui = self.ui;
        let mut reviewing = false;
        let mut interrupts = 0u32;
        // The task has ended; only a voice turn still in flight keeps the loop going.
        let mut ended = false;
        let mut audio_open = true;

        // Listening for a voice, on this computer only.
        let mut gate = Vad::new();
        let mut lead: VecDeque<Vec<i16>> = VecDeque::new();
        let mut lead_len = 0usize;
        // A voice was heard: its words are being recognised.
        let mut sink: Option<AudioSink> = None;
        let mut turn: Option<Pin<Box<dyn Future<Output = TurnResult> + Send>>> = None;
        let mut heard: Option<mpsc::UnboundedReceiver<VoiceEvent>> = None;
        let mut began_ms = 0u64;
        let mut steps_meanwhile = 0u32;

        loop {
            if ended && turn.is_none() {
                break;
            }
            tokio::select! {
                ev = events.recv() => match ev {
                    Ok(EngineEvent::Finished(o)) => {
                        ui.event(&EngineEvent::Finished(o), reviewing);
                        ended = true;
                    }
                    Ok(ev) => {
                        if let EngineEvent::Action { ok: true, ms, .. } = &ev {
                            // When the step began, not when it was reported.
                            let step_began = now_ms().saturating_sub(*ms as u64);
                            if turn.is_some() {
                                if step_began > began_ms {
                                    steps_meanwhile += 1;
                                }
                            } else if let Some(cut) = cuts.last_mut() {
                                if cut.next_step_ms == 0 {
                                    cut.next_step_ms = step_began;
                                }
                            }
                        }
                        reviewing = ui.event(&ev, reviewing);
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => ended = true,
                },
                a = audio.recv(), if audio_open => match a {
                    None => audio_open = false,
                    Some(a) => match &sink {
                        Some(sink) => sink.push(&a),
                        None if ended => {}
                        None => {
                            let voiced = gate.push(&a);
                            lead_len += a.len();
                            lead.push_back(a);
                            while lead_len > LEAD_SAMPLES && lead.len() > 1 {
                                lead_len -= lead.pop_front().map(|a| a.len()).unwrap_or(0);
                            }
                            if voiced {
                                // Somebody is talking: hear them out. The pipeline pauses
                                // the task as soon as it hears the voice in what it is given.
                                let (tx, rx) = mpsc::unbounded_channel();
                                let opts = TurnOpts {
                                    speculate: false,
                                    prepare: false,
                                    no_speech_ms: 2_000,
                                    max_ms: 30_000,
                                    ..TurnOpts::hands_free()
                                };
                                let t = Turn::begin(engine, self.stt, opts, Some(tx));
                                let s = t.sink();
                                for a in lead.drain(..) {
                                    s.push(&a);
                                }
                                lead_len = 0;
                                began_ms = now_ms();
                                steps_meanwhile = 0;
                                sink = Some(s);
                                turn = Some(Box::pin(t.result()));
                                heard = Some(rx);
                            }
                        }
                    },
                },
                Some(ev) = async { heard.as_mut().unwrap().recv().await }, if heard.is_some() => {
                    if let VoiceEvent::Partial(text) = ev {
                        show_heard(ui, self.live, &text);
                        self.stage.overlay.send(OverlayCmd::Caption(Some(text)));
                    }
                }
                r = async { turn.as_mut().unwrap().await }, if turn.is_some() => {
                    turn = None;
                    sink = None;
                    heard = None;
                    gate = Vad::new();
                    clear_heard(ui, self.live);
                    if let Some(error) = &r.error {
                        eprintln!("{} {error}", ui.bad());
                    }
                    let text = r.text.trim().to_string();
                    if let Some(next) = r.session {
                        // The task ended while they spoke: the words are the next request.
                        handle = next;
                        ended = false;
                        if !ui.json {
                            println!("{} {}", ui.accent("›"), text);
                        }
                    } else if !text.is_empty() && r.said {
                        if !ui.json {
                            let mark = if r.heard == Some(Heard::Stopped) { "■" } else { "›" };
                            println!("{} {}", ui.accent(mark), text);
                        }
                        cuts.push(Cut {
                            text,
                            heard: r.heard,
                            began_ms,
                            speech_end_ms: r.timing.speech_end_ms,
                            confirmed_ms: r.timing.final_ms,
                            steps_meanwhile,
                            next_step_ms: 0,
                        });
                    }
                }
                line = lines.recv(), if *lines_open => match line {
                    None => *lines_open = false,
                    Some(line) => {
                        let text = line.trim();
                        let lower = text.to_lowercase();
                        if reviewing {
                            match lower.as_str() {
                                "" | "y" | "yes" | "ok" => engine.review(true),
                                "n" | "no" | "cancel" => engine.review(false),
                                _ => {
                                    engine.review(false);
                                    engine.say(text);
                                }
                            }
                        } else if matches!(lower.as_str(), "stop" | "q" | "quit") {
                            engine.stop();
                        } else if !text.is_empty() {
                            engine.say(text);
                        }
                    }
                },
                _ = tokio::signal::ctrl_c() => {
                    interrupts += 1;
                    if interrupts > 1 {
                        std::process::exit(130);
                    }
                    if let Some(sink) = &sink {
                        sink.cancel();
                    }
                    engine.stop();
                }
            }
        }
        match handle.await {
            Ok(o) => o,
            Err(e) => Outcome {
                status: Status::Failed,
                summary: format!("session ended unexpectedly: {e}"),
                turns: 0,
                actions: 0,
                total_ms: 0,
            },
        }
    }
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
    // The microphone's audio comes through here, so it can go to the request first and to
    // the open ear afterwards.
    let (audio_tx, mut audio) = mpsc::unbounded_channel::<Vec<i16>>();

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
            let into = audio_tx.clone();
            match Mic::open(move |a| {
                let _ = into.send(a.to_vec());
            }) {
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
            Some(a) = audio.recv() => sink.push(&a),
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
    // The words are final. The microphone stays open only to hear the user talk over the
    // task; otherwise it is closed here.
    let open_ear = !args.no_interrupt && (mic.is_some() || args.then.is_some());
    if !open_ear {
        mic = None;
    }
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
    let mut cuts = Vec::new();
    let outcome = if open_ear {
        // Whatever the microphone picked up while the words were being confirmed is the
        // tail of the request, not an interruption.
        while audio.try_recv().is_ok() {}
        let speaking = args.then.as_ref().map(|path| {
            speak_over(
                path.clone(),
                args.then_after_ms,
                first_action.clone(),
                audio_tx.clone(),
            )
        });
        let ear = Ear {
            stage,
            stt,
            ui,
            live,
        };
        let outcome = ear
            .follow(events, handle, lines, lines_open, &mut audio, &mut cuts)
            .await;
        if let Some(speaking) = speaking {
            speaking.abort();
        }
        outcome
    } else {
        crate::run::follow(runtime, events, handle, lines, lines_open, ui).await
    };
    drop(mic);
    clock.abort();
    let first = first_action.load(Ordering::SeqCst);
    let t = result.timing;
    if ui.json {
        let line = serde_json::json!({
            "heard": result.text,
            "early_starts": t.early_starts,
            "confirmed_after_speech_ms": (t.final_ms > 0).then(|| t.final_ms.saturating_sub(t.speech_end_ms)),
            "first_action_after_speech_ms": (first > 0).then(|| first.saturating_sub(t.speech_end_ms)),
            "interruptions": cuts.iter().map(Cut::json).collect::<Vec<_>>(),
        });
        println!("{line}");
    }
    ui.outcome(&outcome);
    if !ui.json && (ui.timing || stage.practice.is_some()) {
        println!("  {}", ui.dim(&timing_line(&t, first)));
        for cut in &cuts {
            println!("  {}", ui.dim(&cut.line()));
        }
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
