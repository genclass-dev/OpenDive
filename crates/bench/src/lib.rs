//! Benchmark scenarios on the fake desktop. Each scenario is a small app with a task and a
//! check of the end state, so any model can be timed and scored without touching a real screen.
//! The scripted reply is the ideal answer: running it gives the floor of the loop itself.
//! Invariant: a scenario passes only when its end-state check passes; speed without success is
//! never reported as a result.

use std::sync::Arc;

use opendive_core::engine::{
    Engine, EngineConfig, EngineEvent, Outcome, Status, TurnTiming, Vision,
};
use opendive_core::fake::{FakePlatform, Scene, ScriptModel};
use opendive_core::habit::HabitStore;
use opendive_core::model::ModelProvider;
use opendive_core::overlay::NullOverlay;
use opendive_core::types::{Flags, Input, Key, Rect, Role};
use serde::Serialize;

/// Delay between an input and the fake screen showing its effect: one 60 Hz frame.
pub const REACT_MS: u64 = 16;
/// Time a fake accessibility snapshot takes, in line with a typical native window.
pub const SNAPSHOT_MS: u64 = 12;
/// A run that takes longer than this is stopped and counted as failed.
pub const RUN_LIMIT_S: u64 = 120;

pub struct Scenario {
    pub name: &'static str,
    pub task: &'static str,
    /// The ideal reply, used for the scripted floor run.
    pub script: &'static [&'static str],
    pub build: fn() -> FakePlatform,
    pub check: fn(&FakePlatform) -> Result<(), String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub scenario: &'static str,
    pub model: String,
    /// The end-state check passed.
    pub passed: bool,
    pub why: String,
    pub status: Status,
    pub turns: u32,
    pub actions: u32,
    pub total_ms: u64,
    /// Time waiting for the model's first text, summed over turns.
    pub model_wait_ms: f32,
    /// Time from sending the first request to the first action starting.
    pub first_action_ms: f32,
    /// Time spent running actions and waiting for the screen, summed over turns.
    pub exec_ms: f32,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub turn_timings: Vec<TurnTiming>,
}

impl Report {
    /// Average wall time per action, the number comparable across models.
    pub fn ms_per_action(&self) -> f32 {
        if self.actions == 0 {
            0.0
        } else {
            self.total_ms as f32 / self.actions as f32
        }
    }
}

/// The engine settings used for benchmarks: defaults, review pauses off (nothing real is sent).
pub fn bench_config() -> EngineConfig {
    EngineConfig {
        review: false,
        ..EngineConfig::default()
    }
}

/// Run one scenario with `model`.
pub async fn run(s: &Scenario, model: Arc<dyn ModelProvider>, cfg: EngineConfig) -> Report {
    run_observed(s, model, cfg, |_| {}).await
}

/// Run one scenario with `model`, handing every engine event to `on` as it happens.
pub async fn run_observed(
    s: &Scenario,
    model: Arc<dyn ModelProvider>,
    cfg: EngineConfig,
    on: impl FnMut(&EngineEvent),
) -> Report {
    run_remembering(s, model, cfg, None, on).await
}

/// As `run_observed`, with somewhere to remember how the task was done, so that a second run
/// given the same store starts from memory.
pub async fn run_remembering(
    s: &Scenario,
    model: Arc<dyn ModelProvider>,
    cfg: EngineConfig,
    habits: Option<Arc<dyn HabitStore>>,
    mut on: impl FnMut(&EngineEvent),
) -> Report {
    let platform = (s.build)();
    let name = model.id();
    // Pictures are for the practice desktops that have one to show.
    let cfg = EngineConfig {
        vision: if opendive_core::platform::Platform::has_pixels(&platform) {
            Vision::Auto
        } else {
            Vision::Off
        },
        ..cfg
    };
    let engine = Engine::new(
        Arc::new(platform.clone()),
        model,
        Arc::new(NullOverlay),
        cfg,
    );
    if let Some(habits) = habits {
        engine.remember_in(habits);
    }
    let mut events = engine.subscribe();
    let handle = engine.start(s.task);
    let mut turn_timings = Vec::new();
    let mut finished: Option<Outcome> = None;
    let limit = tokio::time::sleep(std::time::Duration::from_secs(RUN_LIMIT_S));
    tokio::pin!(limit);
    loop {
        let ev = tokio::select! {
            ev = events.recv() => ev,
            _ = &mut limit => {
                engine.stop();
                limit.as_mut().reset(tokio::time::Instant::now() + std::time::Duration::from_secs(RUN_LIMIT_S));
                continue;
            }
        };
        match ev {
            Ok(ev) => {
                on(&ev);
                match ev {
                    EngineEvent::Turn(t) => turn_timings.push(t),
                    // Nobody is here to answer a question: the tasks are fully specified.
                    EngineEvent::Phase(opendive_core::overlay::Phase::Asking) => engine.say("Nobody can answer right now. The task says everything you need: use your best judgement and finish it."),
                    // Nothing here is real, so a request for approval is granted, after the
                    // moment the engine requires for a considered answer.
                    EngineEvent::Review { .. } => {
                        let e = engine.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(450)).await;
                            e.review(true);
                        });
                    }
                    EngineEvent::Finished(o) => {
                        finished = Some(o);
                        break;
                    }
                    _ => {}
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    let outcome = match handle.await {
        Ok(o) => o,
        Err(e) => finished.unwrap_or(Outcome {
            status: Status::Failed,
            summary: format!("session task failed: {e}"),
            turns: 0,
            actions: 0,
            total_ms: 0,
        }),
    };
    let check = (s.check)(&platform);
    let passed = outcome.status == Status::Done && check.is_ok();
    let why = match (&outcome.status, check) {
        (Status::Done, Ok(())) => String::new(),
        (Status::Done, Err(e)) => e,
        (_, _) => format!("{:?}: {}", outcome.status, outcome.summary),
    };
    Report {
        scenario: s.name,
        model: name,
        passed,
        why,
        status: outcome.status,
        turns: outcome.turns,
        actions: outcome.actions,
        total_ms: outcome.total_ms,
        model_wait_ms: turn_timings.iter().map(|t| t.first_text_ms).sum(),
        first_action_ms: turn_timings
            .first()
            .map(|t| t.first_action_ms)
            .unwrap_or(0.0),
        exec_ms: turn_timings.iter().map(|t| t.exec_ms).sum(),
        input_tokens: turn_timings.iter().map(|t| t.input_tokens).sum(),
        output_tokens: turn_timings.iter().map(|t| t.output_tokens).sum(),
        turn_timings,
    }
}

/// Run one scenario with its ideal scripted reply: the floor of the loop with no model latency.
pub async fn run_floor(s: &Scenario) -> Report {
    let model = Arc::new(ScriptModel::new(s.script.iter().copied()));
    run(s, model, bench_config()).await
}

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario { name: "note", task: "Create a new note titled Groceries with the body: milk, eggs, bread", script: &["click \"New Note\"\ntype field \"Title\" \"Groceries\"\ntype \"Body\" \"milk, eggs, bread\"\nclick \"Done\"\ndone \"Note created\"\n"], build: note_app, check: note_check },
        Scenario { name: "settings", task: "Turn on Dark Mode and turn off Bluetooth", script: &["click \"Dark Mode\"\nclick \"Bluetooth\"\ndone \"Dark Mode on, Bluetooth off\"\n"], build: settings_app, check: settings_check },
        Scenario { name: "export", task: "Export the document with the file name report-final", script: &["click \"File\"\nclick \"Export\"\ntype field \"File name\" \"report-final\"\nclick \"Save\"\ndone \"Exported\"\n"], build: export_app, check: export_check },
        Scenario { name: "search", task: "Search for opendive and open the result called OpenDive documentation", script: &["type field \"Search\" \"opendive\" enter\nclick \"OpenDive documentation\"\ndone \"Opened\"\n"], build: search_app, check: search_check },
        Scenario { name: "form", task: "Fill in the contact form: first name Ada, last name Lovelace, email ada@example.com, city London, phone 555-0100, then press Save contact", script: &["type field \"First name\" \"Ada\"\ntype field \"Last name\" \"Lovelace\"\ntype field \"Email\" \"ada@example.com\"\ntype field \"City\" \"London\"\ntype field \"Phone\" \"555-0100\"\nclick \"Save contact\"\ndone \"Saved\"\n"], build: form_app, check: form_check },
        Scenario { name: "tabs", task: "Go to the Billing tab and change the plan to Team", script: &["click \"Billing\"\nclick \"Team\"\ndone \"Plan set to Team\"\n"], build: tabs_app, check: tabs_check },
        Scenario { name: "look", task: "Count the red circles in the camera view and type the number into the Answer field", script: &["type field \"Answer\" \"4\"\ndone \"4 red circles\"\n"], build: look_app, check: look_check },
    ]
}

fn fake(scene: Scene) -> FakePlatform {
    FakePlatform::with_timing(scene, REACT_MS, SNAPSHOT_MS)
}

fn value(p: &FakePlatform, label: &str) -> Option<String> {
    p.scene()
        .elements
        .iter()
        .find(|e| e.label == label)
        .and_then(|e| e.value.clone())
}

fn clicked(p: &FakePlatform, label: &str) -> bool {
    // The scene keeps a hidden marker element for buttons that were pressed.
    p.scene()
        .elements
        .iter()
        .any(|e| e.label == format!("pressed:{label}"))
}

fn mark_pressed(scene: &mut Scene, label: &str) {
    let id = scene.add(Role::Other, &format!("pressed:{label}"));
    if let Some(e) = scene.get_mut(id) {
        // Off screen, so it never gets in the way of a click.
        e.rect.x = -5000;
    }
}

fn label_of(scene: &Scene, id: Option<u32>) -> Option<String> {
    let id = id?;
    scene
        .elements
        .iter()
        .find(|e| e.id == id)
        .map(|e| e.label.clone())
}

fn is_click(input: &Input) -> bool {
    matches!(input, Input::Click { .. })
}

// ---- look ---------------------------------------------------------------------------------

/// What the camera in the practice app shows: four red circles among other shapes.
const LOOK_JPEG: &[u8] = include_bytes!("../assets/look.jpg");

/// A camera app: a preview the listing cannot describe, a few buttons and a field for the
/// answer. The only way to do its task is to look.
fn look_app() -> FakePlatform {
    let mut s = Scene::new("Camera", "Camera");
    for name in ["Take Photo", "Effects", "Timer", "Flip Camera"] {
        s.add(Role::Button, name);
    }
    s.add(Role::TextField, "Answer");
    let preview = s.add(Role::Group, "");
    if let Some(e) = s.get_mut(preview) {
        e.rect = Rect::new(280, 60, 700, 620);
    }
    let p = fake(s);
    p.set_pixels(LOOK_JPEG.to_vec(), 768, 768);
    p
}

fn look_check(p: &FakePlatform) -> Result<(), String> {
    let answer = value(p, "Answer").unwrap_or_default().to_lowercase();
    if answer.contains('4') || answer.contains("four") {
        Ok(())
    } else {
        Err(format!(
            "the answer is {answer:?}; the picture has 4 red circles"
        ))
    }
}

// ---- note ---------------------------------------------------------------------------------

fn note_app() -> FakePlatform {
    let mut s = Scene::new("Notes", "All Notes");
    s.add(Role::Button, "New Note");
    s.add(Role::Row, "Shopping (yesterday)");
    s.add(Role::Row, "Ideas");
    let p = fake(s);
    p.on_input(|scene, hit| {
        if !is_click(hit.input) {
            return;
        }
        match label_of(scene, hit.element).as_deref() {
            Some("New Note") if !scene.elements.iter().any(|e| e.label == "Title") => {
                scene.window = "New Note".into();
                scene.add(Role::TextField, "Title");
                scene.add(Role::TextArea, "Body");
                scene.add(Role::Button, "Done");
            }
            Some("Done") => mark_pressed(scene, "Done"),
            _ => {}
        }
    });
    p
}

fn note_check(p: &FakePlatform) -> Result<(), String> {
    let title = value(p, "Title").unwrap_or_default();
    let body = value(p, "Body").unwrap_or_default().to_lowercase();
    if title.trim() != "Groceries" {
        return Err(format!("title is {title:?}"));
    }
    if !(body.contains("milk") && body.contains("eggs") && body.contains("bread")) {
        return Err(format!("body is {body:?}"));
    }
    Ok(())
}

// ---- settings -----------------------------------------------------------------------------

fn settings_app() -> FakePlatform {
    let mut s = Scene::new("Settings", "General");
    for (label, on) in [
        ("Wi-Fi", true),
        ("Bluetooth", true),
        ("Dark Mode", false),
        ("Notifications", true),
        ("Location", false),
    ] {
        let id = s.add(Role::CheckBox, label);
        if on {
            s.get_mut(id).unwrap().flags = Flags::default().with(Flags::CHECKED);
        }
    }
    let p = fake(s);
    p.on_input(|scene, hit| {
        if !is_click(hit.input) {
            return;
        }
        if let Some(id) = hit.element {
            if let Some(e) = scene.get_mut(id) {
                if e.role == Role::CheckBox {
                    let on = e.flags.has(Flags::CHECKED);
                    e.flags.set(Flags::CHECKED, !on);
                }
            }
        }
    });
    p
}

fn settings_check(p: &FakePlatform) -> Result<(), String> {
    let scene = p.scene();
    let on = |label: &str| {
        scene
            .elements
            .iter()
            .find(|e| e.label == label)
            .is_some_and(|e| e.flags.has(Flags::CHECKED))
    };
    if !on("Dark Mode") {
        return Err("Dark Mode is off".into());
    }
    if on("Bluetooth") {
        return Err("Bluetooth is still on".into());
    }
    if !on("Wi-Fi") || !on("Notifications") || on("Location") {
        return Err("another setting was changed".into());
    }
    Ok(())
}

// ---- export -------------------------------------------------------------------------------

fn export_app() -> FakePlatform {
    let mut s = Scene::new("Editor", "Untitled");
    s.add(Role::MenuBarItem, "File");
    s.add(Role::MenuBarItem, "Edit");
    s.add(Role::MenuBarItem, "View");
    s.add(Role::TextArea, "Document");
    let p = fake(s);
    p.on_input(|scene, hit| {
        enter_saves(scene, hit.input);
        if !is_click(hit.input) {
            return;
        }
        match label_of(scene, hit.element).as_deref() {
            Some("File") if !scene.elements.iter().any(|e| e.label == "Export…") => {
                for item in ["New", "Open…", "Save", "Export…", "Print…"] {
                    scene.add(Role::MenuItem, item);
                }
            }
            Some("Export…") => {
                let ids: Vec<u32> = scene
                    .elements
                    .iter()
                    .filter(|e| e.role == Role::MenuItem)
                    .map(|e| e.id)
                    .collect();
                for id in ids {
                    scene.remove(id);
                }
                scene.window = "Export".into();
                scene.add(Role::TextField, "File name");
                scene.add(Role::ComboBox, "Format");
                scene.add(Role::Button, "Cancel");
                scene.add(Role::Button, "Save");
            }
            Some("Save") if scene.elements.iter().any(|e| e.label == "File name") => {
                mark_pressed(scene, "Save")
            }
            _ => {}
        }
    });
    p
}

/// Enter in a save dialog presses its default button, as it does in real apps.
fn enter_saves(scene: &mut Scene, input: &Input) {
    if matches!(
        input,
        Input::KeyPress {
            key: Key::Enter,
            ..
        }
    ) && scene.elements.iter().any(|e| e.label == "File name")
        && !scene.elements.iter().any(|e| e.label == "pressed:Save")
    {
        mark_pressed(scene, "Save");
    }
}

fn export_check(p: &FakePlatform) -> Result<(), String> {
    let name = value(p, "File name").unwrap_or_default();
    if name.trim() != "report-final" {
        return Err(format!("file name is {name:?}"));
    }
    if !clicked(p, "Save") {
        return Err("Save was not pressed".into());
    }
    Ok(())
}

// ---- search -------------------------------------------------------------------------------

fn search_app() -> FakePlatform {
    let mut s = Scene::new("Browser", "Start page");
    s.add(Role::TextField, "Search");
    s.add(Role::Link, "News");
    s.add(Role::Link, "Weather");
    let p = fake(s);
    p.on_input(|scene, hit| match hit.input {
        Input::KeyPress {
            key: Key::Enter, ..
        } => {
            let typed = scene
                .elements
                .iter()
                .find(|e| e.label == "Search")
                .and_then(|e| e.value.clone())
                .unwrap_or_default();
            if typed.to_lowercase().contains("opendive")
                && !scene
                    .elements
                    .iter()
                    .any(|e| e.label == "OpenDive documentation")
            {
                scene.window = "opendive - Search".into();
                for r in [
                    "OpenDive on GitHub",
                    "OpenDive documentation",
                    "What is OpenDive?",
                    "Open diving courses near you",
                ] {
                    scene.add(Role::Link, r);
                }
            }
        }
        Input::Click { .. } => {
            if let Some(l) = label_of(scene, hit.element) {
                if l.starts_with("Open") || l.starts_with("What") {
                    mark_pressed(scene, &l);
                }
            }
        }
        _ => {}
    });
    p
}

fn search_check(p: &FakePlatform) -> Result<(), String> {
    if !clicked(p, "OpenDive documentation") {
        return Err("the documentation result was not opened".into());
    }
    if clicked(p, "OpenDive on GitHub")
        || clicked(p, "What is OpenDive?")
        || clicked(p, "Open diving courses near you")
    {
        return Err("a wrong result was opened".into());
    }
    Ok(())
}

// ---- form ---------------------------------------------------------------------------------

fn form_app() -> FakePlatform {
    let mut s = Scene::new("Contacts", "New contact");
    for f in ["First name", "Last name", "Email", "City", "Phone"] {
        s.add(Role::TextField, f);
    }
    s.add(Role::Button, "Cancel");
    s.add(Role::Button, "Save contact");
    let p = fake(s);
    p.on_input(|scene, hit| {
        if is_click(hit.input) && label_of(scene, hit.element).as_deref() == Some("Save contact") {
            mark_pressed(scene, "Save contact");
        }
    });
    p
}

fn form_check(p: &FakePlatform) -> Result<(), String> {
    for (field, want) in [
        ("First name", "Ada"),
        ("Last name", "Lovelace"),
        ("Email", "ada@example.com"),
        ("City", "London"),
        ("Phone", "555-0100"),
    ] {
        let got = value(p, field).unwrap_or_default();
        if got.trim() != want {
            return Err(format!("{field} is {got:?}"));
        }
    }
    if !clicked(p, "Save contact") {
        return Err("Save contact was not pressed".into());
    }
    Ok(())
}

// ---- tabs ---------------------------------------------------------------------------------

fn tabs_app() -> FakePlatform {
    let mut s = Scene::new("Account", "Profile");
    for t in ["Profile", "Security", "Billing", "Team members"] {
        s.add(Role::Tab, t);
    }
    s.add(Role::TextField, "Display name");
    let p = fake(s);
    p.on_input(|scene, hit| {
        if !is_click(hit.input) {
            return;
        }
        match label_of(scene, hit.element).as_deref() {
            Some("Billing") if !scene.elements.iter().any(|e| e.label == "Team") => {
                scene.window = "Billing".into();
                let gone: Vec<u32> = scene
                    .elements
                    .iter()
                    .filter(|e| e.label == "Display name")
                    .map(|e| e.id)
                    .collect();
                for id in gone {
                    scene.remove(id);
                }
                for (plan, on) in [("Free", true), ("Solo", false), ("Team", false)] {
                    let id = scene.add(Role::Radio, plan);
                    if on {
                        scene.get_mut(id).unwrap().flags = Flags::default().with(Flags::CHECKED);
                    }
                }
            }
            Some(plan @ ("Free" | "Solo" | "Team")) => {
                let plan = plan.to_string();
                for e in scene.elements.iter_mut().filter(|e| e.role == Role::Radio) {
                    let on = e.label == plan;
                    e.flags.set(Flags::CHECKED, on);
                }
            }
            _ => {}
        }
    });
    p
}

fn tabs_check(p: &FakePlatform) -> Result<(), String> {
    let scene = p.scene();
    let on = |label: &str| {
        scene
            .elements
            .iter()
            .find(|e| e.label == label && e.role == Role::Radio)
            .is_some_and(|e| e.flags.has(Flags::CHECKED))
    };
    if !on("Team") {
        return Err("the plan is not Team".into());
    }
    if on("Free") || on("Solo") {
        return Err("more than one plan is selected".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_scenario_passes_with_its_ideal_script_in_one_turn() {
        for s in scenarios() {
            let r = run_floor(&s).await;
            assert!(r.passed, "{}: {}", s.name, r.why);
            assert_eq!(r.turns, 1, "{}", s.name);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_scenario_fails_when_the_end_state_is_wrong() {
        let all = scenarios();
        let s = all.iter().find(|s| s.name == "settings").unwrap();
        let model = Arc::new(ScriptModel::new(["click \"Wi-Fi\"\ndone \"done\"\n"]));
        let r = run(s, model, bench_config()).await;
        assert!(!r.passed);
        assert!(!r.why.is_empty());
    }
}
