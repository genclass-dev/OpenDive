// One spoken request, from the first sound to the session that carries it out.
//
// Audio goes in as it is captured. The recogniser's text, the speaker's pauses and the end of
// the request drive `spec::Speculator`, which starts the engine early in a held session and
// releases it when the final text confirms the words (see lib.rs).
//
// A turn that begins while a session is already running is an interruption: the session is
// paused the moment the speaker is heard (or the talk key goes down), and the final words go
// to `Engine::heard`, which stops it, answers its question or changes its direction.
//
// Invariants: the engine acts only on the recogniser's final text; a turn that is cancelled,
// fails or hears nothing leaves no session running that it started, and never leaves a
// session paused that it paused.

use std::sync::Arc;
use std::time::Duration;

use opendive_core::clock::now_ms;
use opendive_core::engine::{Engine, Heard, Hold, Outcome};
use opendive_core::spoken;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::spec::{Ending, Launcher, Speculator};
use crate::stt::{SttEvent, Transcriber, Utterance};
use crate::vad::Vad;

#[derive(Clone, Debug)]
pub struct TurnOpts {
    /// Start the model on the words heard so far as soon as the speaker pauses.
    pub speculate: bool,
    /// Silence that counts as a pause, in milliseconds.
    pub pause_ms: u32,
    /// Hands-free: this much silence after speech ends the request. `None`: the caller ends
    /// it with `Turn::end` (a key was released).
    pub end_silence_ms: Option<u32>,
    /// Hands-free: the silence asked for instead when the words so far do not look finished
    /// (they trail off on a comma, or end on a word that needs another). People stop to
    /// think in the middle of a request; ending there cuts it in two.
    pub unfinished_silence_ms: u32,
    /// Hands-free: give up when nothing is said for this long.
    pub no_speech_ms: u32,
    /// The longest request.
    pub max_ms: u32,
    /// Early starts allowed on pauses before the speaker has finished. Each one that is
    /// thrown away is a model request paid for.
    pub mid_starts: u32,
    /// How long the words must stay as they are, once the speaker has stopped, before the
    /// model is asked early; words that end a sentence do not wait. See
    /// [`crate::spec::SETTLE_MS`] for why this is not zero.
    pub settle_ms: u32,
    /// Read the screen and open the connections the moment listening starts, so that work is
    /// done by the time there are words. Costs no model request.
    pub prepare: bool,
    /// How loud the room is, when the caller has been listening to it already (see
    /// `Vad::knowing`).
    pub noise_db: Option<f32>,
}

impl Default for TurnOpts {
    fn default() -> Self {
        Self {
            speculate: true,
            pause_ms: 150,
            end_silence_ms: None,
            unfinished_silence_ms: 1_600,
            no_speech_ms: 6000,
            max_ms: 60_000,
            mid_starts: crate::spec::MID_REQUEST_STARTS,
            settle_ms: crate::spec::SETTLE_MS as u32,
            prepare: true,
            noise_db: None,
        }
    }
}

impl TurnOpts {
    /// No key to release: the request ends after a longer silence.
    pub fn hands_free() -> Self {
        Self {
            end_silence_ms: Some(600),
            ..Self::default()
        }
    }
}

/// What a turn reports while it runs, for a user interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceEvent {
    /// Speech was heard for the first time.
    Speech,
    /// Everything recognised so far.
    Partial(String),
    /// The model was started early on these words.
    Early(String),
    /// The request is final.
    Final {
        text: String,
        ending: Ending,
    },
    Error(String),
}

/// When things happened, on the clock of `opendive_core::clock::now_ms`. Zero: did not happen.
#[derive(Clone, Copy, Debug, Default)]
pub struct TurnTiming {
    pub began_ms: u64,
    /// When the last speech reached the turn.
    pub speech_end_ms: u64,
    /// When the pause after it was noticed.
    pub pause_ms: u64,
    pub first_early_ms: u64,
    pub last_early_ms: u64,
    pub early_starts: u32,
    /// When the request was ended (key released, or enough silence).
    pub end_ms: u64,
    pub final_ms: u64,
    /// The words were confirmed by the second recogniser before the first one's final text.
    pub checked: bool,
    /// When the session was allowed to act (released, or started normally).
    pub go_ms: u64,
}

pub struct TurnResult {
    pub text: String,
    pub ending: Ending,
    pub error: Option<String>,
    pub cancelled: bool,
    /// The session carrying the request out, when one was started.
    pub session: Option<JoinHandle<Outcome>>,
    /// The words were handed to a session that was already running.
    pub said: bool,
    /// What the session that was already running made of them.
    pub heard: Option<Heard>,
    /// The words asked for nothing (a thinking sound, a false start): no session was started.
    pub ignored: bool,
    pub timing: TurnTiming,
}

/// How much voice it takes for a running task to make way when no recognised word has done
/// it first: four tenths of a second.
const INTERRUPT_AFTER_SAMPLES: usize = (crate::SAMPLE_RATE * 4 / 10) as usize;

/// The time now, never zero (zero means "did not happen" in `TurnTiming`).
fn stamp() -> u64 {
    now_ms().max(1)
}

enum Msg {
    Audio(Vec<i16>),
    End,
    Cancel,
}

/// A handle on a turn in progress, usable from any thread: captured audio goes in, and the
/// turn can be ended or forgotten.
#[derive(Clone)]
pub struct AudioSink(mpsc::UnboundedSender<Msg>);

impl AudioSink {
    /// Mono 16-bit samples at `SAMPLE_RATE`, any length.
    pub fn push(&self, samples: &[i16]) {
        if !samples.is_empty() {
            let _ = self.0.send(Msg::Audio(samples.to_vec()));
        }
    }

    /// The speaker is done (the key was released).
    pub fn end(&self) {
        let _ = self.0.send(Msg::End);
    }

    /// Forget the request.
    pub fn cancel(&self) {
        let _ = self.0.send(Msg::Cancel);
    }
}

pub struct Turn {
    tx: mpsc::UnboundedSender<Msg>,
    done: JoinHandle<TurnResult>,
}

impl Turn {
    /// Start listening. Must be called inside a tokio runtime. If a session is already
    /// running, the words go to it as a message instead of starting a new one.
    pub fn begin(
        engine: &Engine,
        stt: &dyn Transcriber,
        opts: TurnOpts,
        events: Option<mpsc::UnboundedSender<VoiceEvent>>,
    ) -> Turn {
        engine.warm();
        let (stt_tx, stt_rx) = mpsc::unbounded_channel();
        let utt = stt.begin(stt_tx);
        let (tx, rx) = mpsc::unbounded_channel();
        let follow_up = engine.is_running();
        // A talk key that goes down while it works means "listen to me": it stops acting now.
        // Without a key there is nothing to go by until a voice is heard.
        let pause_now = follow_up && opts.end_silence_ms.is_none();
        if pause_now {
            engine.pause();
        }
        let launcher = EngineLauncher {
            follow_up,
            engine: engine.clone(),
            held: (opts.prepare && !follow_up).then(|| engine.prepare()),
            session: None,
            said: false,
            heard: None,
            paused: pause_now,
            skipped: false,
            ignored: false,
            events: events.clone(),
            timing: TurnTiming {
                began_ms: stamp(),
                ..TurnTiming::default()
            },
        };
        let done = tokio::spawn(run(launcher, utt, stt_rx, rx, opts, events));
        Turn { tx, done }
    }

    pub fn sink(&self) -> AudioSink {
        AudioSink(self.tx.clone())
    }

    pub fn push(&self, samples: &[i16]) {
        if !samples.is_empty() {
            let _ = self.tx.send(Msg::Audio(samples.to_vec()));
        }
    }

    /// The speaker is done (the key was released).
    pub fn end(&self) {
        let _ = self.tx.send(Msg::End);
    }

    /// Forget the request.
    pub fn cancel(&self) {
        let _ = self.tx.send(Msg::Cancel);
    }

    /// Wait for the request to be final and its session started.
    pub async fn result(self) -> TurnResult {
        let Turn { tx, done } = self;
        let result = done.await;
        drop(tx);
        result.unwrap_or_else(|e| TurnResult {
            text: String::new(),
            ending: Ending::Empty,
            error: Some(format!("the voice turn failed: {e}")),
            cancelled: false,
            session: None,
            said: false,
            heard: None,
            ignored: false,
            timing: TurnTiming::default(),
        })
    }
}

struct EngineLauncher {
    engine: Engine,
    /// A session was already running when the turn began.
    follow_up: bool,
    held: Option<(JoinHandle<Outcome>, Hold)>,
    session: Option<JoinHandle<Outcome>>,
    said: bool,
    heard: Option<Heard>,
    /// This turn paused the session that was running, and has not let it go on yet.
    paused: bool,
    /// The last early start was asked for words that are no request, and was not made.
    skipped: bool,
    ignored: bool,
    events: Option<mpsc::UnboundedSender<VoiceEvent>>,
    timing: TurnTiming,
}

impl EngineLauncher {
    /// The speaker was heard while a session works: it stops acting until the words are known.
    fn interrupt(&mut self) {
        if self.follow_up && !self.paused {
            self.engine.pause();
            self.paused = true;
        }
    }

    /// Let a session this turn paused carry on.
    fn let_go(&mut self) {
        if std::mem::take(&mut self.paused) {
            self.engine.resume();
        }
    }

    /// The words asked for nothing: whatever was prepared for them ends unseen.
    fn ignore(&mut self) {
        if let Some((_, hold)) = self.held.take() {
            hold.cancel();
        }
        self.ignored = true;
    }
}

impl Launcher for EngineLauncher {
    fn launch(&mut self, text: &str) {
        if self.follow_up {
            return;
        }
        // "Okay, just" is not worth a model request.
        self.skipped = spoken::not_a_request(text);
        if self.skipped {
            return;
        }
        match &self.held {
            // The session keeps what it read of the screen and asks again with these words.
            Some((_, hold)) => {
                hold.task(text);
            }
            None => self.held = Some(self.engine.start_held(text)),
        }
        let now = stamp();
        if self.timing.first_early_ms == 0 {
            self.timing.first_early_ms = now;
        }
        self.timing.last_early_ms = now;
        self.timing.early_starts += 1;
        if let Some(ev) = &self.events {
            let _ = ev.send(VoiceEvent::Early(text.to_string()));
        }
    }

    fn release(&mut self) {
        if self.skipped {
            self.ignore();
            return;
        }
        if let Some((handle, hold)) = self.held.take() {
            hold.release();
            self.session = Some(handle);
            self.timing.go_ms = stamp();
        }
    }

    fn cancel(&mut self) {
        if let Some((_, hold)) = &self.held {
            hold.park();
        }
    }

    fn start(&mut self, text: &str) {
        if self.follow_up && self.engine.is_running() {
            // Stops it, answers its question or changes its direction, and lifts the pause.
            self.heard = Some(self.engine.heard(text));
            self.paused = false;
            self.said = true;
        } else if spoken::not_a_request(text) {
            self.ignore();
            return;
        } else if let Some((handle, hold)) = self.held.take() {
            // The prepared session has the screen already: give it the words and let it go.
            hold.task(text);
            hold.release();
            self.session = Some(handle);
        } else {
            self.session = Some(self.engine.start(text));
        }
        self.timing.go_ms = stamp();
    }
}

async fn run(
    mut l: EngineLauncher,
    mut utt: Box<dyn Utterance>,
    mut stt: mpsc::UnboundedReceiver<SttEvent>,
    mut rx: mpsc::UnboundedReceiver<Msg>,
    opts: TurnOpts,
    events: Option<mpsc::UnboundedSender<VoiceEvent>>,
) -> TurnResult {
    let say = |ev: VoiceEvent| {
        if let Some(tx) = &events {
            let _ = tx.send(ev);
        }
    };
    let mut vad = opts.noise_db.map(Vad::knowing).unwrap_or_default();
    let mut spec = Speculator::new(opts.speculate && !l.follow_up)
        .with_mid_starts(opts.mid_starts)
        .with_settle(opts.settle_ms as u64);
    let mut heard = false;
    let mut paused = false;
    let mut ended = false;
    // Sound that counted as a voice so far, and the latest words of the recogniser.
    let mut voiced_samples = 0usize;
    let mut words = String::new();
    let limit = tokio::time::sleep(Duration::from_millis(opts.max_ms as u64));
    tokio::pin!(limit);

    let (text, ending, error, cancelled) = loop {
        let mut end_now = false;
        // An early start that is waiting for the words to stay as they are.
        let due = spec.due();
        let settle = async {
            match due {
                Some(at) => {
                    tokio::time::sleep(Duration::from_millis(at.saturating_sub(stamp()))).await
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = settle => spec.on_tick(stamp().max(due.unwrap_or(0)), &mut l),
            msg = rx.recv(), if !ended => match msg {
                Some(Msg::Audio(samples)) => {
                    utt.push(&samples);
                    let voiced = vad.push(&samples);
                    if voiced {
                        if !heard {
                            heard = true;
                            say(VoiceEvent::Speech);
                        }
                        // A click, a cough or a door is over sooner than this: a task that
                        // is running makes way only for a voice that keeps going (or for
                        // the first recognised word, below).
                        voiced_samples += samples.len();
                        if voiced_samples >= INTERRUPT_AFTER_SAMPLES {
                            l.interrupt();
                        }
                        if paused {
                            paused = false;
                            spec.on_speech(&mut l);
                        }
                        let behind = vad.position_ms().saturating_sub(vad.speech_end_ms());
                        l.timing.speech_end_ms = stamp().saturating_sub(behind).max(1);
                    } else if heard && !paused && vad.silence_ms() >= opts.pause_ms {
                        paused = true;
                        l.timing.pause_ms = stamp();
                        utt.pause();
                        spec.on_pause(stamp(), &mut l);
                    }
                    if let Some(end) = opts.end_silence_ms {
                        let end = if spoken::looks_unfinished(&words) {
                            end.max(opts.unfinished_silence_ms)
                        } else {
                            end
                        };
                        let quiet = heard && vad.silence_ms() >= end;
                        let nothing = !heard && vad.position_ms() >= opts.no_speech_ms as u64;
                        end_now = quiet || nothing;
                    }
                }
                Some(Msg::End) => end_now = true,
                Some(Msg::Cancel) | None => {
                    utt.cancel();
                    spec.abandon(&mut l);
                    break (String::new(), Ending::Empty, None, true);
                }
            },
            ev = stt.recv() => match ev {
                Some(SttEvent::Partial(text)) => {
                    if !spoken::only_sounds(&text) {
                        l.interrupt();
                    }
                    words.clone_from(&text);
                    spec.on_partial(&text, stamp(), &mut l);
                    say(VoiceEvent::Partial(text));
                }
                Some(SttEvent::Check(text)) => {
                    // The words are the ones work was started on; the text shown is the
                    // second recogniser's, which heard the whole request.
                    if spec.on_check(&text, &mut l) {
                        l.timing.final_ms = stamp();
                        l.timing.checked = true;
                        let text = text.trim().to_string();
                        say(VoiceEvent::Final { text: text.clone(), ending: Ending::Hit });
                        break (text, Ending::Hit, None, false);
                    }
                }
                Some(SttEvent::Final(text)) => {
                    l.timing.final_ms = stamp();
                    let ending = spec.on_final(&text, stamp(), &mut l);
                    let text = text.trim().to_string();
                    say(VoiceEvent::Final { text: text.clone(), ending });
                    break (text, ending, None, false);
                }
                Some(SttEvent::Error(e)) => {
                    spec.abandon(&mut l);
                    say(VoiceEvent::Error(e.clone()));
                    break (String::new(), Ending::Empty, Some(e), false);
                }
                None => {
                    spec.abandon(&mut l);
                    let e = "the recogniser stopped".to_string();
                    say(VoiceEvent::Error(e.clone()));
                    break (String::new(), Ending::Empty, Some(e), false);
                }
            },
            _ = &mut limit, if !ended => end_now = true,
        }
        if end_now && !ended {
            ended = true;
            l.timing.end_ms = stamp();
            paused = true;
            spec.on_end(stamp(), &mut l);
            utt.finish();
        }
    };
    // A session that was prepared but never let go ends here, unseen.
    if let Some((_, hold)) = l.held.take() {
        hold.cancel();
    }
    // Nothing came of it (a cough, a cancelled key press, an error): the session carries on.
    l.let_go();
    TurnResult {
        text,
        ending,
        error,
        cancelled,
        session: l.session.take(),
        said: l.said,
        heard: l.heard,
        ignored: l.ignored,
        timing: l.timing,
    }
}

/// A recogniser shared between turns.
pub type SharedTranscriber = Arc<dyn Transcriber>;
