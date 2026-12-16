// End-to-end tests of the session loop on the fake desktop with a scripted model.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use opendive_core::engine::{
    Engine, EngineConfig, EngineEvent, Heard, SettleConfig, Status, Vision,
};
use opendive_core::fake::{FakePlatform, Scene, ScriptModel};
use opendive_core::overlay::NullOverlay;
use opendive_core::platform::Platform;
use opendive_core::types::{Flags, Input, Key, Role, UserEventKind};

fn cfg() -> EngineConfig {
    EngineConfig {
        settle: SettleConfig {
            react_ms: 60,
            quiet_ms: 15,
            max_ms: 400,
            fallback_ms: 30,
        },
        appear_timeout_ms: 400,
        user_idle_resume_ms: 120,
        vision: Vision::Off,
        ..EngineConfig::default()
    }
}

fn engine(platform: &FakePlatform, model: &Arc<ScriptModel>, cfg: EngineConfig) -> Engine {
    Engine::new(
        Arc::new(platform.clone()),
        model.clone(),
        Arc::new(NullOverlay),
        cfg,
    )
}

fn last_user_text(model: &ScriptModel, request: usize) -> String {
    model.requests()[request].messages.last().unwrap().text()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_a_batch_in_one_turn() {
    let mut scene = Scene::new("Notes", "All Notes");
    let new = scene.add(Role::Button, "New Note");
    let title = scene.add(Role::TextField, "Title");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new([
        "click \"New Note\"\ntype field \"Title\" \"Groceries\"\ndone \"made it\"\n",
    ]));
    let out = engine(&platform, &model, cfg())
        .start("make a note called Groceries")
        .await
        .unwrap();

    assert_eq!(out.status, Status::Done);
    assert_eq!(out.summary, "made it");
    assert_eq!(out.turns, 1);
    let inputs = platform.inputs();
    assert_eq!(inputs.len(), 3, "{inputs:?}");
    assert!(matches!(&inputs[0], Input::Click { at, .. } if platform.scene().at(*at) == Some(new)));
    assert!(
        matches!(&inputs[1], Input::Click { at, .. } if platform.scene().at(*at) == Some(title))
    );
    assert_eq!(
        inputs[2],
        Input::Text {
            text: "Groceries".into()
        }
    );
    assert_eq!(
        platform.scene().elements[1].value.as_deref(),
        Some("Groceries")
    );

    let first = last_user_text(&model, 0);
    assert!(
        first
            .starts_with("@task make a note called Groceries\n@screen seq=1 os=fake app=\"Notes\""),
        "{first}"
    );
    assert!(first.contains("1 btn \"New Note\" @140,52"), "{first}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chains_through_elements_that_appear_later() {
    let mut scene = Scene::new("Editor", "doc");
    let file = scene.add(Role::MenuBarItem, "File");
    let platform = FakePlatform::with_timing(scene, 40, 0);
    platform.on_input(move |scene, hit| {
        if matches!(hit.input, Input::Click { .. }) && hit.element == Some(file) {
            scene.add(Role::MenuItem, "Export…");
        }
    });
    let model = Arc::new(ScriptModel::new([
        "click \"File\"\nclick \"Export\"\ndone\n",
    ]));
    let out = engine(&platform, &model, cfg())
        .start("export")
        .await
        .unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(out.turns, 1, "both clicks ran from one reply");
    assert_eq!(platform.inputs().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_action_cuts_the_batch_and_is_reported() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Real");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new([
        "click \"Nope\"\nclick 1\n",
        "done \"gave up\"\n",
    ]));
    let out = engine(&platform, &model, cfg()).start("x").await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(out.turns, 2);
    assert!(
        platform.inputs().is_empty(),
        "nothing after the failure may run"
    );
    let second = last_user_text(&model, 1);
    assert!(
        second
            .starts_with("@result\nfail click \"Nope\": nothing named \"Nope\" on screen\n@screen"),
        "{second}"
    );
    assert!(
        second.contains(" same\n"),
        "nothing changed, so the observation is one line: {second}"
    );
    // The assistant message holds only what was actually consumed.
    assert_eq!(model.requests()[1].messages[1].text(), "click \"Nope\"\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn never_types_into_a_password_field() {
    let mut scene = Scene::new("Safari", "Sign in");
    let pw = scene.add(Role::TextField, "Password");
    scene.get_mut(pw).unwrap().flags = Flags::default().with(Flags::SECURE);
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["type 1 \"hunter2\" enter\n", "done\n"]));
    let out = engine(&platform, &model, cfg())
        .start("log in")
        .await
        .unwrap();
    assert_eq!(out.status, Status::Done);
    assert!(platform.inputs().is_empty());
    assert!(last_user_text(&model, 1).contains("blocked: this is a password field"));
    assert!(!last_user_text(&model, 0).contains("hunter2"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sending_waits_for_review_and_respects_the_answer() {
    for approve in [false, true] {
        let mut scene = Scene::new("Mail", "New Message");
        scene.add(Role::Button, "Send");
        let platform = FakePlatform::new(scene);
        let model = Arc::new(ScriptModel::new(["click \"Send\"\n", "done\n"]));
        let eng = engine(
            &platform,
            &model,
            EngineConfig {
                review_seconds: 30,
                ..cfg()
            },
        );
        let mut events = eng.subscribe();
        let handle = eng.start("send it");
        let answer = eng.clone();
        tokio::spawn(async move {
            while let Ok(ev) = events.recv().await {
                if let EngineEvent::Review { prompt, seconds } = ev {
                    assert!(prompt.contains("Send"));
                    assert_eq!(seconds, 30);
                    // A person takes a moment to read the prompt.
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    answer.review(approve);
                    break;
                }
            }
        });
        let out = handle.await.unwrap();
        assert_eq!(out.status, Status::Done);
        assert_eq!(platform.inputs().len(), if approve { 1 } else { 0 });
        let second = last_user_text(&model, 1);
        if approve {
            assert!(
                second.starts_with("@result\nok click \"Send\"\n"),
                "{second}"
            );
        } else {
            assert!(second.contains("the user declined this step"), "{second}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_user_always_wins() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click 1\n", "done\n"]).with_timing(40, 0));
    let eng = engine(&platform, &model, cfg());
    let handle = eng.start("go");
    // The user clicks while the model is thinking, just before the action would run.
    tokio::time::sleep(Duration::from_millis(25)).await;
    platform.user(UserEventKind::MouseDown);
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert!(
        platform.inputs().is_empty(),
        "the agent must not act while the user is active"
    );
    assert!(
        last_user_text(&model, 1).contains("skip ")
            && last_user_text(&model, 1).contains("the user used the mouse or keyboard")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_mouse_nudge_is_not_a_takeover() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click 1\ndone\n"]).with_timing(40, 0));
    let eng = engine(&platform, &model, cfg());
    let handle = eng.start("go");
    tokio::time::sleep(Duration::from_millis(25)).await;
    platform.user(UserEventKind::MouseMove);
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(platform.inputs().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn escape_twice_stops_at_once() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click 1\nclick 1\nclick 1\n"]).with_timing(2_000, 0));
    let eng = engine(&platform, &model, cfg());
    let handle = eng.start("go");
    tokio::time::sleep(Duration::from_millis(40)).await;
    platform.user(UserEventKind::KeyDown { escape: true });
    platform.user(UserEventKind::KeyDown { escape: true });
    let out = tokio::time::timeout(Duration::from_millis(500), handle)
        .await
        .expect("stops well before the model replies")
        .unwrap();
    assert_eq!(out.status, Status::Stopped);
    assert!(platform.inputs().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_action_runs_while_the_reply_is_still_streaming() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    let platform = FakePlatform::new(scene);
    // 8 characters every 15 ms: the first line completes after one piece, the reply takes about 300 ms.
    let mut script = String::from("click 1\n");
    for _ in 0..12 {
        script.push_str("key down\n");
    }
    script.push_str("done\n");
    let mut model = ScriptModel::new([script]).with_timing(20, 15);
    model.piece_len = 8;
    let model = Arc::new(model);
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();
    let out = eng.start("go").await.unwrap();
    assert_eq!(out.status, Status::Done);
    let mut timing = None;
    while let Ok(ev) = events.try_recv() {
        if let EngineEvent::Turn(t) = ev {
            timing = Some(t);
        }
    }
    let t = timing.unwrap();
    assert_eq!(t.actions, 14);
    assert!(
        t.first_action_ms < 60.0,
        "first action started at {} ms",
        t.first_action_ms
    );
    assert!(
        t.turn_ms > t.first_action_ms * 3.0,
        "the turn went on for {} ms",
        t.turn_ms
    );
    assert!(matches!(
        platform.inputs()[1],
        Input::KeyPress { key: Key::Down, .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn later_observations_are_deltas_and_user_messages_arrive() {
    let mut scene = Scene::new("App", "w");
    let add = scene.add(Role::Button, "Add row");
    for i in 0..12 {
        scene.add(Role::Row, &format!("row {i}"));
    }
    let platform = FakePlatform::new(scene);
    platform.on_input(move |scene, hit| {
        if hit.element == Some(add) {
            scene.add(Role::Row, "fresh row");
        }
    });
    let model = Arc::new(ScriptModel::new([
        "click 1\nask \"which colour?\"\n",
        "done \"blue it is\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();
    let handle = eng.start("add a row");
    let answer = eng.clone();
    tokio::spawn(async move {
        while let Ok(ev) = events.recv().await {
            if matches!(&ev, EngineEvent::Say { text, .. } if text == "which colour?") {
                answer.say("blue");
                break;
            }
        }
    });
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    let second = last_user_text(&model, 1);
    assert!(second.contains("@user blue\n"), "{second}");
    assert!(
        second.contains(" delta\n+ 14 row \"fresh row\""),
        "{second}"
    );
    assert!(
        !second.contains("row 3"),
        "unchanged rows are not repeated: {second}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_error_ends_the_session_with_the_reason() {
    struct Broken;
    #[async_trait::async_trait]
    impl opendive_core::model::ModelProvider for Broken {
        fn id(&self) -> String {
            "broken".into()
        }
        fn supports_vision(&self) -> bool {
            false
        }
        async fn stream(
            &self,
            _req: opendive_core::model::ModelRequest,
            _out: tokio::sync::mpsc::UnboundedSender<String>,
            _cancel: tokio_util::sync::CancellationToken,
        ) -> opendive_core::Result<opendive_core::model::ModelStats> {
            Err(opendive_core::Error::Model("401 invalid key".into()))
        }
    }
    let platform = FakePlatform::new(Scene::new("App", "w"));
    let eng = Engine::new(
        Arc::new(platform),
        Arc::new(Broken),
        Arc::new(NullOverlay),
        cfg(),
    );
    let out = eng.start("x").await.unwrap();
    assert_eq!(out.status, Status::Failed);
    assert!(out.summary.contains("401 invalid key"), "{}", out.summary);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_yes_never_approves_the_next_review() {
    let mut scene = Scene::new("Mail", "New Message");
    scene.add(Role::Button, "Send");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click \"Send\"\n", "done\n"]));
    let eng = engine(
        &platform,
        &model,
        EngineConfig {
            review_seconds: 30,
            ..cfg()
        },
    );
    let mut events = eng.subscribe();
    // A yes left over from an earlier prompt, queued before this review opens, and one that
    // arrives the instant it opens.
    eng.review(true);
    let handle = eng.start("send it");
    eng.review(true);
    let answer = eng.clone();
    tokio::spawn(async move {
        while let Ok(ev) = events.recv().await {
            if matches!(ev, EngineEvent::Review { .. }) {
                answer.review(true);
                tokio::time::sleep(Duration::from_millis(450)).await;
                answer.review(false);
                break;
            }
        }
    });
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert!(
        platform.inputs().is_empty(),
        "only the considered answer (no) may count"
    );
}

/// Wait until the scripted model has been asked `n` times.
async fn asked(model: &ScriptModel, n: usize) {
    for _ in 0..200 {
        if model.requests().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the model was never asked");
}

/// Change the scene and wait until the screen watch has reported it. The report comes from
/// another thread a moment later, and how much later depends on the machine, so a fixed wait
/// is not enough. This watch is registered after the engine's own, so it is told after it.
async fn edit_and_be_told(platform: &FakePlatform, change: impl FnOnce(&mut Scene)) {
    let told = Arc::new(AtomicBool::new(false));
    let flag = told.clone();
    let _watch = platform
        .watch_screen(Arc::new(move |_| flag.store(true, Ordering::SeqCst)))
        .unwrap();
    platform.edit(change);
    for _ in 0..1000 {
        if told.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the screen change was never reported");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_asks_the_model_at_once_but_acts_only_when_released() {
    let mut scene = Scene::new("Notes", "All Notes");
    scene.add(Role::Button, "New Note");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click \"New Note\"\ndone \"ok\"\n"]));
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();
    let (handle, hold) = eng.start_held("make a note");

    // The model is asked while the request is still unconfirmed...
    asked(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    // ...and its reply has long arrived, but nothing ran and nothing was shown.
    assert!(platform.inputs().is_empty());
    assert!(events.try_recv().is_err(), "a held session reports nothing");
    assert!(!handle.is_finished());

    let released = std::time::Instant::now();
    hold.release();
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(platform.inputs().len(), 1);
    assert_eq!(model.requests().len(), 1, "the early reply is the one used");
    assert!(
        released.elapsed() < Duration::from_millis(400),
        "acting after the release took {:?}",
        released.elapsed()
    );

    // Everything it kept back is reported in order, starting with the request itself.
    let mut said = None;
    let mut acted = false;
    let mut finished = false;
    while let Ok(ev) = events.try_recv() {
        match ev {
            EngineEvent::Say { text, .. } if said.is_none() => {
                assert!(!acted, "the request is shown before the first action");
                said = Some(text);
            }
            EngineEvent::Action { ok, .. } => acted = ok,
            EngineEvent::Finished(_) => finished = true,
            _ => {}
        }
    }
    assert_eq!(said.as_deref(), Some("make a note"));
    assert!(acted && finished);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_that_is_cancelled_never_shows_or_does_anything() {
    let mut scene = Scene::new("Notes", "All Notes");
    scene.add(Role::Button, "New Note");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click \"New Note\"\ndone \"ok\"\n"]));
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();
    let (handle, hold) = eng.start_held("make a not");
    asked(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    hold.cancel();
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Stopped);
    assert!(platform.inputs().is_empty());
    assert!(
        events.try_recv().is_err(),
        "a cancelled guess leaves no trace"
    );
    assert!(!eng.is_running());

    // Dropping the handle does the same.
    let model = Arc::new(ScriptModel::new(["click \"New Note\"\ndone \"ok\"\n"]));
    let eng = engine(&platform, &model, cfg());
    let (handle, hold) = eng.start_held("make a note");
    asked(&model, 1).await;
    drop(hold);
    assert_eq!(handle.await.unwrap().status, Status::Stopped);
    assert!(platform.inputs().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_key_that_ends_a_spoken_request_is_not_the_user_taking_control() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click 1\ndone\n"]));
    let eng = engine(&platform, &model, cfg());
    let (handle, hold) = eng.start_held("go");
    asked(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    // The key press that ends the recording arrives around the release, on either side of it.
    platform.user(UserEventKind::KeyDown { escape: false });
    hold.release();
    platform.user(UserEventKind::KeyDown { escape: false });
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(platform.inputs().len(), 1, "the action ran without a pause");
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_the_release_the_user_still_wins() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    scene.add(Role::Button, "More");
    let platform = FakePlatform::new(scene);
    // The second action comes 300 ms after the first.
    let mut model = ScriptModel::new(["click 1\nclick 2\n", "done\n"]).with_timing(0, 300);
    model.piece_len = 8;
    let model = Arc::new(model);
    let eng = engine(&platform, &model, cfg());
    let (handle, hold) = eng.start_held("go");
    asked(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    hold.release();
    // Well after the grace period, just before the second action, the user clicks.
    tokio::time::sleep(Duration::from_millis(230)).await;
    platform.user(UserEventKind::MouseDown);
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(platform.inputs().len(), 1, "the second action must not run");
    assert!(
        last_user_text(&model, 1).contains("skip ")
            && last_user_text(&model, 1).contains("the user used the mouse or keyboard")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prepared_session_reads_the_screen_once_and_takes_its_words_later() {
    let mut scene = Scene::new("Notes", "All Notes");
    scene.add(Role::Button, "New Note");
    scene.add(Role::Button, "Trash");
    let platform = FakePlatform::new(scene);
    // Each reply takes a while, so the words can change while the model is answering.
    let model = Arc::new(
        ScriptModel::new([
            "click \"Trash\"\ndone\n",
            "click \"New Note\"\ndone \"ok\"\n",
        ])
        .with_timing(150, 0),
    );
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();

    // Prepared the moment the user starts speaking: the screen is read, nothing is asked.
    let (handle, hold) = eng.prepare();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(platform.snapshots(), 1);
    assert!(model.requests().is_empty());
    assert!(!eng.is_running(), "a held session is not a running task");

    // First words, then better ones while the model is still answering the first.
    assert!(hold.task("empty the trash"));
    asked(&model, 1).await;
    assert!(hold.task("make a note"));
    asked(&model, 2).await;
    let second = last_user_text(&model, 1);
    assert!(
        second.starts_with("@task make a note\n@screen seq="),
        "{second}"
    );
    assert!(
        second.contains("btn \"New Note\""),
        "a full listing again: {second}"
    );
    assert_eq!(platform.snapshots(), 1, "the same reading serves both");
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert!(platform.inputs().is_empty());
    assert!(events.try_recv().is_err());

    hold.release();
    assert!(!hold.task("too late"), "released words cannot be changed");
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    let inputs = platform.inputs();
    assert_eq!(inputs.len(), 1, "only the last words were acted on");
    assert!(matches!(&inputs[0], Input::Click { at, .. } if platform.scene().at(*at).is_some()));
    assert_eq!(model.requests().len(), 2);
    assert!(
        out.total_ms < 200,
        "its time is counted from the release: {}",
        out.total_ms
    );

    // What it shows is the request it carried out, never the words it dropped.
    let mut said = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let EngineEvent::Say {
            who: opendive_core::engine::Who::User,
            text,
        } = ev
        {
            said.push(text);
        }
    }
    assert_eq!(said, ["make a note"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawn_words_stop_the_model_and_words_given_with_the_release_are_used() {
    let mut scene = Scene::new("Notes", "All Notes");
    scene.add(Role::Button, "New Note");
    let platform = FakePlatform::new(scene);
    let mut model = ScriptModel::new([
        "click \"New Note\"\nclick \"New Note\"\nclick \"New Note\"\ndone\n",
        "click \"New Note\"\ndone \"ok\"\n",
    ])
    .with_timing(10, 40);
    model.piece_len = 8;
    let model = Arc::new(model);
    let eng = engine(&platform, &model, cfg());
    let (handle, hold) = eng.start_held("make three notes");
    asked(&model, 1).await;
    // The speaker went on: these words are no longer the request.
    assert!(hold.park());
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        model.requests().len(),
        1,
        "nothing is asked while there are no words"
    );
    assert!(platform.inputs().is_empty());

    // The final words arrive and are confirmed in the same moment.
    hold.task("make a note");
    hold.release();
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(out.summary, "ok");
    assert_eq!(platform.inputs().len(), 1);
    assert!(last_user_text(&model, 1).starts_with("@task make a note\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_words_after_the_screen_changed_get_a_new_reading() {
    let mut scene = Scene::new("Notes", "All Notes");
    scene.add(Role::Button, "New Note");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new([
        "done\n",
        "click \"Saved\"\ndone \"ok\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    let (handle, hold) = eng.start_held("open the saved list");
    asked(&model, 1).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    edit_and_be_told(&platform, |scene| {
        scene.add(Role::Button, "Saved");
    })
    .await;
    hold.task("open the saved list now");
    asked(&model, 2).await;
    let seen = last_user_text(&model, 1);
    assert!(seen.contains("\"Saved\""), "{seen}");
    assert_eq!(platform.snapshots(), 2);
    hold.release();
    assert_eq!(handle.await.unwrap().status, Status::Done);
    assert_eq!(platform.inputs().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prepared_session_that_is_never_given_words_ends_silently() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click 1\ndone\n"]));
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();
    let (handle, hold) = eng.prepare();
    tokio::time::sleep(Duration::from_millis(40)).await;
    drop(hold);
    assert_eq!(handle.await.unwrap().status, Status::Stopped);
    assert!(model.requests().is_empty());
    assert!(platform.inputs().is_empty());
    assert!(events.try_recv().is_err());
    // And an ordinary task still starts normally afterwards.
    let out = eng.start("go").await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(platform.inputs().len(), 1);
}

// ---- Pictures, what came before, and going in circles ----

/// The pictures in a request to the model, newest message last.
fn pictures(model: &ScriptModel, request: usize) -> usize {
    model.requests()[request]
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter(|p| !matches!(p, opendive_core::model::Part::Text(_)))
        .count()
}

fn seeing(replies: &[&str]) -> Arc<ScriptModel> {
    let mut model = ScriptModel::new(replies.iter().copied());
    model.vision = true;
    Arc::new(model)
}

fn auto_vision() -> EngineConfig {
    EngineConfig {
        vision: Vision::Auto,
        ..cfg()
    }
}

/// Stands in for a picture with something in it: large enough not to count as a flat colour.
fn some_pixels() -> Vec<u8> {
    vec![0x5A; 60_000]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_starts_with_a_small_picture_of_what_the_listing_cannot_describe() {
    let mut scene = Scene::new("Camera", "Camera");
    scene.add(Role::Button, "Take Photo");
    scene.add(Role::Button, "Effects");
    scene.add(Role::Button, "Flip");
    scene.add(Role::Button, "Timer");
    scene.add(Role::Button, "Share");
    let platform = FakePlatform::new(scene);
    platform.set_pixels(some_pixels(), 768, 600);
    let model = seeing(&["click \"Flip\"\n", "done \"two fingers\"\n"]);
    let eng = engine(&platform, &model, auto_vision());
    let out = eng.start("how many fingers am I holding up").await.unwrap();
    assert_eq!(out.status, Status::Done);

    // One picture was taken: small, and of a part of the window, not of the whole display.
    let shots = platform.shots();
    assert_eq!(shots.len(), 1, "{shots:?}");
    assert_eq!(shots[0].max_side, 768);
    let part = shots[0].region.expect("a part of the screen");
    assert!(part.w < 1440 && part.h < 900, "{part:?}");
    let first = last_user_text(&model, 0);
    assert!(first.contains("@image "), "{first}");
    assert!(first.contains(" part="), "{first}");
    assert_eq!(pictures(&model, 0), 1);

    // The second turn is in the same window: no new picture is taken, and the one it has is
    // still in what the model is sent, so what it saw is not forgotten.
    assert_eq!(pictures(&model, 1), 1);
    assert!(!last_user_text(&model, 1).contains("@image"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_window_coming_to_the_front_brings_a_new_picture() {
    let mut scene = Scene::new("Finder", "Desktop");
    let open = scene.add(Role::Button, "Open Camera");
    for name in ["One", "Two", "Three", "Four"] {
        scene.add(Role::Button, name);
    }
    let platform = FakePlatform::new(scene);
    platform.set_pixels(some_pixels(), 768, 600);
    platform.on_input(move |scene, hit| {
        if hit.element == Some(open) {
            scene.app = "Camera".into();
            scene.window = "Camera".into();
        }
    });
    let model = seeing(&["click \"Open Camera\"\n", "done \"three\"\n"]);
    let eng = engine(&platform, &model, auto_vision());
    assert_eq!(
        eng.start("count the fingers").await.unwrap().status,
        Status::Done
    );
    assert_eq!(platform.shots().len(), 2);
    // Only the newest picture is kept.
    assert_eq!(pictures(&model, 1), 1);
    assert!(last_user_text(&model, 1).contains("@image "));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_desktop_without_pixels_or_a_text_only_model_gets_no_glance() {
    let scene = || {
        let mut scene = Scene::new("App", "w");
        for name in ["a", "b", "c", "d", "e"] {
            scene.add(Role::Button, name);
        }
        scene
    };
    // No pixels (the practice desktop).
    let platform = FakePlatform::new(scene());
    let model = seeing(&["done\n"]);
    engine(&platform, &model, auto_vision())
        .start("x")
        .await
        .unwrap();
    assert!(platform.shots().is_empty());
    assert_eq!(pictures(&model, 0), 0);

    // Pixels, but a model that cannot read pictures.
    let platform = FakePlatform::new(scene());
    platform.set_pixels(some_pixels(), 768, 600);
    let model = Arc::new(ScriptModel::new(["done\n"]));
    engine(&platform, &model, auto_vision())
        .start("x")
        .await
        .unwrap();
    assert!(platform.shots().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_request_is_told_what_was_done_just_before() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new([
        "click \"Go\"\ndone \"opened the course page\"\n",
        "done \"opened the other one\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    eng.start("open the course page").await.unwrap();
    eng.start("now the other one").await.unwrap();
    let first = last_user_text(&model, 0);
    assert!(first.starts_with("@task open the course page\n"), "{first}");
    let second = last_user_text(&model, 1);
    assert!(
        second.starts_with(
            "@before open the course page => done: opened the course page\n@task now the other one\n"
        ),
        "{second}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_lines_with_nothing_changing_are_called_out_and_then_stopped() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Dead button");
    scene.add(Role::Button, "Other");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["click \"Dead button\"\n"; 8]));
    let eng = engine(&platform, &model, cfg());
    let out = eng.start("press it").await.unwrap();
    assert_eq!(out.status, Status::Failed);
    assert!(out.summary.starts_with("stuck:"), "{}", out.summary);
    // Asked four times, not eight; told after the second identical reply.
    assert_eq!(model.requests().len(), 4);
    assert!(!last_user_text(&model, 1).contains("@stuck"));
    assert!(last_user_text(&model, 2).contains("@stuck "));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_lines_are_fine_while_the_screen_keeps_changing() {
    let mut scene = Scene::new("App", "w");
    let add = scene.add(Role::Button, "Add row");
    scene.add(Role::Button, "Other");
    let platform = FakePlatform::new(scene);
    platform.on_input(move |scene, hit| {
        if hit.element == Some(add) {
            scene.add(Role::Row, "row");
        }
    });
    let model = Arc::new(ScriptModel::new([
        "click \"Add row\"\n",
        "click \"Add row\"\n",
        "click \"Add row\"\n",
        "click \"Add row\"\n",
        "click \"Add row\"\n",
        "done \"five rows\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    let out = eng.start("add five rows").await.unwrap();
    assert_eq!(out.status, Status::Done, "{}", out.summary);
    assert_eq!(platform.scene().elements.len(), 7);
}

// ---- Being interrupted ----

fn clicks(platform: &FakePlatform) -> usize {
    platform
        .inputs()
        .iter()
        .filter(|i| matches!(i, Input::Click { .. }))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steps_planned_before_the_user_spoke_do_not_run() {
    let mut scene = Scene::new("App", "w");
    let first = scene.add(Role::Button, "First");
    scene.add(Role::Button, "Second");
    scene.add(Role::Button, "Third");
    let platform = FakePlatform::new(scene);
    // The whole reply arrives in one piece, so all three lines are ready to run at once.
    let mut model = ScriptModel::new([
        "click \"First\"\nclick \"Second\"\nclick \"Third\"\n",
        "done \"went the other way\"\n",
    ]);
    model.piece_len = 10_000;
    let model = Arc::new(model);
    let eng = engine(&platform, &model, cfg());
    // The user speaks while the first click is being carried out.
    let speaker = eng.clone();
    platform.on_input(move |_, hit| {
        if hit.element == Some(first) {
            speaker.heard("actually, do something else");
        }
    });
    let out = eng.start("press all three").await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(clicks(&platform), 1, "only the step under way ran");
    let second = last_user_text(&model, 1);
    assert!(
        second.contains("@user actually, do something else\n"),
        "{second}"
    );
    // Not a failure, and nothing the model could read as "paused".
    assert!(
        second.contains("skip click \"Second\": the user spoke first"),
        "{second}"
    );
    assert!(!second.contains("fail "), "{second}");
    assert!(!second.contains("pause"), "{second}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_that_brings_no_words_changes_nothing() {
    let mut scene = Scene::new("App", "w");
    let first = scene.add(Role::Button, "First");
    scene.add(Role::Button, "Second");
    let platform = FakePlatform::new(scene);
    let mut model = ScriptModel::new(["click \"First\"\nclick \"Second\"\ndone \"both\"\n"]);
    model.piece_len = 10_000;
    let model = Arc::new(model);
    let eng = engine(&platform, &model, cfg());
    // A noise is heard while the first click is being carried out.
    let ear = eng.clone();
    platform.on_input(move |_, hit| {
        if hit.element == Some(first) {
            ear.pause();
        }
    });
    let session = eng.start("press both");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(clicks(&platform), 1, "it waits while there may be a voice");
    // It was nothing.
    assert_eq!(eng.heard(""), Heard::Nothing);
    let out = session.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(clicks(&platform), 2, "the step that was held ran");
    // The model was never asked again, and never told of a pause.
    assert_eq!(model.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thinking_sounds_and_false_starts_are_neither_orders_nor_answers() {
    let platform = FakePlatform::new({
        let mut scene = Scene::new("App", "w");
        scene.add(Role::Button, "First");
        scene
    });
    let model = Arc::new(ScriptModel::new([
        "click \"First\"\nwait 300\nask \"which account?\"\n",
        "done \"ok\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();
    let session = eng.start("log in");
    // While it works: a sound, a start that went nowhere, what noise is transcribed as.
    tokio::time::sleep(Duration::from_millis(100)).await;
    for text in ["Hmm.", "Okay, just.", "Thank you."] {
        assert_eq!(eng.heard(text), Heard::Nothing, "{text}");
    }
    // Once it has asked: a sound is still nothing, a short word is the answer.
    while let Ok(ev) = events.recv().await {
        if matches!(&ev, EngineEvent::Say { text, .. } if text.contains("which account")) {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(eng.heard("Um."), Heard::Nothing);
    assert_eq!(eng.heard("Okay, the first."), Heard::Told);
    assert_eq!(session.await.unwrap().status, Status::Done);
    let second = last_user_text(&model, 1);
    assert!(second.contains("@user Okay, the first."), "{second}");
    assert!(!second.contains("Hmm"), "{second}");
    assert!(!second.contains("Thank you"), "{second}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_spoken_stop_ends_it_and_a_spoken_yes_or_no_answers_its_question() {
    let scene = || {
        let mut scene = Scene::new("App", "w");
        scene.add(Role::Button, "Go");
        scene.add(Role::Button, "Other");
        scene
    };
    let waiting = |events: &mut tokio::sync::broadcast::Receiver<EngineEvent>,
                   what: &'static str| {
        let mut events = events.resubscribe();
        async move {
            while let Ok(ev) = events.recv().await {
                match (&ev, what) {
                    (EngineEvent::Review { .. }, "review") => return,
                    (EngineEvent::Say { .. }, "ask") => return,
                    _ => {}
                }
            }
        }
    };

    // Nothing running: words do nothing here.
    let platform = FakePlatform::new(scene());
    let model = Arc::new(ScriptModel::new(["done\n"]));
    let eng = engine(&platform, &model, cfg());
    assert_eq!(eng.heard("stop"), Heard::Nothing);

    // "Stop." while it waits for an answer.
    let model = Arc::new(ScriptModel::new(["ask \"which one?\"\n", "done\n"]));
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();
    let handle = eng.start("x");
    waiting(&mut events, "ask").await;
    assert_eq!(eng.heard(" Stop. "), Heard::Stopped);
    assert_eq!(handle.await.unwrap().status, Status::Stopped);

    // A sentence with "stop" in it is a direction, not the end.
    let model = Arc::new(ScriptModel::new(["ask \"which one?\"\n", "done \"ok\"\n"]));
    let eng = engine(&platform, &model, cfg());
    let mut events = eng.subscribe();
    let handle = eng.start("x");
    waiting(&mut events, "ask").await;
    assert_eq!(eng.heard("Stop the timer first."), Heard::Told);
    assert_eq!(handle.await.unwrap().status, Status::Done);
    assert!(last_user_text(&model, 1).contains("@user Stop the timer first.\n"));

    // A question that waits for a yes: "Yeah, go ahead." approves it, even after a pause.
    for (said, expect, clicked) in [
        ("Yeah.", Heard::Approved, 1),
        ("No.", Heard::Declined, 0),
        ("Use the other button instead", Heard::Told, 0),
    ] {
        let platform = FakePlatform::new(scene());
        let model = Arc::new(ScriptModel::new([
            "confirm \"press Go?\"\nclick \"Go\"\n",
            "done \"finished\"\n",
            "done \"finished\"\n",
        ]));
        let eng = engine(&platform, &model, cfg());
        let mut events = eng.subscribe();
        let handle = eng.start("x");
        waiting(&mut events, "review").await;
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        eng.pause();
        assert_eq!(eng.heard(said), expect, "{said}");
        assert_eq!(handle.await.unwrap().status, Status::Done, "{said}");
        assert_eq!(clicks(&platform), clicked, "{said}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_wait_ends_when_the_user_speaks() {
    let mut scene = Scene::new("App", "w");
    scene.add(Role::Button, "Go");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new([
        "waitfor \"never shown\" 20000\n",
        "done \"moved on\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    let handle = eng.start("wait for it");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let t = std::time::Instant::now();
    assert_eq!(eng.heard("forget that"), opendive_core::engine::Heard::Told);
    let out = handle.await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert!(t.elapsed().as_millis() < 2_000, "{:?}", t.elapsed());
    assert!(last_user_text(&model, 1).contains("@user forget that\n"));
}

// ---- Doing again what worked before ----

use opendive_core::habit::{Habit, HabitStore, MemoryHabits};

fn notes() -> FakePlatform {
    let mut scene = Scene::new("Notes", "All Notes");
    let new = scene.add(Role::Button, "New Note");
    scene.add(Role::Row, "Ideas");
    let platform = FakePlatform::new(scene);
    platform.on_input(move |scene, hit| {
        if hit.element == Some(new) && !scene.elements.iter().any(|e| e.label == "Title") {
            scene.add(Role::TextField, "Title");
        }
    });
    platform
}

fn remembering(
    platform: &FakePlatform,
    model: &Arc<ScriptModel>,
    store: &Arc<MemoryHabits>,
    cfg: EngineConfig,
) -> Engine {
    let eng = engine(platform, model, cfg);
    eng.remember_in(store.clone());
    eng
}

const MAKE_NOTE: &str = "click 1\ntype field \"Title\" \"Groceries\"\ndone \"made it\"\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_done_before_on_the_same_screen_runs_without_asking_the_model() {
    let store = Arc::new(MemoryHabits::new());

    // The first time, the model is asked.
    let platform = notes();
    let model = Arc::new(ScriptModel::new([MAKE_NOTE]));
    let out = remembering(&platform, &model, &store, cfg())
        .start("Make a note called Groceries")
        .await
        .unwrap();
    assert_eq!((out.status, out.turns), (Status::Done, 1));
    let habit = store
        .find("make a note called groceries")
        .expect("it was learned");
    // The id became the name it stood for.
    assert_eq!(
        habit.lines,
        [
            "click btn \"New Note\"",
            "type field \"Title\" \"Groceries\"",
            "done \"made it\""
        ]
    );
    assert_eq!(habit.launch, 0, "none of it can run from just any screen");

    // The second time, on the same screen, said a little differently: no model at all.
    let platform = notes();
    let model = Arc::new(ScriptModel::new(Vec::<String>::new()));
    let eng = remembering(&platform, &model, &store, cfg());
    let mut events = eng.subscribe();
    let out = eng.start("make a note called groceries.").await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(out.summary, "made it");
    assert_eq!(out.turns, 0);
    assert!(model.requests().is_empty(), "the model was not asked");
    let title = platform
        .scene()
        .elements
        .iter()
        .find(|e| e.label == "Title")
        .and_then(|e| e.value.clone());
    assert_eq!(title.as_deref(), Some("Groceries"));
    let mut said_so = false;
    while let Ok(ev) = events.try_recv() {
        said_so |= matches!(&ev, EngineEvent::Note(n) if n.starts_with("done before"));
    }
    assert!(said_so, "the user is told it came from memory");
    assert_eq!(store.find("make a note called groceries").unwrap().uses, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_another_screen_the_model_is_asked_as_usual() {
    let store = Arc::new(MemoryHabits::new());
    let platform = notes();
    let model = Arc::new(ScriptModel::new([MAKE_NOTE]));
    remembering(&platform, &model, &store, cfg())
        .start("make a note called Groceries")
        .await
        .unwrap();

    // The same words, but there is one more note in the list now.
    let platform = notes();
    platform.edit(|scene| {
        scene.add(Role::Row, "Shopping");
    });
    let model = Arc::new(ScriptModel::new(["done \"nothing to do\"\n"]));
    let out = remembering(&platform, &model, &store, cfg())
        .start("make a note called Groceries")
        .await
        .unwrap();
    assert_eq!((out.status, out.turns), (Status::Done, 1));
    assert_eq!(model.requests().len(), 1);
    assert!(platform.inputs().is_empty(), "nothing ran from memory");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_things_runs_from_memory_on_any_screen_and_then_the_model_takes_over() {
    let store = Arc::new(MemoryHabits::new());
    let first = "open \"Safari\"\nkey cmd+l\ntype \"learn.example.edu\" enter\n";

    let platform = notes();
    let model = Arc::new(ScriptModel::new([
        first,
        "done \"the course page is open\"\n",
    ]));
    let out = remembering(&platform, &model, &store, cfg())
        .start("open my course page")
        .await
        .unwrap();
    assert_eq!((out.status, out.turns), (Status::Done, 2));
    let habit = store.find("open my course page").unwrap();
    assert_eq!(habit.lines.len(), 3, "only the first reply is kept");
    assert_eq!(habit.launch, 3);

    // Later, from a different screen: the three steps run at once, then the model looks.
    let mut scene = Scene::new("Mail", "Inbox");
    scene.add(Role::Button, "Compose");
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new(["done \"the course page is open\"\n"]));
    let out = remembering(&platform, &model, &store, cfg())
        .start("Open my course page")
        .await
        .unwrap();
    assert_eq!((out.status, out.turns), (Status::Done, 1));
    assert_eq!(platform.opened(), ["Safari"]);
    assert_eq!(model.requests().len(), 1);
    let asked = &model.requests()[0];
    // The model is shown what was done for it and the screen as it is now.
    assert_eq!(asked.messages.len(), 3);
    assert!(asked.messages[1].text().starts_with("open \"Safari\"\n"));
    let last = asked.messages[2].text();
    assert!(last.contains("ok open \"Safari\"\n"), "{last}");
    assert!(last.contains("app=\"Safari\""), "{last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_habit_whose_step_fails_is_dropped_and_the_model_takes_over() {
    let store = Arc::new(MemoryHabits::new());
    store.save(Habit {
        key: "open the report".into(),
        lines: vec![
            "open \"Pages\"".into(),
            "waitfor \"Nothing like this\" 150".into(),
        ],
        launch: 2,
        screen: 0,
        uses: 4,
    });
    let platform = notes();
    let model = Arc::new(ScriptModel::new(["done \"opened it another way\"\n"]));
    let out = remembering(&platform, &model, &store, cfg())
        .start("open the report")
        .await
        .unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(model.requests().len(), 1);
    assert!(model.requests()[0]
        .messages
        .last()
        .unwrap()
        .text()
        .contains("fail waitfor"));
    assert!(
        store.find("open the report").is_none(),
        "it is not tried again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_learned_when_the_user_stepped_in_or_pointed_at_something() {
    let store = Arc::new(MemoryHabits::new());

    // The user changed its direction half way.
    let platform = notes();
    let model = Arc::new(ScriptModel::new([
        "click 1\nask \"what should it be called?\"\n",
        "done \"ok\"\n",
    ]));
    let eng = remembering(&platform, &model, &store, cfg());
    let mut events = eng.subscribe();
    let handle = eng.start("make a note");
    while let Ok(ev) = events.recv().await {
        if matches!(&ev, EngineEvent::Say { text, .. } if text.contains("called")) {
            eng.say("Groceries");
            break;
        }
    }
    assert_eq!(handle.await.unwrap().status, Status::Done);
    assert!(store.all().is_empty());

    // "It" means something else every time.
    let platform = notes();
    let model = Arc::new(ScriptModel::new(["click 1\ndone \"ok\"\n"]));
    remembering(&platform, &model, &store, cfg())
        .start("open it again")
        .await
        .unwrap();
    assert!(store.all().is_empty());

    // A request that failed teaches nothing.
    let platform = notes();
    let model = Arc::new(ScriptModel::new(["click \"No such thing\"\n"; 6]));
    let out = remembering(&platform, &model, &store, cfg())
        .start("press the missing button")
        .await
        .unwrap();
    assert_ne!(out.status, Status::Done);
    assert!(store.all().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_that_may_have_depended_on_a_picture_is_never_replayed_whole() {
    let store = Arc::new(MemoryHabits::new());
    let camera = || {
        let mut scene = Scene::new("Camera", "Camera");
        for name in ["Take Photo", "Effects", "Flip", "Timer"] {
            scene.add(Role::Button, name);
        }
        scene.add(Role::TextField, "Answer");
        let platform = FakePlatform::new(scene);
        platform.set_pixels(some_pixels(), 768, 600);
        platform
    };
    // What it typed came from what it saw.
    let platform = camera();
    let model = seeing(&["type field \"Answer\" \"two\"\ndone \"two fingers\"\n"]);
    let out = remembering(&platform, &model, &store, auto_vision())
        .start("how many fingers am I holding up")
        .await
        .unwrap();
    assert_eq!(out.status, Status::Done);
    assert!(store.all().is_empty(), "{:?}", store.all());

    // The same request is looked at afresh.
    let platform = camera();
    let model = seeing(&["type field \"Answer\" \"three\"\ndone \"three fingers\"\n"]);
    let out = remembering(&platform, &model, &store, auto_vision())
        .start("how many fingers am I holding up")
        .await
        .unwrap();
    assert_eq!(out.summary, "three fingers");
    assert_eq!(model.requests().len(), 1);
}

/// A builder that only remembers what it was asked for.
struct NotedBuilder {
    asked: parking_lot::Mutex<Vec<String>>,
    answer: std::result::Result<String, String>,
}

#[async_trait::async_trait]
impl opendive_core::apps::AppBuilder for NotedBuilder {
    async fn build(&self, request: &str) -> std::result::Result<String, String> {
        self.asked.lock().push(request.to_string());
        self.answer.clone()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wish_to_keep_watching_is_handed_to_the_app_builder() {
    let platform = FakePlatform::new(Scene::new("App", "w"));
    let model = Arc::new(ScriptModel::new([
        "app \"Say do your work when the user looks away\"\ndone \"Focus guard is open: press Start\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    let builder = Arc::new(NotedBuilder {
        asked: Default::default(),
        answer: Ok("made focus-guard\n and opened it".into()),
    });
    eng.build_apps_with(builder.clone());
    let out = eng.start("nag me when I look away").await.unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(
        *builder.asked.lock(),
        ["Say do your work when the user looks away"]
    );
    assert_eq!(model.requests().len(), 1, "one turn: the app, then done");
    assert!(model.requests()[0].system.contains("MINI APPS"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_is_told_what_the_builder_said_or_that_there_is_none() {
    // With a builder that fails: its reason, on a fail line, and the rest of the reply dropped.
    let platform = FakePlatform::new(Scene::new("App", "w"));
    let model = Arc::new(ScriptModel::new([
        "app \"count my fingers\"\ndone \"never reached\"\n",
        "done \"could not build it\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    eng.build_apps_with(Arc::new(NotedBuilder {
        asked: Default::default(),
        answer: Err("the model wrote no program".into()),
    }));
    let out = eng.start("count my fingers all day").await.unwrap();
    assert_eq!(out.summary, "could not build it");
    let told = last_user_text(&model, 1);
    assert!(
        told.contains("fail app \"count my fingers\": the model wrote no program"),
        "{told}"
    );

    // Without a builder at all the action fails and says so.
    let model = Arc::new(ScriptModel::new([
        "app \"count my fingers\"\n",
        "done \"not here\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    eng.start("count my fingers all day").await.unwrap();
    assert!(last_user_text(&model, 1).contains("mini apps cannot be built here"));

    // With one that works the model reads the builder's own line.
    let model = Arc::new(ScriptModel::new([
        "app \"count my fingers\"\n",
        "done \"ready\"\n",
    ]));
    let eng = engine(&platform, &model, cfg());
    eng.build_apps_with(Arc::new(NotedBuilder {
        asked: Default::default(),
        answer: Ok("made finger-count; the user presses Start".into()),
    }));
    eng.start("count my fingers all day").await.unwrap();
    assert!(last_user_text(&model, 1)
        .contains("ok app \"count my fingers\": made finger-count; the user presses Start"));
}
