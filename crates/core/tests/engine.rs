// End-to-end tests of the session loop on the fake desktop with a scripted model.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use opendive_core::engine::{Engine, EngineConfig, EngineEvent, SettleConfig, Status, Vision};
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
    assert!(last_user_text(&model, 1).contains("the user took control"));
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
    assert!(last_user_text(&model, 1).contains("the user took control"));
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
