// `opendive listen`: say what you want done instead of typing it.
// Role: opens the microphone (or plays a recording), feeds the speech pipeline of
// opendive-voice, prints the words as they are recognised, and follows the session the
// pipeline starts exactly as `opendive run` follows a typed one.
// The microphone is opened once and stays open, so no first word is lost to it starting up.
// Sound goes to the transcription service only from the moment a voice is heard until the
// words are final; everything else is checked on this computer alone and forgotten.
// While a task runs the user can talk over it: a voice that keeps going (or a recognised
// word) pauses the task, and the words, once confirmed, stop it, answer its question or
// change its direction. A sound that turns out to be nothing changes nothing.
// The agent's words are spoken aloud; while they are, the microphone hears nothing, so the
// computer does not answer itself.
// Invariants: nothing acts before the recogniser's final text; with --practice nothing on
// this computer is touched; the API key goes only to the transcription service the settings
// name; with --no-interrupt nothing the microphone hears while a task runs is used.

use std::collections::VecDeque;
use std::future::Future;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use opendive_bench::scenarios;
use opendive_core::clock::now_ms;
use opendive_core::engine::{EngineEvent, Heard, Outcome, Status, Vision, Who};
use opendive_core::fake::FakePlatform;
use opendive_core::overlay::{NullOverlay, Overlay, OverlayCmd, Phase};
use opendive_model::Service;
use opendive_runtime::{build_model, Config, Runtime};
use opendive_voice::mic::Mic;
use opendive_voice::setup::Recogniser;
use opendive_voice::speak::Speaker;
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
    /// Play the recording through the path a microphone takes (waiting for a voice, ending
    /// on silence) instead of handing it over whole.
    pub as_mic: bool,
    /// Do not speak the agent's words aloud.
    pub quiet: bool,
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
        language: opendive_runtime::voice::language(cfg),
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

/// What the microphone hears, for as long as the program runs.
struct Hearing {
    audio: mpsc::UnboundedReceiver<Vec<i16>>,
    /// Another way in for audio: a recording that stands in for the user.
    tx: mpsc::UnboundedSender<Vec<i16>>,
    /// Decides, on this computer, whether there is a voice in it.
    gate: Gate,
    /// Set while a task runs with --no-interrupt: what is heard then is thrown away.
    closed: Arc<AtomicBool>,
    /// Audio comes from a microphone or from a recording played as one.
    live: bool,
    /// With a recording played as a microphone: how long to wait for a voice in it.
    patience_ms: Option<u64>,
    _mic: Option<Mic>,
}

/// Audio kept from just before a voice is noticed, so the first word is not clipped.
const LEAD_SAMPLES: usize = SAMPLE_RATE as usize * 4 / 10;

/// Listens for a voice without sending anything anywhere. It hears the room for the whole
/// session, so it knows how loud the room is and does not take that for a voice.
struct Gate {
    vad: Vad,
    lead: VecDeque<Vec<i16>>,
    len: usize,
}

impl Gate {
    fn new() -> Self {
        Self {
            vad: Vad::new(),
            lead: VecDeque::new(),
            len: 0,
        }
    }

    /// Take a piece of audio. When a voice is in it, returns that piece with the moment
    /// before it.
    fn push(&mut self, a: Vec<i16>) -> Option<Vec<Vec<i16>>> {
        let voiced = self.vad.push(&a);
        self.len += a.len();
        self.lead.push_back(a);
        while self.len > LEAD_SAMPLES && self.lead.len() > 1 {
            self.len -= self.lead.pop_front().map(|a| a.len()).unwrap_or(0);
        }
        if !voiced {
            return None;
        }
        self.len = 0;
        Some(self.lead.drain(..).collect())
    }

    /// The words are known: listen for the next voice, in the same room.
    fn rearm(&mut self) {
        self.vad.rewind();
        self.lead.clear();
        self.len = 0;
    }

    fn noise_db(&self) -> f32 {
        self.vad.noise_db()
    }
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
    // A recording is for tests and measurements: those stay silent.
    let speak = cfg.voice.speak && !args.quiet && !ui.json && args.file.is_none();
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

    // The agent's words, aloud.
    let speaker = Arc::new(Speaker::default());
    let voice = speak.then(|| {
        let speaker = speaker.clone();
        let mut events = stage.runtime.engine.subscribe();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(EngineEvent::Say {
                        who: Who::Agent,
                        text,
                    }) => speaker.say(&text),
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        })
    });

    // One microphone for every request: opening it takes a moment, and whatever is said in
    // that moment would be lost.
    let (tx, audio) = mpsc::unbounded_channel::<Vec<i16>>();
    let closed = Arc::new(AtomicBool::new(false));
    let mut mic = None;
    let mut patience_ms = None;
    let mut playing = None;
    match &args.file {
        None => {
            let (into, shut, own_voice) = (tx.clone(), closed.clone(), speaker.ears());
            match Mic::open(move |a| {
                // Not while the computer itself is talking: it would answer itself.
                if !shut.load(Ordering::Relaxed) && !own_voice.now() {
                    let _ = into.send(a.to_vec());
                }
            }) {
                Ok(m) => mic = Some(m),
                Err(e) => {
                    eprintln!("{} {e}", ui.bad());
                    return 2;
                }
            }
        }
        Some(path) if args.as_mic => {
            let samples = match opendive_voice::audio::read_file(path) {
                Ok(samples) => samples,
                Err(e) => {
                    eprintln!("{} {e}", ui.bad());
                    return 2;
                }
            };
            patience_ms = Some(samples.len() as u64 * 1000 / SAMPLE_RATE as u64 + 2_000);
            let into = tx.clone();
            playing = Some(tokio::spawn(async move {
                // A moment of room first, as a microphone would give.
                opendive_voice::mic::play(&vec![0i16; SAMPLE_RATE as usize / 2], 0, |a| {
                    let _ = into.send(a.to_vec());
                })
                .await;
                opendive_voice::mic::play(&samples, 4_000, |a| {
                    let _ = into.send(a.to_vec());
                })
                .await;
            }));
        }
        Some(_) => {}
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
    let mut hearing = Hearing {
        audio,
        tx,
        gate: Gate::new(),
        closed,
        live: mic.is_some() || args.as_mic,
        patience_ms,
        _mic: mic,
    };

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
            &mut hearing,
            &speaker,
            speak,
            &mut lines,
            &mut lines_open,
        )
        .await;
        if !repeat || code == 130 || code == 2 {
            break;
        }
    }
    if let Some(playing) = playing {
        playing.abort();
    }
    if let Some(voice) = voice {
        // Let it finish its sentence.
        let until = now_ms() + 6_000;
        while speaker.audible() && now_ms() < until {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        voice.abort();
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
        hearing: &mut Hearing,
        cuts: &mut Vec<Cut>,
    ) -> Outcome {
        let engine = &self.stage.runtime.engine;
        let ui = self.ui;
        let mut reviewing = false;
        let mut interrupts = 0u32;
        // The task has ended; only a voice turn still in flight keeps the loop going.
        let mut ended = false;
        let mut audio_open = true;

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
                        // The words heard so far share the line the event is printed on.
                        if turn.is_some() {
                            clear_heard(ui, self.live);
                        }
                        reviewing = ui.event(&ev, reviewing);
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => ended = true,
                },
                a = hearing.audio.recv(), if audio_open => match a {
                    None => audio_open = false,
                    Some(a) => match &sink {
                        Some(sink) => sink.push(&a),
                        // Kept for the request that may follow the task.
                        None if ended => {
                            hearing.gate.push(a);
                        }
                        None => {
                            if let Some(lead) = hearing.gate.push(a) {
                                // Somebody may be talking: hear them out. The task makes
                                // way once the voice keeps going or a word is recognised.
                                let (tx, rx) = mpsc::unbounded_channel();
                                let opts = TurnOpts {
                                    speculate: false,
                                    prepare: false,
                                    no_speech_ms: 2_000,
                                    max_ms: 30_000,
                                    noise_db: Some(hearing.gate.noise_db()),
                                    ..TurnOpts::hands_free()
                                };
                                let t = Turn::begin(engine, self.stt, opts, Some(tx));
                                let s = t.sink();
                                for a in &lead {
                                    s.push(a);
                                }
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
                    hearing.gate.rearm();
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
                    } else if !text.is_empty() && r.said && r.heard != Some(Heard::Nothing) {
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
#[allow(clippy::too_many_arguments)]
async fn one(
    stage: &Stage,
    stt: &dyn Transcriber,
    args: &ListenArgs,
    early: bool,
    ui: Ui,
    hearing: &mut Hearing,
    speaker: &Speaker,
    speak: bool,
    lines: &mut mpsc::UnboundedReceiver<String>,
    lines_open: &mut bool,
) -> i32 {
    let runtime = &stage.runtime;
    let live = std::io::stdout().is_terminal();
    if !runtime.engine.is_running() {
        stage.overlay.send(OverlayCmd::Phase(Phase::Listening));
    }

    // From a microphone: nothing is sent anywhere until there is a voice.
    let mut lead = Vec::new();
    if hearing.live {
        let patience = hearing.patience_ms.map(|ms| now_ms() + ms);
        loop {
            let wait = async {
                match patience {
                    Some(at) => {
                        let left = at.saturating_sub(now_ms());
                        tokio::time::sleep(std::time::Duration::from_millis(left)).await
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                a = hearing.audio.recv() => match a {
                    Some(a) => {
                        if let Some(heard) = hearing.gate.push(a) {
                            lead = heard;
                            break;
                        }
                    }
                    None => return 1,
                },
                _ = wait => {
                    if !ui.json {
                        println!("{}", ui.dim("Heard nothing."));
                    }
                    return 1;
                }
                _ = tokio::signal::ctrl_c() => return 130,
            }
        }
    }

    let events = runtime.engine.subscribe();
    let (first_action, clock) = first_action_clock(runtime);
    let (tx, mut heard) = mpsc::unbounded_channel();
    let mut opts = if hearing.live {
        TurnOpts {
            // There is a voice already; if no words come of it, it was a noise.
            no_speech_ms: 2_000,
            noise_db: Some(hearing.gate.noise_db()),
            ..TurnOpts::hands_free()
        }
    } else {
        TurnOpts::default()
    };
    opts.speculate = early;
    let turn = Turn::begin(&runtime.engine, stt, opts, Some(tx));
    let sink = turn.sink();
    for a in &lead {
        sink.push(a);
    }

    // A recording handed over whole, at the speed it was spoken.
    let mut playing = None;
    if let (Some(path), false) = (&args.file, hearing.live) {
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

    let result = turn.result();
    tokio::pin!(result);
    let result = loop {
        tokio::select! {
            r = &mut result => break r,
            Some(a) = hearing.audio.recv() => sink.push(&a),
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
    hearing.gate.rearm();
    if let Some(playing) = playing {
        playing.abort();
    }
    clear_heard(ui, live);
    // The microphone stays open to hear the user talk over the task, unless they asked for
    // it not to.
    let open_ear = !args.no_interrupt && (hearing.live || args.then.is_some());

    if let Some(error) = &result.error {
        clock.abort();
        eprintln!("{} {error}", ui.bad());
        return 1;
    }
    let Some(handle) = result.session else {
        clock.abort();
        let once = args.file.is_some() || args.once;
        if result.ignored {
            // A thinking sound or a start that went nowhere: nothing to do, nothing to ask.
            if !ui.json {
                println!(
                    "{}",
                    ui.dim(&format!("Not a request: \"{}\"", result.text.trim()))
                );
            }
            return if once { 1 } else { 0 };
        }
        if result.ending == Ending::Empty || result.text.trim().is_empty() {
            // From a microphone this was a noise, and noises are not worth a line.
            if !ui.json && !(hearing.live && !once) {
                println!("{}", ui.dim("Heard nothing."));
            }
            if !hearing.live {
                stage.overlay.send(OverlayCmd::Hide);
            }
            return if once { 1 } else { 0 };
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
        while hearing.audio.try_recv().is_ok() {}
        let speaking = args.then.as_ref().map(|path| {
            speak_over(
                path.clone(),
                args.then_after_ms,
                first_action.clone(),
                hearing.tx.clone(),
            )
        });
        let ear = Ear {
            stage,
            stt,
            ui,
            live,
        };
        let outcome = ear
            .follow(events, handle, lines, lines_open, hearing, &mut cuts)
            .await;
        if let Some(speaking) = speaking {
            speaking.abort();
        }
        outcome
    } else {
        // Nothing heard while the task runs is used, now or afterwards.
        hearing.closed.store(true, Ordering::Relaxed);
        let outcome = crate::run::follow(runtime, events, handle, lines, lines_open, ui).await;
        while hearing.audio.try_recv().is_ok() {}
        hearing.gate.rearm();
        hearing.closed.store(false, Ordering::Relaxed);
        outcome
    };
    clock.abort();
    // A task that ended without a word of its own still gets one, so the user need not look.
    if speak && !speaker.audible() {
        match outcome.status {
            Status::Failed | Status::OutOfTurns => speaker.say("That did not work."),
            _ => {}
        }
    }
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
