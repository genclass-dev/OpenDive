// End-to-end tests of the safety gate on the fake desktop: every action that touches the
// computer is checked, however its target is written.

use std::sync::Arc;
use std::time::Duration;

use opendive_core::engine::{
    Engine, EngineConfig, EngineEvent, Outcome, SettleConfig, Status, Vision,
};
use opendive_core::fake::{FakePlatform, Scene, ScriptModel};
use opendive_core::overlay::NullOverlay;
use opendive_core::types::{Flags, Input, Point, Rect, Role};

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
        // Long enough that a countdown never runs out by itself during a test.
        review_seconds: 30,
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

/// The middle of an element, written the way the model writes a position.
fn at(scene: &Scene, id: u32) -> Point {
    scene
        .elements
        .iter()
        .find(|e| e.id == id)
        .unwrap()
        .rect
        .center()
}

/// What a review said: its prompt and its countdown (0 = it waits for an answer).
type Review = Option<(String, u32)>;

/// Run a task. If a review opens, check that nothing has been done while it is open, then
/// answer it. Returns the outcome and the first review, if there was one.
async fn run(eng: &Engine, platform: &FakePlatform, approve: bool) -> (Outcome, Review) {
    let mut events = eng.subscribe();
    let handle = eng.start("go");
    let answer = eng.clone();
    let platform = platform.clone();
    let seen = tokio::spawn(async move {
        while let Ok(ev) = events.recv().await {
            match ev {
                EngineEvent::Review { prompt, seconds } => {
                    // A person takes a moment to read the prompt.
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    assert!(
                        platform.inputs().is_empty(),
                        "nothing may be done while the review is open: {:?}",
                        platform.inputs()
                    );
                    answer.review(approve);
                    return Some((prompt, seconds));
                }
                EngineEvent::Finished(_) => return None,
                _ => {}
            }
        }
        None
    });
    let out = handle.await.unwrap();
    (out, seen.await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_position_click_on_a_pay_button_waits_for_an_explicit_yes() {
    for approve in [false, true] {
        let mut scene = Scene::new("Shop", "Checkout");
        let pay = scene.add(Role::Button, "Pay now");
        let p = at(&scene, pay);
        let platform = FakePlatform::new(scene);
        let model = Arc::new(ScriptModel::new([
            format!("click @{},{}\n", p.x, p.y),
            "done\n".to_string(),
        ]));
        // Reviews are switched off: a payment waits for an answer whatever the settings say.
        let eng = engine(
            &platform,
            &model,
            EngineConfig {
                review: false,
                ..cfg()
            },
        );
        let (out, review) = run(&eng, &platform, approve).await;
        assert_eq!(out.status, Status::Done);
        let (prompt, seconds) = review.expect("a click at a position on Pay now opens a review");
        assert!(prompt.contains("Pay now"), "{prompt}");
        assert_eq!(seconds, 0, "a payment has no countdown");
        let inputs = platform.inputs();
        let second = last_user_text(&model, 1);
        if approve {
            assert!(
                matches!(inputs.as_slice(), [Input::Click { at, .. }] if *at == p),
                "{inputs:?}"
            );
            assert!(second.starts_with("@result\nok click @"), "{second}");
        } else {
            assert!(inputs.is_empty(), "{inputs:?}");
            assert!(second.contains("the user declined this step"), "{second}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_position_click_on_send_opens_the_countdown_review() {
    for approve in [false, true] {
        let mut scene = Scene::new("Mail", "New Message");
        scene.add(Role::TextArea, "Message");
        let send = scene.add(Role::Button, "Send");
        let p = at(&scene, send);
        let platform = FakePlatform::new(scene);
        let model = Arc::new(ScriptModel::new([
            format!("click @{},{}\n", p.x, p.y),
            "done\n".to_string(),
        ]));
        let eng = engine(&platform, &model, cfg());
        let (out, review) = run(&eng, &platform, approve).await;
        assert_eq!(out.status, Status::Done);
        let (prompt, seconds) = review.expect("a click at a position on Send opens a review");
        assert!(prompt.contains("Send"), "{prompt}");
        assert_eq!(seconds, 30, "sending gets the countdown from the settings");
        assert_eq!(platform.inputs().len(), if approve { 1 } else { 0 });
        if !approve {
            let second = last_user_text(&model, 1);
            assert!(second.contains("the user declined this step"), "{second}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_click_at_a_screenshot_position_is_reviewed_too() {
    let mut scene = Scene::new("Settings", "Account");
    let delete = scene.add(Role::Button, "Delete account");
    // The fake screenshot is one image pixel per desktop unit, so the numbers are the same.
    let p = at(&scene, delete);
    let platform = FakePlatform::new(scene);
    let mut model =
        ScriptModel::new([format!("click img@{},{}\n", p.x, p.y), "done\n".to_string()]);
    model.vision = true;
    let model = Arc::new(model);
    let eng = engine(
        &platform,
        &model,
        EngineConfig {
            vision: Vision::Always,
            ..cfg()
        },
    );
    let (out, review) = run(&eng, &platform, false).await;
    assert_eq!(out.status, Status::Done);
    let (prompt, seconds) = review.expect("a click at a screenshot position opens a review");
    assert!(prompt.contains("Delete account"), "{prompt}");
    assert_eq!(seconds, 30);
    assert!(platform.inputs().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_position_click_is_judged_by_every_control_under_the_point() {
    // In web pages a button often holds its own text as a smaller element. The click lands on
    // both, so the button's name counts.
    let mut scene = Scene::new("Browser", "Checkout");
    let button = scene.add(Role::Button, "Place order");
    let text = scene.add(Role::Text, "Place order");
    let outer = scene.get_mut(button).unwrap().rect;
    scene.get_mut(text).unwrap().rect = Rect::new(outer.x + 60, outer.y + 4, 80, 16);
    let p = at(&scene, text);
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new([
        format!("click @{},{}\n", p.x, p.y),
        "done\n".to_string(),
    ]));
    let eng = engine(&platform, &model, cfg());
    let (out, review) = run(&eng, &platform, false).await;
    assert_eq!(out.status, Status::Done);
    let (prompt, seconds) = review.expect("the button under the text is seen");
    assert!(prompt.contains("Place order"), "{prompt}");
    assert_eq!(seconds, 0);
    assert!(platform.inputs().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typing_into_a_named_button_is_reviewed_as_the_click_it_starts_with() {
    for (label, explicit) in [("Delete account", false), ("Buy now", true)] {
        for approve in [false, true] {
            let mut scene = Scene::new("Settings", "Account");
            scene.add(Role::Button, label);
            let platform = FakePlatform::new(scene);
            let model = Arc::new(ScriptModel::new([
                format!("type \"{label}\" \"x\"\n"),
                "done\n".to_string(),
            ]));
            let eng = engine(&platform, &model, cfg());
            let (out, review) = run(&eng, &platform, approve).await;
            assert_eq!(out.status, Status::Done);
            let (prompt, seconds) =
                review.unwrap_or_else(|| panic!("type \"{label}\" starts with a click on it"));
            assert!(prompt.contains(label), "{prompt}");
            assert_eq!(seconds, if explicit { 0 } else { 30 }, "{label}");
            let inputs = platform.inputs();
            if approve {
                assert!(
                    matches!(
                        inputs.as_slice(),
                        [Input::Click { .. }, Input::Text { text }] if text == "x"
                    ),
                    "{inputs:?}"
                );
            } else {
                assert!(inputs.is_empty(), "{label}: {inputs:?}");
                let second = last_user_text(&model, 1);
                assert!(second.contains("the user declined this step"), "{second}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn never_types_into_a_password_field_addressed_by_position() {
    let mut scene = Scene::new("Safari", "Sign in");
    let pw = scene.add(Role::TextField, "Password");
    scene.get_mut(pw).unwrap().flags = Flags::default().with(Flags::SECURE);
    let p = at(&scene, pw);
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new([
        format!("type @{},{} \"hunter2\"\n", p.x, p.y),
        "done\n".to_string(),
    ]));
    let out = engine(&platform, &model, cfg())
        .start("log in")
        .await
        .unwrap();
    assert_eq!(out.status, Status::Done);
    assert!(platform.inputs().is_empty(), "{:?}", platform.inputs());
    let second = last_user_text(&model, 1);
    assert!(
        second.contains("blocked: this is a password field"),
        "{second}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scroll_and_hover_are_refused_in_a_password_manager() {
    let mut scene = Scene::new("1Password", "All Items");
    let row = scene.add(Role::Row, "Bank login");
    let p = at(&scene, row);
    let platform = FakePlatform::new(scene);
    let lines = [
        "scroll down".to_string(),
        format!("scroll {row} down"),
        format!("scroll @{},{} down", p.x, p.y),
        format!("hover {row}"),
        format!("hover @{},{}", p.x, p.y),
    ];
    // One line per reply: a refused action ends the reply it is in.
    let mut script: Vec<String> = lines.iter().map(|l| format!("{l}\n")).collect();
    script.push("done\n".to_string());
    let model = Arc::new(ScriptModel::new(script));
    let out = engine(&platform, &model, cfg())
        .start("look around")
        .await
        .unwrap();
    assert_eq!(out.status, Status::Done);
    assert_eq!(out.turns, lines.len() as u32 + 1);
    assert!(platform.inputs().is_empty(), "{:?}", platform.inputs());
    for (i, line) in lines.iter().enumerate() {
        let result = last_user_text(&model, i + 1);
        assert!(
            result.starts_with(&format!(
                "@result\nfail {line}: blocked: 1Password holds passwords"
            )),
            "{result}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_steps_pass_the_gate_without_a_pause() {
    let mut scene = Scene::new("Notes", "All Notes");
    let new = scene.add(Role::Button, "New Note");
    let title = scene.add(Role::TextField, "Title");
    scene.add(Role::Row, "Groceries");
    let p = at(&scene, new);
    let platform = FakePlatform::new(scene);
    let model = Arc::new(ScriptModel::new([format!(
        "scroll down\nscroll 3 up 2\nhover {title}\nclick @{},{}\ntype field \"Title\" \"x\"\ndone \"ok\"\n",
        p.x, p.y
    )]));
    let eng = engine(&platform, &model, cfg());
    let (out, review) = run(&eng, &platform, false).await;
    assert_eq!(out.status, Status::Done);
    assert_eq!(out.summary, "ok");
    assert_eq!(review, None, "nothing here is risky");
    let inputs = platform.inputs();
    assert!(
        matches!(
            inputs.as_slice(),
            [
                Input::Scroll { dy: 5, .. },
                Input::Scroll { dy: -2, .. },
                Input::Move { .. },
                Input::Click { at, .. },
                Input::Click { .. },
                Input::Text { .. },
            ] if *at == p
        ),
        "{inputs:?}"
    );
}
