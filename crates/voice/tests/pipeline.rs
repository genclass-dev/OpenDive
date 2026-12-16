// A spoken request end to end on the fake desktop: a scripted recogniser, a scripted model.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use opendive_core::engine::{Engine, EngineConfig, SettleConfig, Status, Vision};
use opendive_core::fake::{FakePlatform, Scene, ScriptModel};
use opendive_core::overlay::NullOverlay;
use opendive_core::types::Role;
use opendive_voice::{
    Ending, SttEvent, Transcriber, Turn, TurnOpts, Utterance, VoiceEvent, SAMPLE_RATE,
};
use parking_lot::Mutex;
use tokio::sync::mpsc;

/// A recogniser the test speaks for.
#[derive(Default)]
struct Stt {
    tap: Mutex<Option<mpsc::UnboundedSender<SttEvent>>>,
    calls: Arc<Mutex<Vec<&'static str>>>,
}

struct Utt(Arc<Mutex<Vec<&'static str>>>);

impl Utterance for Utt {
    fn push(&mut self, _: &[i16]) {}
    fn pause(&mut self) {
        self.0.lock().push("pause");
    }
    fn finish(&mut self) {
        self.0.lock().push("finish");
    }
    fn cancel(&mut self) {
        self.0.lock().push("cancel");
    }
}

#[async_trait]
impl Transcriber for Stt {
    fn name(&self) -> String {
        "test".into()
    }
    fn streams(&self) -> bool {
        true
    }
    fn begin(&self, events: mpsc::UnboundedSender<SttEvent>) -> Box<dyn Utterance> {
        *self.tap.lock() = Some(events);
        Box::new(Utt(self.calls.clone()))
    }
}

impl Stt {
    fn hears(&self, ev: SttEvent) {
        self.tap.lock().as_ref().unwrap().send(ev).unwrap();
    }
    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().clone()
    }
}

fn speech(ms: u32) -> Vec<i16> {
    (0..SAMPLE_RATE * ms / 1000)
        .map(|i| {
            ((i as f32 / SAMPLE_RATE as f32 * 200.0 * std::f32::consts::TAU).sin() * 7000.0) as i16
        })
        .collect()
}

fn silence(ms: u32) -> Vec<i16> {
    vec![0; (SAMPLE_RATE * ms / 1000) as usize]
}

struct World {
    platform: FakePlatform,
    model: Arc<ScriptModel>,
    engine: Engine,
    stt: Stt,
}

fn world(replies: &[&str]) -> World {
    let mut scene = Scene::new("Notes", "All Notes");
    scene.add(Role::Button, "New Note");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(replies.iter().copied()));
    let cfg = EngineConfig {
        settle: SettleConfig {
            react_ms: 60,
            quiet_ms: 15,
            max_ms: 400,
            fallback_ms: 30,
        },
        vision: Vision::Off,
        ..EngineConfig::default()
    };
    let engine = Engine::new(
        Arc::new(platform.clone()),
        model.clone(),
        Arc::new(NullOverlay),
        cfg,
    );
    World {
        platform,
        model,
        engine,
        stt: Stt::default(),
    }
}

async fn asked(model: &ScriptModel, n: usize) {
    for _ in 0..400 {
        if model.requests().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "the model was asked {} times, not {n}",
        model.requests().len()
    );
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(40)).await;
}

const REPLY: &str = "click \"New Note\"\ndone \"ok\"\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_starts_on_the_pause_and_acts_on_the_confirmed_words() {
    let w = world(&[REPLY]);
    let (tx, mut events) = mpsc::unbounded_channel();
    let turn = Turn::begin(&w.engine, &w.stt, TurnOpts::default(), Some(tx));
    turn.push(&speech(300));
    settle().await;
    w.stt.hears(SttEvent::Partial("make a note".into()));
    settle().await;
    assert!(
        w.model.requests().is_empty(),
        "nothing starts while they are speaking"
    );

    turn.push(&silence(200));
    // The pause alone starts the model: the key has not been released yet.
    asked(&w.model, 1).await;
    settle().await;
    assert!(
        w.platform.inputs().is_empty(),
        "but nothing acts on unconfirmed words"
    );
    assert_eq!(w.stt.calls(), ["pause"]);

    turn.end();
    settle().await;
    assert_eq!(w.stt.calls(), ["pause", "finish"]);
    assert!(w.platform.inputs().is_empty());
    w.stt.hears(SttEvent::Final("Make a note.".into()));

    let result = turn.result().await;
    assert_eq!(result.ending, Ending::Hit);
    assert_eq!(result.text, "Make a note.");
    let t = result.timing;
    assert!(
        t.speech_end_ms > 0 && t.pause_ms >= t.speech_end_ms,
        "{t:?}"
    );
    assert!(
        t.first_early_ms >= t.pause_ms && t.final_ms >= t.end_ms && t.go_ms >= t.final_ms,
        "{t:?}"
    );
    assert_eq!(t.early_starts, 1);
    let out = result.session.unwrap().await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(w.platform.inputs().len(), 1);
    assert_eq!(
        w.model.requests().len(),
        1,
        "the early request is the one that was used"
    );

    let mut seen = Vec::new();
    while let Ok(ev) = events.try_recv() {
        seen.push(ev);
    }
    assert_eq!(
        seen,
        [
            VoiceEvent::Speech,
            VoiceEvent::Partial("make a note".into()),
            VoiceEvent::Early("make a note".into()),
            VoiceEvent::Final {
                text: "Make a note.".into(),
                ending: Ending::Hit
            },
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn different_final_words_throw_the_early_work_away() {
    let w = world(&[REPLY, REPLY]);
    let turn = Turn::begin(&w.engine, &w.stt, TurnOpts::default(), None);
    turn.push(&speech(300));
    w.stt.hears(SttEvent::Partial("make a not".into()));
    turn.push(&silence(200));
    asked(&w.model, 1).await;
    turn.end();
    w.stt.hears(SttEvent::Final("Make a notebook".into()));
    let result = turn.result().await;
    assert_eq!(result.ending, Ending::Miss);
    let out = result.session.unwrap().await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(w.platform.inputs().len(), 1, "only the real request acted");
    assert_eq!(
        w.platform.snapshots(),
        1,
        "on the screen reading made while they spoke"
    );
    let requests = w.model.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1]
        .messages
        .last()
        .unwrap()
        .text()
        .starts_with("@task Make a notebook\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_that_arrive_after_the_key_is_released_still_get_a_head_start() {
    let w = world(&[REPLY]);
    let turn = Turn::begin(&w.engine, &w.stt, TurnOpts::default(), None);
    turn.push(&speech(300));
    // Released at once: no pause was heard and no text has arrived yet.
    turn.end();
    settle().await;
    assert!(w.model.requests().is_empty());
    w.stt.hears(SttEvent::Partial("make a note".into()));
    asked(&w.model, 1).await;
    assert!(w.platform.inputs().is_empty());
    w.stt.hears(SttEvent::Final("make a note".into()));
    let result = turn.result().await;
    assert_eq!(result.ending, Ending::Hit);
    result.session.unwrap().await.unwrap();
    assert_eq!(w.model.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_early_starts_the_model_is_asked_only_once_the_text_is_final() {
    let w = world(&[REPLY]);
    let opts = TurnOpts {
        speculate: false,
        ..TurnOpts::default()
    };
    let turn = Turn::begin(&w.engine, &w.stt, opts, None);
    turn.push(&speech(300));
    w.stt.hears(SttEvent::Partial("make a note".into()));
    turn.push(&silence(200));
    turn.end();
    settle().await;
    assert!(w.model.requests().is_empty());
    w.stt.hears(SttEvent::Final("make a note".into()));
    let result = turn.result().await;
    assert_eq!(result.ending, Ending::Plain);
    assert_eq!(result.session.unwrap().await.unwrap().status, Status::Done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_or_failed_turn_leaves_nothing_running() {
    let w = world(&[REPLY, REPLY]);
    let turn = Turn::begin(&w.engine, &w.stt, TurnOpts::default(), None);
    turn.push(&speech(300));
    w.stt.hears(SttEvent::Partial("make a note".into()));
    turn.push(&silence(200));
    asked(&w.model, 1).await;
    turn.cancel();
    let result = turn.result().await;
    assert!(result.cancelled && result.session.is_none());
    settle().await;
    assert!(!w.engine.is_running());
    assert!(w.platform.inputs().is_empty());
    assert_eq!(*w.stt.calls().last().unwrap(), "cancel");

    let turn = Turn::begin(&w.engine, &w.stt, TurnOpts::default(), None);
    turn.push(&speech(300));
    w.stt.hears(SttEvent::Partial("make a note".into()));
    turn.push(&silence(200));
    asked(&w.model, 2).await;
    w.stt.hears(SttEvent::Error("the recogniser failed".into()));
    let result = turn.result().await;
    assert_eq!(result.error.as_deref(), Some("the recogniser failed"));
    settle().await;
    assert!(!w.engine.is_running());
    assert!(w.platform.inputs().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silence_starts_nothing() {
    let w = world(&[REPLY]);
    let turn = Turn::begin(&w.engine, &w.stt, TurnOpts::default(), None);
    turn.push(&silence(400));
    turn.end();
    settle().await;
    w.stt.hears(SttEvent::Final(String::new()));
    let result = turn.result().await;
    assert_eq!(result.ending, Ending::Empty);
    assert!(result.session.is_none());
    assert!(w.model.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hands_free_ends_on_a_longer_silence() {
    let w = world(&[REPLY]);
    let turn = Turn::begin(&w.engine, &w.stt, TurnOpts::hands_free(), None);
    turn.push(&speech(300));
    w.stt.hears(SttEvent::Partial("make a note".into()));
    for _ in 0..3 {
        turn.push(&silence(100));
    }
    settle().await;
    assert_eq!(
        w.stt.calls(),
        ["pause"],
        "a short pause does not end the request"
    );
    for _ in 0..4 {
        turn.push(&silence(100));
    }
    settle().await;
    assert_eq!(w.stt.calls(), ["pause", "finish"]);
    // The words have to stay as they are for a moment before the model is asked early.
    tokio::time::sleep(Duration::from_millis(opendive_voice::spec::SETTLE_MS + 40)).await;
    assert_eq!(w.model.requests().len(), 1, "asked before the final text");
    w.stt.hears(SttEvent::Final("make a note".into()));
    let result = turn.result().await;
    assert_eq!(result.ending, Ending::Hit);
    assert_eq!(result.session.unwrap().await.unwrap().status, Status::Done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_spoken_while_a_task_runs_go_to_that_task() {
    let mut scene = Scene::new("Notes", "All Notes");
    scene.add(Role::Button, "New Note");
    let platform = FakePlatform::new(scene);
    // The first reply takes a while, so the task is still running when the user speaks.
    let model =
        Arc::new(ScriptModel::new(["click \"New Note\"\n", "done \"ok\"\n"]).with_timing(250, 0));
    let engine = Engine::new(
        Arc::new(platform.clone()),
        model.clone(),
        Arc::new(NullOverlay),
        EngineConfig {
            vision: Vision::Off,
            ..EngineConfig::default()
        },
    );
    let stt = Stt::default();
    let session = engine.start("make a note");
    tokio::time::sleep(Duration::from_millis(40)).await;

    let turn = Turn::begin(&engine, &stt, TurnOpts::default(), None);
    turn.push(&speech(100));
    stt.hears(SttEvent::Partial("call it groceries".into()));
    turn.end();
    stt.hears(SttEvent::Final("Call it groceries.".into()));
    let result = turn.result().await;
    assert!(result.said && result.session.is_none());
    assert_eq!(session.await.unwrap().status, Status::Done);
    let requests = model.requests();
    assert_eq!(requests.len(), 2, "the running task was not replaced");
    assert!(
        requests[1]
            .messages
            .last()
            .unwrap()
            .text()
            .contains("Call it groceries."),
        "{}",
        requests[1].messages.last().unwrap().text()
    );
}

// ---- Talking over a running task ----

/// A task that clicks, waits, and would click twice more; and how many clicks happened.
fn busy() -> (FakePlatform, Arc<ScriptModel>, Engine) {
    let mut scene = Scene::new("Notes", "All Notes");
    scene.add(Role::Button, "New Note");
    let platform = FakePlatform::new(scene);
    let mut model = ScriptModel::new([
        "click \"New Note\"\nwait 250\nclick \"New Note\"\nclick \"New Note\"\n",
        "done \"ok\"\n",
    ]);
    model.piece_len = 10_000;
    let model = Arc::new(model);
    let engine = Engine::new(
        Arc::new(platform.clone()),
        model.clone(),
        Arc::new(NullOverlay),
        EngineConfig {
            settle: SettleConfig {
                react_ms: 60,
                quiet_ms: 15,
                max_ms: 400,
                fallback_ms: 30,
            },
            vision: Vision::Off,
            ..EngineConfig::default()
        },
    );
    (platform, model, engine)
}

fn clicks(platform: &FakePlatform) -> usize {
    platform
        .inputs()
        .iter()
        .filter(|i| matches!(i, opendive_core::types::Input::Click { .. }))
        .count()
}

async fn clicked(platform: &FakePlatform, n: usize) {
    for _ in 0..400 {
        if clicks(platform) >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{} clicks, not {n}", clicks(platform));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_voice_stops_the_task_acting_and_a_spoken_stop_ends_it() {
    use opendive_core::engine::Heard;
    let (platform, model, engine) = busy();
    let stt = Stt::default();
    let session = engine.start("press it three times");
    clicked(&platform, 1).await;

    // No talk key: the task is paused when a word is recognised, not before.
    let turn = Turn::begin(&engine, &stt, TurnOpts::hands_free(), None);
    turn.push(&speech(200));
    stt.hears(SttEvent::Partial("St".into()));
    // Long enough for the wait to end and the next click to be due.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        clicks(&platform),
        1,
        "nothing ran while the user was speaking"
    );

    stt.hears(SttEvent::Final("Stop.".into()));
    let result = turn.result().await;
    assert_eq!(result.heard, Some(Heard::Stopped));
    assert!(result.said && result.session.is_none());
    assert_eq!(session.await.unwrap().status, Status::Stopped);
    assert_eq!(clicks(&platform), 1);
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sound_that_was_not_words_lets_the_task_carry_on() {
    let (platform, model, engine) = busy();
    let stt = Stt::default();
    let session = engine.start("press it three times");
    clicked(&platform, 1).await;

    // A sound that keeps going (music, a long cough): the task waits to hear what it is.
    let turn = Turn::begin(&engine, &stt, TurnOpts::hands_free(), None);
    turn.push(&speech(600));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(clicks(&platform), 1);
    // The recogniser finds no words in it.
    stt.hears(SttEvent::Final(String::new()));
    let result = turn.result().await;
    assert!(!result.said && result.heard.is_none());

    // The task was let go, and the steps it held ran: nothing was lost and the model was
    // not asked about it.
    assert_eq!(session.await.unwrap().status, Status::Done);
    assert_eq!(clicks(&platform), 3);
    assert_eq!(model.requests().len(), 2);
    assert!(!model.requests()[1]
        .messages
        .last()
        .unwrap()
        .text()
        .contains("skip"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_sound_does_not_even_pause_the_task() {
    let (platform, model, engine) = busy();
    let stt = Stt::default();
    let session = engine.start("press it three times");
    clicked(&platform, 1).await;

    // A key press, a door, a cup put down.
    let turn = Turn::begin(&engine, &stt, TurnOpts::hands_free(), None);
    turn.push(&speech(150));
    turn.push(&silence(100));
    // The task goes on by itself while the turn is still open.
    clicked(&platform, 3).await;
    stt.hears(SttEvent::Final(String::new()));
    let _ = turn.result().await;
    assert_eq!(session.await.unwrap().status, Status::Done);
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_false_start_is_not_a_request() {
    let w = world(&["done \"should never be asked\"\n"]);
    let turn = Turn::begin(&w.engine, &w.stt, TurnOpts::hands_free(), None);
    turn.push(&speech(300));
    w.stt.hears(SttEvent::Partial("Okay, just".into()));
    tokio::time::sleep(Duration::from_millis(30)).await;
    // The speaker pauses: nothing is started on these words.
    turn.push(&silence(400));
    tokio::time::sleep(Duration::from_millis(250)).await;
    turn.push(&silence(2_000));
    w.stt.hears(SttEvent::Final("Okay, just.".into()));
    let result = turn.result().await;
    assert!(result.ignored);
    assert!(result.session.is_none());
    assert_eq!(result.text, "Okay, just.");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!w.engine.is_running());
    assert!(w.model.requests().is_empty(), "no model request was made");
    assert!(w.platform.inputs().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_trails_off_is_given_time_to_go_on() {
    async fn finished_after(words: &str, quiet_ms: u32) -> bool {
        let w = world(&["done \"ok\"\n"]);
        let opts = TurnOpts {
            speculate: false,
            prepare: false,
            ..TurnOpts::hands_free()
        };
        let turn = Turn::begin(&w.engine, &w.stt, opts, None);
        turn.push(&speech(300));
        w.stt.hears(SttEvent::Partial(words.into()));
        tokio::time::sleep(Duration::from_millis(40)).await;
        turn.push(&silence(quiet_ms));
        tokio::time::sleep(Duration::from_millis(40)).await;
        let finished = w.stt.calls().contains(&"finish");
        if finished {
            // An ended request waits only for its words.
            w.stt.hears(SttEvent::Final(String::new()));
        } else {
            turn.cancel();
        }
        let _ = turn.result().await;
        finished
    }
    // A finished request ends after the usual silence.
    assert!(finished_after("Scroll down.", 700).await);
    assert!(finished_after("Open a new tab", 700).await);
    // One that trails off does not: the speaker is thinking.
    for words in [
        "Quite a bit,",
        "Search for",
        "Open Learn, um,",
        "Okay, just",
    ] {
        assert!(!finished_after(words, 700).await, "{words}");
        assert!(!finished_after(words, 1_400).await, "{words}");
        // But not for ever.
        assert!(finished_after(words, 1_800).await, "{words}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_talk_key_pauses_the_task_before_a_word_is_said() {
    use opendive_core::engine::Heard;
    let (platform, model, engine) = busy();
    let stt = Stt::default();
    let session = engine.start("press it three times");
    clicked(&platform, 1).await;

    // The key goes down and nothing has been said yet.
    let turn = Turn::begin(&engine, &stt, TurnOpts::default(), None);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(clicks(&platform), 1, "it waits while the key is held");

    turn.push(&speech(150));
    turn.end();
    stt.hears(SttEvent::Final("Press it only once more.".into()));
    let result = turn.result().await;
    assert_eq!(result.heard, Some(Heard::Told));
    assert_eq!(session.await.unwrap().status, Status::Done);
    let second = model.requests()[1].messages.last().unwrap().text();
    assert!(
        second.contains("@user Press it only once more.\n"),
        "{second}"
    );
    assert_eq!(clicks(&platform), 1, "what was planned before did not run");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_key_press_lets_the_task_carry_on() {
    let (platform, model, engine) = busy();
    let stt = Stt::default();
    let session = engine.start("press it three times");
    clicked(&platform, 1).await;
    let turn = Turn::begin(&engine, &stt, TurnOpts::default(), None);
    tokio::time::sleep(Duration::from_millis(100)).await;
    turn.cancel();
    let result = turn.result().await;
    assert!(result.cancelled);
    assert_eq!(session.await.unwrap().status, Status::Done);
    assert_eq!(model.requests().len(), 2);
}
