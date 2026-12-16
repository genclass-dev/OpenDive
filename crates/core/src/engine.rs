// The session loop: observe the screen, ask the model, run each action the moment its line
// arrives, wait for the screen to settle, repeat.
// Invariants: every action passes the safety gate before it runs; real user input always wins
// (the agent pauses and re-plans); two presses of Escape, `stop()`, or the overlay's stop button
// end the session at once; the model never sees anything but text and optional screenshots.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::{broadcast, mpsc, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::action::{Action, ScrollDir, Target};
use crate::apps::AppBuilder;
use crate::clock::{now_ms, now_us};
use crate::encode::{Encoder, ObsKind};
use crate::error::{Error, Result};
use crate::habit::{self, plain_words, Habit, HabitStore};
use crate::model::{Message, ModelProvider, ModelRequest, ModelStats, Part};
use crate::overlay::{MarkShape, Overlay, OverlayCmd, Phase};
use crate::parse::{ActionParser, Line};
use crate::platform::{ElementAction, Guard, Platform};
use crate::prompt;
use crate::resolve::{self, Resolved};
use crate::safety::{self, GateConfig, Verdict};
use crate::sight;
use crate::spoken;
use crate::types::{
    Element, Flags, Input, Key, Mods, MouseButton, Point, Rect, Role, ScreenChange, ShotOpts,
    Snapshot, SnapshotOpts, UserEvent, UserEventKind,
};

/// When screenshots are sent along with the text listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub enum Vision {
    /// Text only. Works with every model and is the fastest.
    Off,
    /// A screenshot when the listing is too thin to work from, or when the model asks (`look`).
    Auto,
    /// A screenshot with every observation.
    Always,
}

/// How long to wait for the screen after an action.
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct SettleConfig {
    /// How long to wait for the screen to start reacting. If nothing changes in this time the
    /// action is taken to have had no visible effect.
    pub react_ms: u32,
    /// The screen counts as settled after this long without a change.
    pub quiet_ms: u32,
    /// Never wait longer than this.
    pub max_ms: u32,
    /// Fixed wait used when the backend cannot report screen changes.
    pub fallback_ms: u32,
}

impl Default for SettleConfig {
    fn default() -> Self {
        Self {
            react_ms: 140,
            quiet_ms: 40,
            max_ms: 1500,
            fallback_ms: 150,
        }
    }
}

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct EngineConfig {
    pub max_turns: u32,
    pub max_actions_per_turn: u32,
    pub max_tokens: u32,
    pub temperature: f32,
    pub snapshot: SnapshotOpts,
    pub settle: SettleConfig,
    /// How long a named target may take to appear before the action fails.
    pub appear_timeout_ms: u32,
    /// Countdown before a reviewed action proceeds by itself.
    pub review_seconds: u32,
    pub review: bool,
    pub vision: Vision,
    /// Time the agent's cursor takes to glide to a target before the click lands. 0 = the click
    /// does not wait for the cursor (fastest).
    pub cursor_ms: u32,
    /// After the user takes control, the agent resumes once they have been idle this long.
    pub user_idle_resume_ms: u32,
    /// Exchanges kept in the conversation before it is compacted.
    pub history_turns: usize,
    /// Press buttons through the accessibility API when the element offers it, instead of
    /// moving the pointer. Faster, but a few apps ignore it.
    pub direct_press: bool,
    /// The user's standing instructions, added to the end of the system prompt.
    pub instructions: String,
    /// Give up on a reply when the model sends nothing for this long.
    pub model_timeout_ms: u32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_turns: 60,
            max_actions_per_turn: 24,
            max_tokens: 500,
            temperature: 0.0,
            snapshot: SnapshotOpts::default(),
            settle: SettleConfig::default(),
            appear_timeout_ms: 2500,
            review_seconds: 3,
            review: true,
            vision: Vision::Auto,
            cursor_ms: 0,
            user_idle_resume_ms: 1200,
            history_turns: 10,
            direct_press: false,
            instructions: String::new(),
            model_timeout_ms: 60_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Who {
    User,
    Agent,
    /// OpenDive itself (pauses, blocks, errors).
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Status {
    Done,
    Stopped,
    Failed,
    OutOfTurns,
}

#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub status: Status,
    pub summary: String,
    pub turns: u32,
    pub actions: u32,
    pub total_ms: u64,
}

/// Where the time of one turn went. All times in milliseconds.
#[derive(Clone, Debug, Default, Serialize)]
pub struct TurnTiming {
    pub turn: u32,
    /// Reading the accessibility tree for this turn's observation.
    pub snapshot_ms: f32,
    /// Turning it into text.
    pub encode_ms: f32,
    pub observation: &'static str,
    pub observation_chars: u32,
    /// Request sent to first text back.
    pub first_text_ms: f32,
    /// Request sent to the first action starting to run.
    pub first_action_ms: f32,
    pub actions: u32,
    /// Running the actions, including waiting for the screen to settle.
    pub exec_ms: f32,
    pub turn_ms: f32,
    pub input_tokens: u32,
    pub cached_input_tokens: u32,
    pub output_tokens: u32,
}

#[derive(Clone, Debug, Serialize)]
pub enum EngineEvent {
    Phase(Phase),
    /// A line for the transcript.
    Say {
        who: Who,
        text: String,
    },
    /// A short note the model wrote for itself.
    Note(String),
    /// An action finished.
    Action {
        line: String,
        ok: bool,
        detail: String,
        ms: u32,
    },
    /// The user is being asked to approve something.
    Review {
        prompt: String,
        seconds: u32,
    },
    Turn(TurnTiming),
    Finished(Outcome),
}

enum Ctl {
    Text(String),
    Review(bool),
    Pause,
    Resume,
}

struct Control {
    cancel: CancellationToken,
    inbox: mpsc::UnboundedSender<Ctl>,
    /// Set for a session that may not act yet.
    hold: Option<Arc<HoldState>>,
}

/// The handle of a session that was started before the user's request was final, for example
/// while their speech is still being recognised. Such a session reads the screen at once and
/// asks the model as soon as it has words, but it runs no action, shows nothing and reports
/// nothing until `release` is called. Its first action then runs immediately if the model has
/// already sent it. The words can be changed (`task`) or withdrawn (`park`) any number of
/// times before that; the screen reading is kept and only refreshed if the screen changed.
/// Dropping the handle without releasing it stops the session, which then never showed or
/// did anything.
pub struct Hold {
    state: Arc<HoldState>,
    cancel: CancellationToken,
}

struct HoldState {
    released: AtomicBool,
    /// Words given since the session last looked. `Some(None)`: stop asking the model and
    /// wait for words.
    next: Mutex<Option<Option<String>>>,
    notify: Notify,
}

enum HoldEvent {
    Released,
    Changed,
}

impl HoldState {
    fn is_released(&self) -> bool {
        self.released.load(Ordering::Acquire)
    }

    fn changed(&self) -> bool {
        self.next.lock().is_some()
    }

    /// Wait until the words change or the session is released. A change comes first: a
    /// session released together with new words takes the words before it acts.
    async fn wait(&self) -> HoldEvent {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.changed() {
                return HoldEvent::Changed;
            }
            if self.is_released() {
                return HoldEvent::Released;
            }
            notified.await;
        }
    }

    async fn wait_changed(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.changed() {
                return;
            }
            notified.await;
        }
    }
}

impl Hold {
    /// Give the session its words, or new ones: it asks the model again with them. Returns
    /// false, and changes nothing, once the session has been released.
    pub fn task(&self, text: impl Into<String>) -> bool {
        self.set(Some(text.into()))
    }

    /// The words are no longer right and new ones are not known yet: stop asking the model,
    /// keep what was read of the screen, and wait.
    pub fn park(&self) -> bool {
        self.set(None)
    }

    fn set(&self, next: Option<String>) -> bool {
        if self.is_released() {
            return false;
        }
        *self.state.next.lock() = Some(next);
        self.state.notify.notify_waiters();
        true
    }

    /// The request is final and is the one this session has: let it act.
    pub fn release(&self) {
        self.state.released.store(true, Ordering::Release);
        self.state.notify.notify_waiters();
    }

    pub fn is_released(&self) -> bool {
        self.state.is_released()
    }

    /// The request turned out different: stop the session. It never showed or did anything.
    pub fn cancel(&self) {
        if !self.is_released() {
            self.cancel.cancel();
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// What became of a wait for a held session's release.
enum Gate {
    Go,
    Stop,
    /// It was given other words instead.
    Changed,
}

/// What a held session would have shown, kept until it is released.
enum Deferred {
    Event(EngineEvent),
    Phase(Phase),
}

/// After a release, input events this recent are still part of giving the request (the key
/// that ended the recording), not the user taking control.
const RELEASE_GRACE_MS: u64 = 120;

struct Inner {
    platform: Arc<dyn Platform>,
    model: Arc<dyn ModelProvider>,
    overlay: Arc<dyn Overlay>,
    cfg: EngineConfig,
    events: broadcast::Sender<EngineEvent>,
    control: Mutex<Option<Control>>,
    /// The last few requests and how they ended, so the next one can refer to them.
    recent: Mutex<VecDeque<Past>>,
    /// True while a session waits for a yes or no.
    reviewing: AtomicBool,
    /// The session is waiting for the user's answer to a question of its own.
    asking: AtomicBool,
    /// Where what worked before is kept, when this engine remembers.
    habits: Mutex<Option<Arc<dyn HabitStore>>>,
    /// Who writes mini apps, when this engine can have them written.
    apps: Mutex<Option<Arc<dyn AppBuilder>>>,
}

/// What is being learned from a request's first reply.
struct Learning {
    key: String,
    /// The screen the reply is written for; zero when it may depend on a picture.
    screen: u64,
    picture: bool,
    /// The screen itself, to tell later what was read off it.
    snap: Snapshot,
    lines: Vec<String>,
    steps: Vec<Action>,
    /// Still inside the first reply, with every line so far kept.
    open: bool,
}

/// What became of words spoken while a session was running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Nothing was said, or no session was running: it carries on.
    Nothing,
    /// "stop": the session was ended.
    Stopped,
    /// A yes to the question it was waiting on.
    Approved,
    /// A no to the question it was waiting on.
    Declined,
    /// A change of direction, or the answer to something it asked.
    Told,
}

/// Short things people say to make it stop. Longer sentences that merely contain "stop" are
/// directions for the model ("stop the timer").
const STOP_WORDS: &[&str] = &[
    "stop",
    "stop it",
    "stop that",
    "stop now",
    "stop stop",
    "please stop",
    "ok stop",
    "okay stop",
    "wait stop",
    "no stop",
    "stop please",
    "cancel",
    "cancel that",
    "cancel it",
    "never mind",
    "nevermind",
    "abort",
    "thats enough",
    "enough",
    "quit",
];
const YES_WORDS: &[&str] = &[
    "yes",
    "yeah",
    "yep",
    "yup",
    "ok",
    "okay",
    "sure",
    "go",
    "go ahead",
    "do it",
    "yes please",
    "yes do it",
    "yes go ahead",
    "confirm",
    "approve",
    "continue",
    "thats fine",
    "sounds good",
];
const NO_WORDS: &[&str] = &[
    "no",
    "nope",
    "nah",
    "dont",
    "do not",
    "no thanks",
    "no dont",
    "wait",
    "hold on",
];

/// A request that was carried out a moment ago.
struct Past {
    task: String,
    result: String,
    at_ms: u64,
}

/// How many earlier requests the model is told about, and for how long.
const RECENT_KEPT: usize = 3;
const RECENT_FOR_MS: u64 = 15 * 60 * 1000;

/// The longer side, in pixels, of the small picture sent with a task's first observation.
/// Measured with gpt-6.1-terra: a picture of this size adds almost nothing to the time to the
/// first text, a full-size one adds about a third of a second.
const GLANCE_SIDE: u32 = 768;
const GLANCE_QUALITY: u8 = 60;

/// Runs sessions. Cheap to clone; all clones drive the same session.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    pub fn new(
        platform: Arc<dyn Platform>,
        model: Arc<dyn ModelProvider>,
        overlay: Arc<dyn Overlay>,
        cfg: EngineConfig,
    ) -> Self {
        let (events, _) = broadcast::channel(512);
        Self {
            inner: Arc::new(Inner {
                platform,
                model,
                overlay,
                cfg,
                events,
                control: Mutex::new(None),
                recent: Mutex::new(VecDeque::new()),
                reviewing: AtomicBool::new(false),
                asking: AtomicBool::new(false),
                habits: Mutex::new(None),
                apps: Mutex::new(None),
            }),
        }
    }

    /// Everything the session does, as it happens.
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.inner.events.subscribe()
    }

    /// Start a session for `task`, stopping any session already running. Must be called from
    /// inside a tokio runtime.
    pub fn start(&self, task: impl Into<String>) -> JoinHandle<Outcome> {
        self.spawn(Some(task.into()), None).0
    }

    /// Start a session for a request that is not final yet (see `Hold`), stopping any session
    /// already running. The work that does not touch the computer starts now: reading the
    /// screen and asking the model. Call `release` on the handle once the request is confirmed
    /// to be the words the session has, or `cancel` (or drop it) when there is no request.
    pub fn start_held(&self, task: impl Into<String>) -> (JoinHandle<Outcome>, Hold) {
        self.held(Some(task.into()))
    }

    /// As `start_held`, before any words are known: the session reads the screen and waits
    /// for `Hold::task`. Worth calling the moment the user starts giving a request.
    pub fn prepare(&self) -> (JoinHandle<Outcome>, Hold) {
        self.held(None)
    }

    fn held(&self, task: Option<String>) -> (JoinHandle<Outcome>, Hold) {
        let state = Arc::new(HoldState {
            released: AtomicBool::new(false),
            next: Mutex::new(None),
            notify: Notify::new(),
        });
        let (handle, cancel) = self.spawn(task, Some(state.clone()));
        (handle, Hold { state, cancel })
    }

    fn spawn(
        &self,
        task: Option<String>,
        hold: Option<Arc<HoldState>>,
    ) -> (JoinHandle<Outcome>, CancellationToken) {
        let cancel = CancellationToken::new();
        let (tx, rx) = mpsc::unbounded_channel();
        if let Some(old) = self.inner.control.lock().replace(Control {
            cancel: cancel.clone(),
            inbox: tx,
            hold: hold.clone(),
        }) {
            old.cancel.cancel();
        }
        let mut session = Session::new(self.inner.clone(), cancel.clone(), rx);
        session.hold = hold;
        (tokio::spawn(session.run(task)), cancel)
    }

    /// Tell the running session something: a change of direction, or the answer to its question.
    pub fn say(&self, text: impl Into<String>) {
        self.send(Ctl::Text(text.into()));
    }

    /// Remember how requests were carried out and start the same request from memory next
    /// time (see `habit`). Off until this is called.
    pub fn remember_in(&self, store: Arc<dyn HabitStore>) {
        *self.inner.habits.lock() = Some(store);
    }

    /// Let sessions have mini apps written (the `app` action). Without this the action fails
    /// and the model is told so.
    pub fn build_apps_with(&self, builder: Arc<dyn AppBuilder>) {
        *self.inner.apps.lock() = Some(builder);
    }

    /// Words the user spoke while a session is running. A short "stop" ends it; a yes or a no
    /// answers the question it is waiting on; anything else is a change of direction (and
    /// declines an open question). A pause is lifted either way, so `pause()` when the user
    /// starts speaking and this when the words are known is all a microphone has to do.
    pub fn heard(&self, text: &str) -> Heard {
        let words = plain_words(text);
        if words.is_empty() || !self.is_running() {
            self.resume();
            return Heard::Nothing;
        }
        if STOP_WORDS.contains(&words.as_str()) {
            self.stop();
            return Heard::Stopped;
        }
        // A thinking sound is never an answer; a false start ("okay, just") or what noise is
        // transcribed as ("thank you") is one only when a question is waiting for a yes.
        let reviewing = self.inner.reviewing.load(Ordering::SeqCst);
        let asking = self.inner.asking.load(Ordering::SeqCst);
        if spoken::only_sounds(text) || (!reviewing && !asking && spoken::not_a_request(text)) {
            self.resume();
            return Heard::Nothing;
        }
        if reviewing {
            if YES_WORDS.contains(&words.as_str()) {
                // Resume before the yes: an approved action that finds the session paused
                // is dropped.
                self.resume();
                self.review(true);
                return Heard::Approved;
            }
            self.review(false);
            if NO_WORDS.contains(&words.as_str()) {
                self.resume();
                return Heard::Declined;
            }
        }
        // The words before the resume, so the session wakes up already knowing them.
        self.say(text.trim());
        self.resume();
        Heard::Told
    }

    /// Answer a review prompt.
    pub fn review(&self, approve: bool) {
        self.send(Ctl::Review(approve));
    }

    pub fn pause(&self) {
        self.send(Ctl::Pause);
    }

    pub fn resume(&self) {
        self.send(Ctl::Resume);
    }

    /// Stop the session now.
    pub fn stop(&self) {
        if let Some(c) = self.inner.control.lock().as_ref() {
            c.cancel.cancel();
        }
    }

    /// Open the connection to the model now, so the next session's first request does not
    /// wait for it. Worth calling the moment the user starts giving a request. Must be called
    /// inside a tokio runtime.
    pub fn warm(&self) {
        let model = self.inner.model.clone();
        tokio::spawn(async move { model.warm().await });
    }

    /// True while a session is carrying out a request. A session that is still held (see
    /// `Hold`) is not: it has shown and done nothing.
    pub fn is_running(&self) -> bool {
        self.inner.control.lock().as_ref().is_some_and(|c| {
            !c.cancel.is_cancelled()
                && !c.inbox.is_closed()
                && c.hold.as_ref().is_none_or(|h| h.is_released())
        })
    }

    fn send(&self, ctl: Ctl) {
        if let Some(c) = self.inner.control.lock().as_ref() {
            let _ = c.inbox.send(ctl);
        }
    }
}

/// When the screen last changed, written by the backend's watch thread.
struct ChangeClock {
    last_ms: AtomicU64,
    notify: Notify,
}

/// When the user last did something that counts as taking control.
struct UserClock {
    last_ms: AtomicU64,
    /// Events before this time are not the user taking control (see `RELEASE_GRACE_MS`).
    ignore_before_ms: AtomicU64,
    last_escape_ms: AtomicU64,
    /// (start of the current burst, moves in it): one stray mouse nudge is not a takeover.
    moves: Mutex<(u64, u32)>,
}

const ESCAPE_WINDOW_MS: u64 = 500;
/// A named target that is missing is given up on once the screen has been still this long.
const APPEAR_STILL_MS: u64 = 280;
/// A yes sooner than this after a review prompt opened is taken as a stale answer.
const REVIEW_MIN_READ_MS: u64 = 350;
const MOVE_BURST_MS: u64 = 160;
const MOVE_BURST_COUNT: u32 = 4;

/// What running one action led to.
enum Stop {
    /// Keep going with the next line.
    No,
    /// Stop this reply and show the model the new state.
    Cut,
    /// As `Cut`, and this step was never run: the user spoke or took control first.
    Yielded,
    Done(String),
    Stopped,
}

struct Exec {
    ok: bool,
    detail: String,
    stop: Stop,
}

impl Exec {
    fn ok() -> Self {
        Self {
            ok: true,
            detail: String::new(),
            stop: Stop::No,
        }
    }
    fn fail(detail: impl Into<String>) -> Self {
        Self {
            ok: false,
            detail: detail.into(),
            stop: Stop::Cut,
        }
    }
}

enum End {
    Continue,
    Done(String),
    Stopped,
    Failed(String),
    /// A held session was given other words: this reply is of no use.
    Retask,
}

struct TurnState {
    consumed: String,
    results: Vec<String>,
    actions: u32,
    end: End,
    first_text_us: Option<u64>,
    first_action_us: Option<u64>,
    exec_ms: u64,
}

struct ShotMap {
    region: Rect,
    width: u32,
    height: u32,
}

struct Session {
    inner: Arc<Inner>,
    cancel: CancellationToken,
    inbox: mpsc::UnboundedReceiver<Ctl>,
    inbox_open: bool,
    enc: Encoder,
    snap: Snapshot,
    snap_at_ms: u64,
    stale: bool,
    change: Arc<ChangeClock>,
    user: Arc<UserClock>,
    has_screen_watch: bool,
    guards: Vec<Guard>,
    shot: Option<ShotMap>,
    want_image: bool,
    /// The next observation is the first of a request: it gets a glance at the screen.
    first_look: bool,
    /// The app and window that the last picture showed.
    pictured: Option<(String, String)>,
    /// The request being carried out, for the record of recent requests.
    task_text: String,
    /// What this request's first reply is teaching, when it is being learned from.
    learning: Option<Learning>,
    /// The habit this request was started from, to drop it if that goes wrong.
    from_habit: Option<Habit>,
    /// A step run from memory failed.
    habit_failed: bool,
    /// The user spoke, paused or took control during this request.
    stepped_in: bool,
    pending_user: Vec<String>,
    paused: bool,
    actions_total: u32,
    log: Vec<String>,
    last_snapshot_ms: f32,
    /// When input was last sent to the computer.
    last_input_ms: AtomicU64,
    /// Set while the session waits for its request to be confirmed (see `Hold`).
    hold: Option<Arc<HoldState>>,
    deferred: Mutex<Vec<Deferred>>,
    /// When a held session was released; its time is counted from there.
    released_ms: u64,
}

impl Session {
    fn new(
        inner: Arc<Inner>,
        cancel: CancellationToken,
        inbox: mpsc::UnboundedReceiver<Ctl>,
    ) -> Self {
        let os = inner.platform.os();
        Self {
            inner,
            cancel,
            inbox,
            inbox_open: true,
            enc: Encoder::new(os),
            snap: Snapshot::default(),
            snap_at_ms: 0,
            stale: true,
            change: Arc::new(ChangeClock {
                last_ms: AtomicU64::new(0),
                notify: Notify::new(),
            }),
            user: Arc::new(UserClock {
                last_ms: AtomicU64::new(0),
                ignore_before_ms: AtomicU64::new(0),
                last_escape_ms: AtomicU64::new(0),
                moves: Mutex::new((0, 0)),
            }),
            has_screen_watch: false,
            guards: Vec::new(),
            shot: None,
            want_image: false,
            first_look: false,
            pictured: None,
            task_text: String::new(),
            learning: None,
            from_habit: None,
            habit_failed: false,
            stepped_in: false,
            pending_user: Vec::new(),
            paused: false,
            actions_total: 0,
            log: Vec::new(),
            last_snapshot_ms: 0.0,
            last_input_ms: AtomicU64::new(0),
            hold: None,
            deferred: Mutex::new(Vec::new()),
            released_ms: 0,
        }
    }

    /// True while the session may not show or do anything yet.
    fn held(&self) -> bool {
        self.hold.as_ref().is_some_and(|h| !h.is_released())
    }

    fn emit(&self, ev: EngineEvent) {
        if self.hold.is_some() {
            self.deferred.lock().push(Deferred::Event(ev));
            return;
        }
        let _ = self.inner.events.send(ev);
    }

    fn phase(&self, p: Phase) {
        if self.hold.is_some() {
            self.deferred.lock().push(Deferred::Phase(p));
            return;
        }
        self.inner.overlay.send(OverlayCmd::Phase(p.clone()));
        self.emit(EngineEvent::Phase(p));
    }

    /// Wait until a held session is released, then show what it kept back. A session that is
    /// not held goes at once.
    async fn wait_release(&mut self) -> Gate {
        let Some(hold) = self.hold.clone() else {
            return Gate::Go;
        };
        let ev = tokio::select! {
            _ = self.cancel.cancelled() => return Gate::Stop,
            ev = hold.wait() => ev,
        };
        if matches!(ev, HoldEvent::Changed) {
            return Gate::Changed;
        }
        self.hold = None;
        // What the user did while giving the request was not them taking control.
        let now = now_ms();
        self.released_ms = now;
        self.user
            .ignore_before_ms
            .store(now + RELEASE_GRACE_MS, Ordering::Relaxed);
        self.user.last_ms.store(0, Ordering::Relaxed);
        *self.user.moves.lock() = (0, 0);
        self.flush_deferred();
        Gate::Go
    }

    fn flush_deferred(&self) {
        let kept = std::mem::take(&mut *self.deferred.lock());
        for d in kept {
            match d {
                Deferred::Event(ev) => self.emit(ev),
                Deferred::Phase(p) => self.phase(p),
            }
        }
    }

    /// Show the request a session is (now) working on.
    fn announce(&self, task: &str) {
        if self.hold.is_some() {
            // Whatever was kept for other words is not shown; notes for the user are.
            self.deferred.lock().retain(|d| {
                matches!(
                    d,
                    Deferred::Event(EngineEvent::Say {
                        who: Who::System,
                        ..
                    })
                )
            });
        }
        self.phase(Phase::Thinking);
        self.emit(EngineEvent::Say {
            who: Who::User,
            text: task.to_string(),
        });
    }

    fn system(&self, text: impl Into<String>) {
        self.emit(EngineEvent::Say {
            who: Who::System,
            text: text.into(),
        });
    }

    fn start_watches(&mut self) {
        let change = self.change.clone();
        let sink: Arc<dyn Fn(ScreenChange) + Send + Sync> = Arc::new(move |c: ScreenChange| {
            change.last_ms.fetch_max(c.ts_ms.max(1), Ordering::Relaxed);
            change.notify.notify_waiters();
        });
        match self.inner.platform.watch_screen(sink) {
            Ok(g) => {
                self.guards.push(g);
                self.has_screen_watch = true;
            }
            Err(e) => self.system(format!(
                "screen change watch unavailable ({e}); using fixed waits"
            )),
        }

        let user = self.user.clone();
        let cancel = self.cancel.clone();
        let sink: Arc<dyn Fn(UserEvent) + Send + Sync> = Arc::new(move |ev: UserEvent| {
            let ts = ev.ts_ms.max(1);
            let counts = ts >= user.ignore_before_ms.load(Ordering::Relaxed);
            match ev.kind {
                UserEventKind::KeyDown { escape: true } => {
                    let prev = user.last_escape_ms.swap(ts, Ordering::Relaxed);
                    if prev != 0 && ts.saturating_sub(prev) <= ESCAPE_WINDOW_MS {
                        cancel.cancel();
                    }
                    if counts {
                        user.last_ms.store(ts, Ordering::Relaxed);
                    }
                }
                _ if !counts => {}
                UserEventKind::MouseMove => {
                    let mut m = user.moves.lock();
                    if ts.saturating_sub(m.0) > MOVE_BURST_MS {
                        *m = (ts, 1);
                    } else {
                        m.1 += 1;
                        if m.1 >= MOVE_BURST_COUNT {
                            user.last_ms.store(ts, Ordering::Relaxed);
                        }
                    }
                }
                _ => user.last_ms.store(ts, Ordering::Relaxed),
            }
        });
        match self.inner.platform.watch_user(sink) {
            Ok(g) => self.guards.push(g),
            Err(e) => self.system(format!(
                "cannot watch for your input ({e}); use the stop button to interrupt"
            )),
        }
    }

    async fn run(mut self, task: Option<String>) -> Outcome {
        let t0 = now_ms();
        let outcome = self.run_inner(task, t0).await;
        self.guards.clear();
        if self.held() && outcome.status != Status::Stopped {
            // It failed before it was allowed to act. That is worth showing only if the
            // request turns out to be real, so wait to be released.
            loop {
                match self.wait_release().await {
                    Gate::Go => break,
                    Gate::Stop => return outcome,
                    Gate::Changed => {
                        if let Some(h) = &self.hold {
                            h.next.lock().take();
                        }
                    }
                }
            }
        }
        if self.held() {
            // Never released: it showed nothing, so it has nothing to take down or report.
            return outcome;
        }
        if self.hold.take().is_some() {
            self.flush_deferred();
        }
        self.remember(&outcome);
        self.learn(&outcome);
        self.inner.overlay.send(OverlayCmd::ReviewClosed);
        self.inner.overlay.send(OverlayCmd::ClearMarks);
        self.phase(match outcome.status {
            Status::Done => Phase::Done,
            Status::Stopped => Phase::Stopped,
            _ => Phase::Failed,
        });
        self.emit(EngineEvent::Finished(outcome.clone()));
        outcome
    }

    /// What a finished request teaches: a habit to keep, or one to drop.
    fn learn(&mut self, outcome: &Outcome) {
        let learning = self.learning.take();
        let used = self.from_habit.take();
        let Some(store) = self.inner.habits.lock().clone() else {
            return;
        };
        let went_well = outcome.status == Status::Done && !self.stepped_in;
        if let Some(mut habit) = used {
            // It was started from memory. Keep the habit only if that went through.
            if went_well && !self.habit_failed {
                habit.uses += 1;
                store.save(habit);
            } else {
                store.forget(&habit.key);
            }
            return;
        }
        let Some(l) = learning else { return };
        if !went_well || l.lines.is_empty() {
            return;
        }
        let launch = habit::launch_len(&l.steps, &l.snap, l.picture);
        // Worth keeping only if some of it can ever run: all of it on its own screen, or its
        // start from anywhere.
        if l.screen == 0 && launch == 0 {
            return;
        }
        store.save(Habit {
            key: l.key,
            lines: l.lines,
            launch,
            screen: l.screen,
            uses: 0,
        });
    }

    /// True when the model's reply to this screen may depend on a picture of it.
    fn needs_eyes(&self) -> bool {
        let cfg = &self.inner.cfg;
        if cfg.vision == Vision::Off || !self.inner.model.supports_vision() {
            return false;
        }
        if cfg.vision == Vision::Always {
            return true;
        }
        let thin = self
            .snap
            .elements
            .iter()
            .filter(|e| e.role.interactive())
            .count()
            < 4;
        thin || (self.inner.platform.has_pixels() && sight::blind_region(&self.snap).is_some())
    }

    /// The lines to run from memory for this request on this screen, if it was done before.
    /// Otherwise sets up learning from the reply that is about to be asked for.
    fn recall(&mut self, task: &str) -> Option<Vec<String>> {
        self.learning = None;
        self.from_habit = None;
        self.habit_failed = false;
        self.stepped_in = false;
        let store = self.inner.habits.lock().clone()?;
        let key = habit::request_key(task)?;
        let picture = self.needs_eyes();
        let screen = if picture {
            0
        } else {
            habit::screen_print(&self.snap)
        };
        if let Some(h) = store.find(&key) {
            let lines = h.lines_for(screen).to_vec();
            if !lines.is_empty() {
                self.from_habit = Some(h);
                return Some(lines);
            }
        }
        self.learning = Some(Learning {
            key,
            screen,
            picture,
            snap: self.snap.clone(),
            lines: Vec::new(),
            steps: Vec::new(),
            open: true,
        });
        None
    }

    /// Run lines from memory as if they were the model's reply.
    async fn replay(&mut self, lines: &[String], cfg: &EngineConfig) -> TurnState {
        let mut st = TurnState {
            consumed: String::new(),
            results: Vec::new(),
            actions: 0,
            end: End::Continue,
            first_text_us: Some(0),
            first_action_us: None,
            exec_ms: 0,
        };
        self.emit(EngineEvent::Note(format!(
            "done before: starting from memory ({} step{})",
            lines.len(),
            if lines.len() == 1 { "" } else { "s" }
        )));
        let t_req = now_us();
        let mut text = lines.join("\n");
        text.push('\n');
        let parsed = ActionParser::new().push(&text);
        self.run_lines(parsed, &mut st, t_req, cfg).await;
        if st.results.iter().any(|r| r.starts_with("fail ")) {
            self.habit_failed = true;
        }
        st
    }

    /// Keep this request and its result for the next one to refer to.
    fn remember(&self, outcome: &Outcome) {
        let task = self.task_text.trim();
        if task.is_empty() {
            return;
        }
        let how = match outcome.status {
            Status::Done => "done",
            Status::Stopped => "stopped by the user",
            _ => "failed",
        };
        let mut recent = self.inner.recent.lock();
        recent.push_back(Past {
            task: task.to_string(),
            result: format!("{how}: {}", outcome.summary),
            at_ms: now_ms(),
        });
        while recent.len() > RECENT_KEPT {
            recent.pop_front();
        }
    }

    /// The `@before` lines for a new request.
    fn before_lines(&self) -> String {
        let now = now_ms();
        let recent = self.inner.recent.lock();
        let mut out = String::new();
        for p in recent
            .iter()
            .filter(|p| now.saturating_sub(p.at_ms) <= RECENT_FOR_MS)
        {
            out.push_str(&prompt::before_line(&p.task, &p.result));
        }
        out
    }

    async fn run_inner(&mut self, task: Option<String>, t0: u64) -> Outcome {
        let cfg = self.inner.cfg.clone();
        let mut system = prompt::system_prompt(self.inner.platform.os());
        let standing = cfg.instructions.trim();
        if !standing.is_empty() {
            system.push_str("\n\nThe user's standing instructions:\n");
            system.push_str(standing);
            system.push('\n');
        }
        let mut have_task = task.is_some();
        let mut task = task.unwrap_or_default();
        let mut announced = have_task;
        if have_task {
            self.announce(&task);
        }
        self.start_watches();

        // Open the connection to the model while the first snapshot is taken.
        let model = self.inner.model.clone();
        tokio::spawn(async move { model.warm().await });

        if let Err(e) = self.refresh().await {
            return self.outcome(
                Status::Failed,
                format!("cannot read the screen: {e}"),
                0,
                t0,
            );
        }
        let mut fresh = true;

        // One pass per set of words. An ordinary session makes exactly one; a held session
        // makes one more each time its words change before it is released.
        'tasks: loop {
            if let Some(hold) = self.hold.clone() {
                loop {
                    match hold.next.lock().take() {
                        Some(Some(words)) => {
                            task = words;
                            have_task = true;
                            announced = false;
                        }
                        Some(None) => have_task = false,
                        None => {}
                    }
                    if have_task {
                        break;
                    }
                    match self.wait_release().await {
                        Gate::Changed => {}
                        // Stopped, or released with no request to carry out.
                        Gate::Stop | Gate::Go => {
                            return self.outcome(Status::Stopped, "stopped".into(), 0, t0)
                        }
                    }
                }
                if hold.is_released() && !hold.changed() {
                    // Released together with its words: an ordinary session from here on.
                    let _ = self.wait_release().await;
                }
            }
            if !announced {
                self.announce(&task);
            }
            announced = false;
            if !fresh {
                // The reading is from when the session began; the screen may have moved on.
                let force = !self.has_screen_watch;
                self.freshen(force).await;
                self.enc.reset();
            }
            fresh = false;

            let (text, kind, encode_ms) = self.observe();
            self.task_text = task.clone();
            self.first_look = true;
            let first = format!(
                "{}{}",
                self.before_lines(),
                prompt::task_message(&task, &text)
            );
            // Done before? Then its first steps run now, and the model is asked (with a
            // picture, if one is due) only once they have.
            let mut recalled = self.recall(&task);
            let mut next_user = if recalled.is_some() {
                Message::user(first)
            } else {
                self.user_message(first).await
            };
            let mut obs_kind = kind;
            let mut obs_chars = text.len() as u32;
            let mut obs_encode_ms = encode_ms;

            let mut messages: Vec<Message> = Vec::new();
            let mut turns = 0u32;
            let mut idle_replies = 0u32;
            // The last reply's lines, and how often they came again with nothing changing.
            let mut last_reply = String::new();
            let mut repeats = 0u32;
            loop {
                if self.cancel.is_cancelled() {
                    return self.outcome(Status::Stopped, "stopped".into(), turns, t0);
                }
                if turns >= cfg.max_turns {
                    return self.outcome(Status::OutOfTurns, "ran out of turns".into(), turns, t0);
                }
                turns += 1;
                // Only the newest picture is worth its size: when a new one comes, the older
                // ones go. Until then the last one stays, so what was seen is not forgotten
                // on the next turn.
                if next_user.parts.iter().any(|p| !matches!(p, Part::Text(_))) {
                    for m in messages.iter_mut() {
                        m.parts.retain(|p| matches!(p, Part::Text(_)));
                    }
                }
                messages.push(next_user);

                let t_turn = now_us();
                let snapshot_ms = self.last_snapshot_ms;
                let from_memory = recalled.take();
                let (st, stats) = match &from_memory {
                    Some(lines) => (self.replay(lines, &cfg).await, ModelStats::default()),
                    None => self.turn(&system, &messages, &cfg).await,
                };
                // Only the first reply is learned from: later ones were written for screens
                // this request made.
                if let Some(l) = self.learning.as_mut() {
                    l.open = false;
                }
                if from_memory.is_some() {
                    // The model was not asked.
                    turns -= 1;
                }
                if matches!(st.end, End::Retask) {
                    continue 'tasks;
                }
                if self.hold.is_some() && !matches!(st.end, End::Stopped) {
                    match self.wait_release().await {
                        Gate::Go => {}
                        Gate::Stop => {
                            return self.outcome(Status::Stopped, "stopped".into(), turns, t0)
                        }
                        Gate::Changed => continue 'tasks,
                    }
                }
                let mut timing = TurnTiming {
                    turn: if from_memory.is_some() { 0 } else { turns },
                    snapshot_ms,
                    encode_ms: obs_encode_ms,
                    observation: match obs_kind {
                        ObsKind::Full => "full",
                        ObsKind::Delta => "delta",
                        ObsKind::Same => "same",
                    },
                    observation_chars: obs_chars,
                    first_text_ms: st.first_text_us.map(us_to_ms).unwrap_or(0.0),
                    first_action_ms: st.first_action_us.map(us_to_ms).unwrap_or(0.0),
                    actions: st.actions,
                    exec_ms: st.exec_ms as f32,
                    turn_ms: 0.0,
                    input_tokens: stats.input_tokens,
                    cached_input_tokens: stats.cached_input_tokens,
                    output_tokens: stats.output_tokens,
                };
                timing.turn_ms = us_to_ms(now_us() - t_turn);
                self.emit(EngineEvent::Turn(timing));

                match st.end {
                    End::Done(summary) => return self.outcome(Status::Done, summary, turns, t0),
                    End::Stopped => {
                        return self.outcome(Status::Stopped, "stopped".into(), turns, t0)
                    }
                    End::Failed(e) => return self.outcome(Status::Failed, e, turns, t0),
                    End::Continue | End::Retask => {}
                }
                messages.push(Message::assistant(if st.consumed.is_empty() {
                    "# (no reply)".to_string()
                } else {
                    st.consumed.clone()
                }));

                if st.actions == 0 && self.pending_user.is_empty() {
                    idle_replies += 1;
                    if idle_replies >= 3 {
                        return self.outcome(
                            Status::Failed,
                            "the model stopped producing actions".into(),
                            turns,
                            t0,
                        );
                    }
                } else {
                    idle_replies = 0;
                }

                // Build the next observation.
                self.phase(Phase::Thinking);
                self.freshen(true).await;
                let mut body = String::from("@result\n");
                if st.results.is_empty() {
                    body.push_str(
                        "(no action ran; reply with actions, or done \"...\" if finished)\n",
                    );
                }
                for r in &st.results {
                    body.push_str(r);
                    body.push('\n');
                }
                // Anything the user said in the meantime goes into this message, not the next.
                while let Ok(c) = self.inbox.try_recv() {
                    self.on_ctl(c);
                }
                let spoke = !self.pending_user.is_empty();
                for u in self.pending_user.drain(..) {
                    body.push_str(&prompt::user_line(&u));
                }

                if messages.len() >= cfg.history_turns * 2 {
                    // Compact: one fresh message with the task, what was done, and the full screen.
                    self.enc.reset();
                    self.first_look = true;
                    last_reply.clear();
                    repeats = 0;
                    let (text, kind, encode_ms) = self.observe();
                    let recent: Vec<&str> = self
                        .log
                        .iter()
                        .rev()
                        .take(14)
                        .rev()
                        .map(|s| s.as_str())
                        .collect();
                    let compact = format!(
                        "@task {}\n@earlier {} actions already ran; the most recent:\n{}\n{}{}",
                        task.split_whitespace().collect::<Vec<_>>().join(" "),
                        self.log.len(),
                        recent.join("\n"),
                        body,
                        text
                    );
                    messages.clear();
                    obs_kind = kind;
                    obs_chars = text.len() as u32;
                    obs_encode_ms = encode_ms;
                    next_user = self.user_message(compact).await;
                } else {
                    let (text, kind, encode_ms) = self.observe();
                    // The same lines again, and the screen is as it was: it is going in circles.
                    let again = !spoke
                        && st.actions > 0
                        && st.consumed == last_reply
                        && matches!(kind, ObsKind::Same);
                    repeats = if again { repeats + 1 } else { 0 };
                    last_reply.clone_from(&st.consumed);
                    if repeats >= 3 {
                        return self.outcome(
                            Status::Failed,
                            "stuck: the same steps ran four times and nothing on the screen changed"
                                .into(),
                            turns,
                            t0,
                        );
                    }
                    if repeats >= 1 {
                        body.push_str(prompt::STUCK_LINE);
                        // A look at the real screen often shows why nothing happened.
                        self.want_image = true;
                    }
                    obs_kind = kind;
                    obs_chars = text.len() as u32;
                    obs_encode_ms = encode_ms;
                    body.push_str(&text);
                    next_user = self.user_message(body).await;
                }
            }
        }
    }

    fn outcome(&self, status: Status, summary: String, turns: u32, t0: u64) -> Outcome {
        Outcome {
            status,
            summary,
            turns,
            actions: self.actions_total,
            total_ms: now_ms().saturating_sub(t0.max(self.released_ms)),
        }
    }

    /// Encode the current snapshot for the model.
    fn observe(&mut self) -> (String, ObsKind, f32) {
        let t = now_us();
        let obs = self.enc.observe(&self.snap);
        (obs.text, obs.kind, us_to_ms(now_us() - t))
    }

    /// Wrap observation text in a user message, attaching a picture when vision calls for it.
    ///
    /// Two kinds of picture. A detailed one of the whole display, when the model asked to look
    /// or the listing is too thin to work from. And a glance: a small picture with a request's
    /// first observation and whenever another window has come to the front, showing the part
    /// of the window the listing cannot describe (a photo, a video, a camera view), or the
    /// whole window when the listing covers it.
    async fn user_message(&mut self, mut text: String) -> Message {
        let cfg = &self.inner.cfg;
        let thin = self
            .snap
            .elements
            .iter()
            .filter(|e| e.role.interactive())
            .count()
            < 4;
        let wanted = std::mem::take(&mut self.want_image);
        let first = std::mem::take(&mut self.first_look);
        let here = (self.snap.app.clone(), self.snap.window.clone());
        let moved = self.pictured.as_ref() != Some(&here);
        let glance = (first || moved) && self.inner.platform.has_pixels();
        let (attach, detailed) = match cfg.vision {
            Vision::Off => (false, false),
            Vision::Auto => (wanted || thin || glance, wanted || thin),
            Vision::Always => (true, true),
        };
        let attach = attach && self.inner.model.supports_vision();
        if wanted && !attach {
            text.push_str(
                "@image unavailable (this model or setting is text-only); work from the listing\n",
            );
        }
        if !attach {
            return Message::user(text);
        }
        let screen = self.snap.screen;
        let whole = ShotOpts {
            region: if screen.is_empty() {
                None
            } else {
                Some(screen)
            },
            ..ShotOpts::default()
        };
        let small = |region: Rect| ShotOpts {
            region: Some(region),
            max_side: GLANCE_SIDE,
            quality: GLANCE_QUALITY,
        };
        let frame = sight::frame(&self.snap);
        let blind = if detailed {
            None
        } else {
            sight::blind_region(&self.snap)
        };
        let opts = match (detailed, blind) {
            (true, _) => whole,
            (false, Some(part)) => small(part),
            (false, None) if frame.is_empty() => whole,
            (false, None) => small(frame),
        };
        let mut shot = self.capture(opts).await;
        if let (Some(Ok(s)), Some(_)) = (&shot, blind) {
            // An empty page is not worth a picture of its own: show the window instead.
            if sight::looks_blank(s.jpeg.len(), s.width, s.height) && !frame.is_empty() {
                shot = self.capture(small(frame)).await;
            }
        }
        match shot {
            Some(Ok(shot)) => {
                // Say which part of the view the picture shows, unless it is all of it.
                let r = shot.region;
                if r.is_empty() || r == screen {
                    text.push_str(&format!("@image {}x{}\n", shot.width, shot.height));
                } else {
                    text.push_str(&format!(
                        "@image {}x{} part={},{},{},{}\n",
                        shot.width,
                        shot.height,
                        r.x - screen.x,
                        r.y - screen.y,
                        r.w,
                        r.h
                    ));
                }
                self.shot = Some(ShotMap {
                    region: shot.region,
                    width: shot.width,
                    height: shot.height,
                });
                self.pictured = Some(here);
                Message {
                    role: crate::model::ChatRole::User,
                    parts: vec![
                        Part::Text(text),
                        Part::Image {
                            mime: "image/jpeg",
                            data: Arc::new(shot.jpeg),
                        },
                    ],
                }
            }
            Some(Err(e)) => {
                text.push_str(&format!("@image unavailable ({e})\n"));
                Message::user(text)
            }
            None => Message::user(text),
        }
    }

    /// Take one screenshot off the async threads. `None` when the capture task itself died.
    async fn capture(&self, opts: ShotOpts) -> Option<Result<crate::types::Shot>> {
        let platform = self.inner.platform.clone();
        tokio::task::spawn_blocking(move || platform.screenshot(&opts))
            .await
            .ok()
    }

    /// One model reply: stream it, run its actions as they arrive.
    async fn turn(
        &mut self,
        system: &str,
        messages: &[Message],
        cfg: &EngineConfig,
    ) -> (TurnState, ModelStats) {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let stream_cancel = self.cancel.child_token();
        let req = ModelRequest {
            system: system.to_string(),
            messages: messages.to_vec(),
            max_tokens: cfg.max_tokens,
            temperature: cfg.temperature,
        };
        let model = self.inner.model.clone();
        let sc = stream_cancel.clone();
        let t_req = now_us();
        let handle = tokio::spawn(async move { model.stream(req, tx, sc).await });

        let mut parser = ActionParser::new();
        let mut st = TurnState {
            consumed: String::new(),
            results: Vec::new(),
            actions: 0,
            end: End::Continue,
            first_text_us: None,
            first_action_us: None,
            exec_ms: 0,
        };
        let mut cut_by_us = false;
        let hold = self.hold.clone();
        let patience = Duration::from_millis(cfg.model_timeout_ms.max(1000) as u64);
        let silence = tokio::time::sleep(patience);
        tokio::pin!(silence);
        loop {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    st.end = End::Stopped;
                    cut_by_us = true;
                    break;
                }
                _ = async { hold.as_ref().unwrap().wait_changed().await }, if hold.is_some() && self.hold.is_some() => {
                    st.end = End::Retask;
                    cut_by_us = true;
                    break;
                }
                _ = &mut silence => {
                    if st.actions == 0 {
                        st.end = End::Failed(format!("the model sent nothing for {} s", patience.as_secs()));
                    }
                    cut_by_us = true;
                    break;
                }
                ctl = self.inbox.recv(), if self.inbox_open => {
                    match ctl {
                        None => self.inbox_open = false,
                        Some(c) => {
                            self.on_ctl(c);
                            if !self.pending_user.is_empty() {
                                // The user said something: drop the rest of this reply and re-plan.
                                cut_by_us = true;
                                break;
                            }
                        }
                    }
                }
                piece = rx.recv() => {
                    match piece {
                        Some(text) => {
                            if st.first_text_us.is_none() {
                                st.first_text_us = Some(now_us() - t_req);
                            }
                            let lines = parser.push(&text);
                            if self.run_lines(lines, &mut st, t_req, cfg).await {
                                cut_by_us = true;
                                break;
                            }
                            silence.as_mut().reset(tokio::time::Instant::now() + patience);
                        }
                        None => {
                            let lines = parser.finish();
                            self.run_lines(lines, &mut st, t_req, cfg).await;
                            break;
                        }
                    }
                }
            }
        }
        stream_cancel.cancel();
        let stats = match handle.await {
            Ok(Ok(stats)) => stats,
            Ok(Err(e)) => {
                if !cut_by_us
                    && st.actions == 0
                    && matches!(st.end, End::Continue)
                    && !matches!(e, Error::Cancelled)
                {
                    st.end = End::Failed(format!("{e}"));
                }
                ModelStats::default()
            }
            Err(_) => ModelStats::default(),
        };
        (st, stats)
    }

    fn on_ctl(&mut self, ctl: Ctl) {
        match ctl {
            Ctl::Text(t) => {
                self.emit(EngineEvent::Say {
                    who: Who::User,
                    text: t.clone(),
                });
                self.pending_user.push(t);
                self.stepped_in = true;
            }
            Ctl::Pause => {
                self.paused = true;
                self.stepped_in = true;
            }
            Ctl::Resume => self.paused = false,
            Ctl::Review(_) => {}
        }
    }

    /// Run completed lines. Returns true when the rest of the reply should be dropped.
    async fn run_lines(
        &mut self,
        lines: Vec<Line>,
        st: &mut TurnState,
        t_req: u64,
        cfg: &EngineConfig,
    ) -> bool {
        for line in lines {
            match line {
                Line::Note(n) => {
                    st.consumed.push_str("# ");
                    st.consumed.push_str(&n);
                    st.consumed.push('\n');
                    self.emit(EngineEvent::Note(n));
                }
                Line::Invalid { text, reason } => {
                    st.consumed.push_str(&text);
                    st.consumed.push('\n');
                    st.results.push(format!("fail {text}: {reason}"));
                    if let Some(l) = self.learning.as_mut() {
                        l.open = false;
                    }
                    return true;
                }
                Line::Action { text, action } => {
                    if st.first_action_us.is_none() {
                        st.first_action_us = Some(now_us() - t_req);
                    }
                    match self.wait_release().await {
                        Gate::Go => {}
                        Gate::Stop => {
                            st.end = End::Stopped;
                            return true;
                        }
                        Gate::Changed => {
                            st.end = End::Retask;
                            return true;
                        }
                    }
                    st.consumed.push_str(&text);
                    st.consumed.push('\n');
                    st.actions += 1;
                    // Written down for another day while the screen it names is still here.
                    let kept = match &self.learning {
                        Some(l) if l.open => habit::portable(&text, &action, &self.snap),
                        _ => None,
                    };
                    let t = now_ms();
                    let r = self.exec(&action).await;
                    if let Some(l) = self.learning.as_mut().filter(|l| l.open) {
                        match kept {
                            Some(line) if r.ok => {
                                l.lines.push(line);
                                l.steps.push(action.clone());
                            }
                            _ => l.open = false,
                        }
                    }
                    let ms = now_ms().saturating_sub(t);
                    st.exec_ms += ms;
                    if action.has_effect() && r.ok {
                        self.actions_total += 1;
                    }
                    let result = if r.ok {
                        if r.detail.is_empty() {
                            format!("ok {text}")
                        } else {
                            format!("ok {text}: {}", r.detail)
                        }
                    } else if matches!(r.stop, Stop::Yielded) {
                        // Not a failure: the step made way for the user.
                        format!("skip {text}: {}", r.detail)
                    } else {
                        format!("fail {text}: {}", r.detail)
                    };
                    // A step that made way for the user, or was never run because the session
                    // was stopped, did not fail: the model is told, the user is not shown an
                    // error.
                    let made_way = matches!(r.stop, Stop::Yielded)
                        || (!r.ok && matches!(r.stop, Stop::Stopped));
                    if !made_way {
                        self.emit(EngineEvent::Action {
                            line: text,
                            ok: r.ok,
                            detail: r.detail,
                            ms: ms as u32,
                        });
                    }
                    self.log.push(result.clone());
                    st.results.push(result);
                    match r.stop {
                        Stop::Done(s) => {
                            st.end = End::Done(s);
                            return true;
                        }
                        Stop::Stopped => {
                            st.end = End::Stopped;
                            return true;
                        }
                        Stop::Cut | Stop::Yielded => return true,
                        Stop::No => {}
                    }
                    if self.cancel.is_cancelled() {
                        st.end = End::Stopped;
                        return true;
                    }
                    if action.ends_turn()
                        || st.actions >= cfg.max_actions_per_turn
                        || !self.pending_user.is_empty()
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    // ---- perception -------------------------------------------------------------------------

    async fn refresh(&mut self) -> Result<()> {
        let platform = self.inner.platform.clone();
        let opts = self.inner.cfg.snapshot.clone();
        let t = now_us();
        let at = now_ms();
        let snap = tokio::task::spawn_blocking(move || platform.snapshot(&opts))
            .await
            .map_err(|e| Error::Os(format!("snapshot task failed: {e}")))??;
        self.last_snapshot_ms = us_to_ms(now_us() - t);
        self.snap = snap;
        self.snap_at_ms = at;
        self.stale = false;
        Ok(())
    }

    /// Re-read the screen if it may have changed since the last snapshot.
    async fn freshen(&mut self, force: bool) {
        // Zero: no change has been seen at all.
        let last = self.change.last_ms.load(Ordering::Relaxed);
        let changed = last != 0 && last >= self.snap_at_ms;
        if force || self.stale || changed {
            if let Err(e) = self.refresh().await {
                self.system(format!("could not re-read the screen: {e}"));
            }
        }
    }

    /// Wait for the screen to react to an action taken at `since_ms` and then go quiet.
    async fn settle(&mut self, since_ms: u64, max_ms: u32) {
        self.stale = true;
        let s = &self.inner.cfg.settle;
        if !self.has_screen_watch {
            self.sleep(s.fallback_ms as u64).await;
            return;
        }
        let react_deadline = since_ms + s.react_ms as u64;
        loop {
            let notified = self.change.notify.notified();
            if self.change.last_ms.load(Ordering::Relaxed) >= since_ms {
                break;
            }
            let now = now_ms();
            if now >= react_deadline || self.cancel.is_cancelled() {
                return;
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(Duration::from_millis(react_deadline - now)) => {}
            }
        }
        let hard_deadline = since_ms + max_ms as u64;
        loop {
            let now = now_ms();
            let quiet_for = now.saturating_sub(self.change.last_ms.load(Ordering::Relaxed));
            if quiet_for >= s.quiet_ms as u64 || now >= hard_deadline || self.cancel.is_cancelled()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(
                (s.quiet_ms as u64 - quiet_for)
                    .min(hard_deadline - now)
                    .max(1),
            ))
            .await;
        }
    }

    async fn sleep(&self, ms: u64) {
        tokio::select! {
            _ = self.cancel.cancelled() => {}
            _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
        }
    }

    /// Resolve a target, waiting for a named one to appear.
    async fn locate(&mut self, target: &Target) -> std::result::Result<Resolved, String> {
        if let Target::Image(p) = target {
            return match &self.shot {
                Some(m) => {
                    let w = m.width.max(1) as i64;
                    let h = m.height.max(1) as i64;
                    Ok(Resolved {
                        point: Point::new(
                            m.region.x + (p.x as i64 * m.region.w as i64 / w) as i32,
                            m.region.y + (p.y as i64 * m.region.h as i64 / h) as i32,
                        ),
                        element: None,
                    })
                }
                None => Err("no screenshot has been sent yet; use look first".into()),
            };
        }
        self.freshen(false).await;
        let waits = matches!(target, Target::Label { .. });
        let started = now_ms();
        let deadline = started + self.inner.cfg.appear_timeout_ms as u64;
        loop {
            match resolve::resolve(target, &self.snap) {
                Ok(r) => return Ok(r),
                Err(miss) => {
                    if !waits || now_ms() >= deadline || self.cancel.is_cancelled() {
                        return Err(miss.text().to_string());
                    }
                    // Waiting only helps while the screen is still changing. Once it has been
                    // still for a moment and this snapshot was taken after it went still, the
                    // name is not coming: say so now instead of sitting out the whole timeout.
                    if self.has_screen_watch {
                        let last_change = self.change.last_ms.load(Ordering::Relaxed);
                        let still_since = last_change
                            .max(self.last_input_ms.load(Ordering::Relaxed))
                            .max(started.saturating_sub(APPEAR_STILL_MS));
                        if now_ms().saturating_sub(still_since) >= APPEAR_STILL_MS
                            && self.snap_at_ms >= last_change
                        {
                            return Err(miss.text().to_string());
                        }
                    }
                }
            }
            // Wait for the screen to change (or a short tick), then look again.
            let seen = self.change.last_ms.load(Ordering::Relaxed);
            let tick = now_ms() + 90;
            loop {
                let notified = self.change.notify.notified();
                if self.change.last_ms.load(Ordering::Relaxed) > seen || now_ms() >= tick {
                    break;
                }
                tokio::select! {
                    _ = notified => {}
                    _ = tokio::time::sleep(Duration::from_millis(tick.saturating_sub(now_ms()).max(1))) => {}
                }
            }
            self.freshen(true).await;
        }
    }

    // ---- control ----------------------------------------------------------------------------

    /// Do nothing until a pause is lifted. Words that arrive meanwhile wait in `pending_user`.
    async fn wait_out_pause(&mut self) {
        if !self.paused {
            return;
        }
        self.phase(Phase::Paused);
        while self.paused && !self.cancel.is_cancelled() {
            tokio::select! {
                _ = self.cancel.cancelled() => {}
                c = self.inbox.recv(), if self.inbox_open => match c {
                    Some(c) => self.on_ctl(c),
                    None => { self.inbox_open = false; self.paused = false; }
                }
            }
        }
        self.stale = true;
    }

    /// Before touching the computer: honour pause, and yield to the user if they are active.
    /// Returns a result when the action must not run.
    async fn yield_to_user(&mut self) -> Option<Exec> {
        while let Ok(c) = self.inbox.try_recv() {
            self.on_ctl(c);
        }
        if self.paused {
            // If the pause brings no words (a cough, a noise, a thought that went nowhere),
            // the step it held runs as planned.
            self.wait_out_pause().await;
            if self.cancel.is_cancelled() {
                return Some(Exec {
                    ok: false,
                    detail: "stopped".into(),
                    stop: Stop::Stopped,
                });
            }
        }
        if !self.pending_user.is_empty() {
            // The user said something: what was planned before they spoke does not run.
            return Some(Exec {
                ok: false,
                detail: "the user spoke first".into(),
                stop: Stop::Yielded,
            });
        }
        let last = self.user.last_ms.load(Ordering::Relaxed);
        if last != 0 && now_ms().saturating_sub(last) < 250 {
            self.phase(Phase::Paused);
            self.stepped_in = true;
            self.system("You took control. I will continue when you stop.");
            let idle = self.inner.cfg.user_idle_resume_ms as u64;
            loop {
                if self.cancel.is_cancelled() {
                    return Some(Exec {
                        ok: false,
                        detail: "stopped".into(),
                        stop: Stop::Stopped,
                    });
                }
                let since = now_ms().saturating_sub(self.user.last_ms.load(Ordering::Relaxed));
                if since >= idle {
                    break;
                }
                self.sleep((idle - since).max(10)).await;
            }
            self.stale = true;
            return Some(Exec {
                ok: false,
                detail: "the user used the mouse or keyboard; the screen may have changed".into(),
                stop: Stop::Yielded,
            });
        }
        None
    }

    /// Run the safety gate. Returns a result when the action must not run.
    async fn gate(&mut self, action: &Action, target: Option<&Element>) -> Option<Exec> {
        let secure = self.inner.platform.secure_input();
        let cfg = GateConfig {
            review: self.inner.cfg.review,
        };
        let verdict = safety::check(action, target, &self.snap, secure, &cfg);
        self.enforce(verdict).await
    }

    /// Run the safety gate for an action that lands where `r` points. A target that named a
    /// control is judged by that control. A position names none, so it is judged by every
    /// element of the listing under that point. `first` is a click the action starts with (the
    /// one that gives a field focus before typing): it is judged as a click on the same place
    /// and the stricter result wins. Returns a result when the action must not run.
    async fn gate_at(
        &mut self,
        action: &Action,
        first: Option<&Action>,
        r: &Resolved,
    ) -> Option<Exec> {
        if r.element.is_none() {
            // A screenshot position is resolved without reading the screen. Read it now if it
            // may have changed, so the point is looked up in the listing as it is.
            self.freshen(false).await;
        }
        let secure = self.inner.platform.secure_input();
        let cfg = GateConfig {
            review: self.inner.cfg.review,
        };
        let judge = |a: &Action| match &r.element {
            Some(e) => safety::check(a, Some(e), &self.snap, secure, &cfg),
            None => safety::check_at(a, r.point, &self.snap, secure, &cfg),
        };
        let mut verdict = judge(action);
        if let Some(a) = first {
            verdict = verdict.stricter(judge(a));
        }
        self.enforce(verdict).await
    }

    /// Act on the gate's verdict. Returns a result when the action must not run.
    async fn enforce(&mut self, verdict: Verdict) -> Option<Exec> {
        match verdict {
            Verdict::Allow => None,
            Verdict::Block { reason } => {
                self.system(format!("Blocked: {reason}"));
                Some(Exec::fail(format!(
                    "blocked: {reason}. Ask the user to do this step."
                )))
            }
            Verdict::Review { reason, explicit } => {
                if self.review(&reason, explicit).await {
                    None
                } else if self.cancel.is_cancelled() {
                    Some(Exec {
                        ok: false,
                        detail: "stopped".into(),
                        stop: Stop::Stopped,
                    })
                } else {
                    Some(Exec::fail("the user declined this step"))
                }
            }
        }
    }

    /// Ask the user to approve. With a countdown the step proceeds by itself unless cancelled.
    async fn review(&mut self, prompt: &str, explicit: bool) -> bool {
        let seconds = if explicit {
            0
        } else {
            self.inner.cfg.review_seconds
        };
        self.inner.overlay.send(OverlayCmd::Review {
            prompt: prompt.to_string(),
            seconds,
        });
        self.emit(EngineEvent::Review {
            prompt: prompt.to_string(),
            seconds,
        });
        self.phase(Phase::Review);
        // An answer meant for an earlier prompt must never approve this one: drop what is
        // already queued, and ignore a yes that arrives faster than a person could have read
        // the prompt (the overlay's own countdown can report a moment after ours).
        while let Ok(c) = self.inbox.try_recv() {
            self.on_ctl(c);
        }
        let opened = now_ms();
        self.inner.reviewing.store(true, Ordering::SeqCst);
        let deadline = tokio::time::sleep(Duration::from_secs(if seconds == 0 {
            86_400
        } else {
            seconds as u64
        }));
        tokio::pin!(deadline);
        let approved = loop {
            tokio::select! {
                _ = self.cancel.cancelled() => break false,
                _ = &mut deadline => break seconds != 0,
                c = self.inbox.recv(), if self.inbox_open => match c {
                    Some(Ctl::Review(true)) if now_ms().saturating_sub(opened) < REVIEW_MIN_READ_MS => {}
                    Some(Ctl::Review(a)) => break a,
                    Some(other) => self.on_ctl(other),
                    None => self.inbox_open = false,
                }
            }
        };
        self.inner.reviewing.store(false, Ordering::SeqCst);
        self.inner.overlay.send(OverlayCmd::ReviewClosed);
        self.stale = true;
        approved
    }

    // ---- action -----------------------------------------------------------------------------

    async fn inject(&self, input: Input) -> Result<()> {
        self.last_input_ms.store(now_ms(), Ordering::Relaxed);
        let platform = self.inner.platform.clone();
        tokio::task::spawn_blocking(move || platform.input(&input))
            .await
            .map_err(|e| Error::Os(format!("input task failed: {e}")))?
    }

    async fn exec(&mut self, action: &Action) -> Exec {
        if action.has_effect() {
            if let Some(stop) = self.yield_to_user().await {
                return stop;
            }
            self.phase(Phase::Acting);
        }
        let max = self.inner.cfg.settle.max_ms;
        match action {
            Action::Say { text } => {
                self.inner
                    .overlay
                    .send(OverlayCmd::Caption(Some(text.clone())));
                self.emit(EngineEvent::Say {
                    who: Who::Agent,
                    text: text.clone(),
                });
                Exec::ok()
            }
            Action::Done { summary } => {
                if !summary.is_empty() {
                    self.inner
                        .overlay
                        .send(OverlayCmd::Caption(Some(summary.clone())));
                    self.emit(EngineEvent::Say {
                        who: Who::Agent,
                        text: summary.clone(),
                    });
                }
                Exec {
                    ok: true,
                    detail: String::new(),
                    stop: Stop::Done(summary.clone()),
                }
            }
            Action::Look => {
                self.want_image = true;
                Exec::ok()
            }
            Action::Wait { ms } => {
                self.sleep(*ms as u64).await;
                self.stale = true;
                Exec::ok()
            }
            Action::WaitFor { text, timeout_ms } => {
                let mut deadline = now_ms() + *timeout_ms as u64;
                loop {
                    self.freshen(true).await;
                    if resolve::text_on_screen(&self.snap, text) {
                        return Exec::ok();
                    }
                    if now_ms() >= deadline || self.cancel.is_cancelled() {
                        return Exec::fail(format!("\"{text}\" did not appear"));
                    }
                    // The user does not have to wait this out to be heard.
                    while let Ok(c) = self.inbox.try_recv() {
                        self.on_ctl(c);
                    }
                    if self.paused {
                        // A voice was heard: the wait goes on once it is known to be nothing.
                        let held = now_ms();
                        self.wait_out_pause().await;
                        deadline += now_ms().saturating_sub(held);
                    }
                    if !self.pending_user.is_empty() {
                        return Exec {
                            ok: false,
                            detail: "the user spoke first".into(),
                            stop: Stop::Yielded,
                        };
                    }
                    self.sleep(120).await;
                }
            }
            Action::Ask { question } => {
                self.inner
                    .overlay
                    .send(OverlayCmd::Caption(Some(question.clone())));
                self.emit(EngineEvent::Say {
                    who: Who::Agent,
                    text: question.clone(),
                });
                self.phase(Phase::Asking);
                self.inner.asking.store(true, Ordering::SeqCst);
                while self.pending_user.is_empty() && !self.cancel.is_cancelled() {
                    tokio::select! {
                        _ = self.cancel.cancelled() => {}
                        c = self.inbox.recv(), if self.inbox_open => match c {
                            Some(c) => self.on_ctl(c),
                            None => { self.inbox_open = false; break; }
                        }
                    }
                }
                self.inner.asking.store(false, Ordering::SeqCst);
                if self.cancel.is_cancelled() || self.pending_user.is_empty() {
                    return Exec {
                        ok: false,
                        detail: "stopped".into(),
                        stop: Stop::Stopped,
                    };
                }
                self.stale = true;
                Exec {
                    ok: true,
                    detail: String::new(),
                    stop: Stop::Cut,
                }
            }
            Action::Confirm { .. } => match self.gate(action, None).await {
                Some(stop) => stop,
                None => Exec {
                    ok: true,
                    detail: "approved".into(),
                    stop: Stop::No,
                },
            },
            Action::Mark { target, label } => match self.locate(target).await {
                Ok(r) => {
                    let rect = r.element.as_ref().map(|e| e.rect).unwrap_or(Rect::new(
                        r.point.x - 24,
                        r.point.y - 24,
                        48,
                        48,
                    ));
                    self.inner.overlay.send(OverlayCmd::Mark {
                        rect,
                        shape: MarkShape::Circle,
                        label: label.clone(),
                    });
                    Exec::ok()
                }
                Err(e) => Exec::fail(e),
            },
            Action::Open { app } => {
                if let Some(stop) = self.gate(action, None).await {
                    return stop;
                }
                let platform = self.inner.platform.clone();
                let name = app.clone();
                let t = now_ms();
                match tokio::task::spawn_blocking(move || platform.open_app(&name)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Exec::fail(format!("{e}")),
                    Err(e) => return Exec::fail(format!("{e}")),
                }
                // Wait until the app is in front, up to a few seconds.
                let want = app.to_lowercase();
                let deadline = t + 4000;
                loop {
                    self.settle(t, 600).await;
                    self.freshen(true).await;
                    let front = self.snap.app.to_lowercase();
                    if front.contains(&want)
                        || want.contains(&front) && !front.is_empty()
                        || now_ms() >= deadline
                        || self.cancel.is_cancelled()
                    {
                        break;
                    }
                    self.sleep(60).await;
                }
                Exec::ok()
            }
            Action::App { request } => {
                let Some(builder) = self.inner.apps.lock().clone() else {
                    return Exec::fail(
                        "mini apps cannot be built here; say so, or do what can be done now",
                    );
                };
                // Writing one takes a model a few seconds: say what is going on meanwhile.
                let note = "Writing a mini app".to_string();
                self.inner
                    .overlay
                    .send(OverlayCmd::Caption(Some(note.clone())));
                self.emit(EngineEvent::Say {
                    who: Who::Agent,
                    text: note,
                });
                let t = now_ms();
                let made = tokio::select! {
                    made = builder.build(request.trim()) => made,
                    _ = self.cancel.cancelled() => {
                        return Exec {
                            ok: false,
                            detail: "stopped".into(),
                            stop: Stop::Stopped,
                        };
                    }
                };
                match made {
                    Ok(what) => {
                        // It usually opens in the browser: let that come to the front.
                        self.settle(t, 1500).await;
                        Exec {
                            ok: true,
                            detail: what.split_whitespace().collect::<Vec<_>>().join(" "),
                            stop: Stop::No,
                        }
                    }
                    Err(why) => Exec::fail(why.split_whitespace().collect::<Vec<_>>().join(" ")),
                }
            }
            Action::Url { url } => {
                if let Some(stop) = self.gate(action, None).await {
                    return stop;
                }
                let platform = self.inner.platform.clone();
                let u = url.trim().to_string();
                let t = now_ms();
                match tokio::task::spawn_blocking(move || platform.open_url(&u)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Exec::fail(format!("{e}")),
                    Err(e) => return Exec::fail(format!("{e}")),
                }
                self.settle(t, 2500).await;
                Exec::ok()
            }
            Action::Key { key, mods, times } => {
                self.freshen(false).await;
                if let Some(stop) = self.gate(action, None).await {
                    return stop;
                }
                let t = now_ms();
                for _ in 0..*times {
                    if let Err(e) = self
                        .inject(Input::KeyPress {
                            key: *key,
                            mods: *mods,
                        })
                        .await
                    {
                        return Exec::fail(format!("{e}"));
                    }
                }
                self.settle(t, max).await;
                Exec::ok()
            }
            Action::Type {
                target,
                text,
                enter,
            } => {
                let mut element = None;
                if let Some(tg) = target {
                    match self.locate(tg).await {
                        Ok(r) => {
                            let focused = r
                                .element
                                .as_ref()
                                .is_some_and(|e| e.flags.has(Flags::FOCUSED));
                            // Unless the target has focus already, typing into it starts with
                            // a click on it. The gate judges that click as a click, so
                            // `type "Pay now" "x"` gets the same review as `click "Pay now"`.
                            let focus_click = (!focused).then(|| Action::Click {
                                target: tg.clone(),
                                button: MouseButton::Left,
                                count: 1,
                                mods: Mods::NONE,
                            });
                            if let Some(stop) = self.gate_at(action, focus_click.as_ref(), &r).await
                            {
                                return stop;
                            }
                            if !focused {
                                self.show_cursor(r.point, true).await;
                                let t = now_ms();
                                if let Err(e) = self
                                    .inject(Input::Click {
                                        at: r.point,
                                        button: MouseButton::Left,
                                        count: 1,
                                        mods: Mods::NONE,
                                    })
                                    .await
                                {
                                    return Exec::fail(format!("{e}"));
                                }
                                self.settle(t, 400).await;
                            }
                            element = r.element;
                        }
                        Err(e) => return Exec::fail(e),
                    }
                } else {
                    self.freshen(false).await;
                    if let Some(stop) = self.gate(action, None).await {
                        return stop;
                    }
                    // Typing with nothing to receive it is the most common way a plan goes
                    // wrong after a window opens. Say so instead of typing into the void.
                    let has_fields = self
                        .snap
                        .elements
                        .iter()
                        .any(|e| e.role.editable() || e.flags.has(Flags::EDITABLE));
                    let focus_ok = self
                        .snap
                        .focused
                        .and_then(|id| self.snap.get(id))
                        .is_some_and(|e| e.role.editable() || e.flags.has(Flags::EDITABLE));
                    if has_fields && !focus_ok && self.snap.focused.is_none() {
                        return Exec::fail(
                            "no text field has focus. Name the field: type field \"NAME\" \"text\"",
                        );
                    }
                }
                // The click may have moved focus into a secure field.
                if self.inner.platform.secure_input() {
                    self.system("Blocked: a password field has focus.");
                    return Exec::fail(
                        "blocked: a password field has focus. Ask the user to type it.",
                    );
                }
                let _ = element;
                let t = now_ms();
                if !text.is_empty() {
                    if let Err(e) = self.inject(Input::Text { text: text.clone() }).await {
                        return Exec::fail(format!("{e}"));
                    }
                }
                if *enter {
                    self.settle(t, 300).await;
                    let t2 = now_ms();
                    if let Err(e) = self
                        .inject(Input::KeyPress {
                            key: Key::Enter,
                            mods: Mods::NONE,
                        })
                        .await
                    {
                        return Exec::fail(format!("{e}"));
                    }
                    self.settle(t2, max).await;
                } else {
                    self.settle(t, max).await;
                }
                Exec::ok()
            }
            Action::Click {
                target,
                button,
                count,
                mods,
            } => {
                let r = match self.locate(target).await {
                    Ok(r) => r,
                    Err(e) => return Exec::fail(e),
                };
                if let Some(e) = &r.element {
                    if !e.enabled() {
                        return Exec::fail(format!("\"{}\" is disabled", e.label));
                    }
                }
                if let Some(stop) = self.gate_at(action, None, &r).await {
                    return stop;
                }
                self.show_cursor(r.point, true).await;
                let t = now_ms();
                let mut pressed = false;
                if self.inner.cfg.direct_press
                    && *button == MouseButton::Left
                    && *count == 1
                    && mods.is_empty()
                {
                    if let Some(e) = &r.element {
                        if matches!(
                            e.role,
                            Role::Button
                                | Role::MenuItem
                                | Role::MenuBarItem
                                | Role::CheckBox
                                | Role::Radio
                                | Role::Tab
                        ) {
                            let platform = self.inner.platform.clone();
                            let id = e.id;
                            pressed = matches!(
                                tokio::task::spawn_blocking(
                                    move || platform.element_action(id, ElementAction::Press)
                                )
                                .await,
                                Ok(Ok(()))
                            );
                        }
                    }
                }
                if !pressed {
                    if let Err(e) = self
                        .inject(Input::Click {
                            at: r.point,
                            button: *button,
                            count: *count,
                            mods: *mods,
                        })
                        .await
                    {
                        return Exec::fail(format!("{e}"));
                    }
                }
                self.settle(t, max).await;
                Exec::ok()
            }
            Action::Hover { target } => {
                let r = match self.locate(target).await {
                    Ok(r) => r,
                    Err(e) => return Exec::fail(e),
                };
                if let Some(stop) = self.gate_at(action, None, &r).await {
                    return stop;
                }
                self.show_cursor(r.point, false).await;
                let t = now_ms();
                if let Err(e) = self.inject(Input::Move { to: r.point }).await {
                    return Exec::fail(format!("{e}"));
                }
                self.settle(t, 600).await;
                Exec::ok()
            }
            Action::Scroll { target, dir, lines } => {
                let at = match target {
                    Some(tg) => match self.locate(tg).await {
                        Ok(r) => {
                            if let Some(stop) = self.gate_at(action, None, &r).await {
                                return stop;
                            }
                            r.point
                        }
                        Err(e) => return Exec::fail(e),
                    },
                    None => {
                        self.freshen(false).await;
                        if let Some(stop) = self.gate(action, None).await {
                            return stop;
                        }
                        if self.snap.window_rect.is_empty() {
                            self.snap.cursor
                        } else {
                            self.snap.window_rect.center()
                        }
                    }
                };
                let n = *lines as i32;
                let (dx, dy) = match dir {
                    ScrollDir::Up => (0, -n),
                    ScrollDir::Down => (0, n),
                    ScrollDir::Left => (-n, 0),
                    ScrollDir::Right => (n, 0),
                };
                let t = now_ms();
                if let Err(e) = self.inject(Input::Scroll { at, dx, dy }).await {
                    return Exec::fail(format!("{e}"));
                }
                self.settle(t, 800).await;
                Exec::ok()
            }
            Action::Drag { from, to } => {
                let a = match self.locate(from).await {
                    Ok(r) => r,
                    Err(e) => return Exec::fail(e),
                };
                let b = match self.locate(to).await {
                    Ok(r) => r,
                    Err(e) => return Exec::fail(e),
                };
                // The gate is given where the drag starts, not where it ends.
                if let Some(stop) = self.gate_at(action, None, &a).await {
                    return stop;
                }
                self.show_cursor(a.point, false).await;
                let t = now_ms();
                if let Err(e) = self
                    .inject(Input::Drag {
                        from: a.point,
                        to: b.point,
                    })
                    .await
                {
                    return Exec::fail(format!("{e}"));
                }
                self.inner.overlay.send(OverlayCmd::Cursor {
                    to: b.point,
                    ms: 120,
                    click: false,
                });
                self.settle(t, max).await;
                Exec::ok()
            }
        }
    }

    /// Move the agent's cursor on the overlay; wait for it only when the config asks for that.
    async fn show_cursor(&self, to: Point, click: bool) {
        let wait = self.inner.cfg.cursor_ms;
        self.inner.overlay.send(OverlayCmd::Cursor {
            to,
            ms: if wait == 0 { 90 } else { wait },
            click,
        });
        if wait > 0 {
            self.sleep(wait as u64).await;
        }
    }
}

fn us_to_ms(us: u64) -> f32 {
    us as f32 / 1000.0
}
