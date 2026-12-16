// The developer switch OPENDIVE_FAKE=1: sessions run on the benchmark crate's fake desktop
// with a scripted model, so the whole path from the bar to the result line can be exercised
// without touching the real screen, a model, or the network.
// Invariants: nothing in this file runs unless OPENDIVE_FAKE=1 is set (every entry point
// checks `enabled`); the script steps drive the app's own pages and windows only, never the
// system's keyboard or pointer.
//
// Further switches, all ignored without OPENDIVE_FAKE=1:
//   OPENDIVE_TRACE=<file>     append one line per engine event, session change and page note
//   OPENDIVE_FAKE_SCRIPT=...  steps run after start, separated by ";":
//       wait:<ms> | toggle | show | hide | type:<text> | enter | escape | up | stop
//       | settings[:<section>] | onboarding | theme:<window>:light|dark|system
//       | js:<window>:<javascript> | call:<command>[:<json arguments>]
//       | shot:<window>:<file.png> | quit
//   OPENDIVE_SHOTS=<dir>      where `shot` writes (a capture of that one window only)
//   OPENDIVE_FAKE_QUIET=1     for unattended checks on a computer someone is using: no window
//                             takes the keyboard, no global shortcut is registered, and the
//                             on-screen overlay is left out (the bar shows the session)

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use opendive_bench::scenarios;
use opendive_core::engine::EngineEvent;
use opendive_core::fake::{FakePlatform, Scene, ScriptModel};
use opendive_core::overlay::Overlay;
use opendive_core::types::Role;
use opendive_runtime::{Config, Runtime};
use tauri::{AppHandle, Manager};

use crate::{session, windows};

/// Whether the quiet variant of the developer switch is on (see the header).
pub fn quiet() -> bool {
    enabled() && std::env::var_os("OPENDIVE_FAKE_QUIET").is_some_and(|v| v == "1")
}

/// Whether the developer switch is on.
pub fn enabled() -> bool {
    std::env::var("OPENDIVE_FAKE").is_ok_and(|v| v == "1")
}

/// A small mail window whose Send button makes the engine ask for a review.
fn mail() -> (FakePlatform, Vec<&'static str>) {
    let mut scene = Scene::new("Mail", "New Message");
    scene.add(Role::TextField, "To");
    scene.add(Role::TextField, "Subject");
    scene.add(Role::Button, "Send");
    (
        FakePlatform::with_timing(scene, opendive_bench::REACT_MS, opendive_bench::SNAPSHOT_MS),
        vec!["say \"Sending it now.\"\nclick \"Send\"\ndone \"Sent\"\n"],
    )
}

/// The fake desktop and script for a task: a benchmark scenario whose name the task mentions
/// (or whose task text it is), "send" for the review example, else the first scenario.
fn pick(task: &str) -> (FakePlatform, Vec<String>, &'static str) {
    let lower = task.to_lowercase();
    if lower.contains("send") {
        let (platform, script) = mail();
        return (
            platform,
            script.into_iter().map(String::from).collect(),
            "send",
        );
    }
    let all = scenarios();
    let index = all
        .iter()
        .position(|s| s.task == task || lower.contains(s.name))
        .unwrap_or(0);
    let s = &all[index];
    (
        (s.build)(),
        s.script.iter().map(|r| r.to_string()).collect(),
        s.name,
    )
}

/// A runtime over the fake desktop. The scripted model answers slowly enough for the phases
/// to be seen.
pub fn runtime(cfg: &Config, task: &str, overlay: Arc<dyn Overlay>) -> Runtime {
    let (platform, script, name) = pick(task);
    trace(&format!("fake scenario={name}"));
    let model = ScriptModel::new(script).with_timing(350, 30);
    Runtime::with_parts(cfg.clone(), Arc::new(platform), Arc::new(model), overlay)
}

/// A model for the settings window's Test button.
pub fn test_model() -> Arc<ScriptModel> {
    Arc::new(ScriptModel::new(["ready"]).with_timing(120, 5))
}

/// Append a line to the trace file, when one is set.
pub fn trace(line: &str) {
    if !enabled() {
        return;
    }
    let Some(path) = std::env::var_os("OPENDIVE_TRACE") else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

pub fn trace_event(event: &EngineEvent) {
    if enabled() {
        trace(&format!(
            "engine {}",
            serde_json::to_string(event).unwrap_or_default()
        ));
    }
}

fn js_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

fn eval(app: &AppHandle, label: &str, js: &str) {
    match app.get_webview_window(label) {
        Some(window) => {
            if let Err(e) = window.eval(js) {
                trace(&format!("script eval failed in {label}: {e}"));
            }
        }
        None => trace(&format!("script: no window {label}")),
    }
}

/// Capture one of the app's own windows (and nothing else) to a PNG.
fn shot(app: &AppHandle, label: &str, file: &str) {
    let Some(dir) = std::env::var_os("OPENDIVE_SHOTS") else {
        trace("script: shot needs OPENDIVE_SHOTS");
        return;
    };
    let Some(window) = app.get_webview_window(label) else {
        trace(&format!("script: no window {label}"));
        return;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = window.clone();
    let _ = app.run_on_main_thread(move || {
        let _ = tx.send(crate::os::window_number(crate::os::handle(&handle)));
    });
    let number = rx.recv_timeout(Duration::from_secs(2)).unwrap_or(0);
    if number <= 0 {
        trace(&format!("script: no window number for {label}"));
        return;
    }
    let path = std::path::Path::new(&dir).join(file);
    // -l: that window only; -o: without its shadow; -x: no sound.
    let status = std::process::Command::new("/usr/sbin/screencapture")
        .args(["-x", "-o", "-l", &number.to_string()])
        .arg(&path)
        .status();
    trace(&format!("shot {label} -> {} ({status:?})", path.display()));
}

/// Run the steps of OPENDIVE_FAKE_SCRIPT, one after another.
pub fn run_script(app: AppHandle) {
    if !enabled() {
        return;
    }
    let Ok(script) = std::env::var("OPENDIVE_FAKE_SCRIPT") else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        // Let the pages load first.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        for step in script.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            trace(&format!("script {step}"));
            let (name, arg) = step.split_once(':').unwrap_or((step, ""));
            match name {
                "wait" => {
                    tokio::time::sleep(Duration::from_millis(arg.parse().unwrap_or(500))).await
                }
                "toggle" => windows::toggle_bar(&app),
                "show" => windows::show_bar(&app, false),
                "hide" => windows::hide_bar(&app),
                "type" => eval(
                    &app,
                    windows::BAR,
                    &format!("window.__opendiveTest.type({})", js_string(arg)),
                ),
                "enter" => eval(&app, windows::BAR, "window.__opendiveTest.key('Enter')"),
                "escape" => eval(&app, windows::BAR, "window.__opendiveTest.key('Escape')"),
                "up" => eval(&app, windows::BAR, "window.__opendiveTest.key('ArrowUp')"),
                "stop" => session::stop(&app),
                "talk" => match arg {
                    "press" => crate::talk::press(&app),
                    "release" => crate::talk::release(&app),
                    _ => crate::talk::cancel(&app),
                },
                "settings" => {
                    windows::open_settings(&app, if arg.is_empty() { "general" } else { arg })
                }
                "onboarding" => windows::open_onboarding(&app),
                "theme" => {
                    let (label, name) = arg.split_once(':').unwrap_or((windows::SETTINGS, arg));
                    let theme = match name {
                        "light" => Some(tauri::Theme::Light),
                        "dark" => Some(tauri::Theme::Dark),
                        _ => None,
                    };
                    if let Some(window) = app.get_webview_window(label) {
                        let _ = window.set_theme(theme);
                    }
                }
                "js" => {
                    let (label, code) = arg.split_once(':').unwrap_or((windows::BAR, arg));
                    eval(&app, label, code);
                }
                "call" => {
                    // Invoke a command from the bar's page and trace what comes back.
                    let (command, args) = arg.split_once(':').unwrap_or((arg, "{}"));
                    let name = js_string(command);
                    eval(
                        &app,
                        windows::BAR,
                        &format!(
                            "window.__TAURI__.core.invoke({name}, {args}).then((r) => window.__TAURI__.core.invoke('trace', {{ line: 'call ' + {name} + ' -> ' + JSON.stringify(r) }}), (e) => window.__TAURI__.core.invoke('trace', {{ line: 'call ' + {name} + ' failed: ' + JSON.stringify(e) }}))"
                        ),
                    );
                }
                "shot" => {
                    let (label, file) = arg.split_once(':').unwrap_or((windows::BAR, arg));
                    let (app, label, file) = (app.clone(), label.to_string(), file.to_string());
                    let _ = tauri::async_runtime::spawn_blocking(move || shot(&app, &label, &file))
                        .await;
                }
                "quit" => {
                    crate::quit(&app);
                    return;
                }
                other => trace(&format!("script: unknown step {other}")),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_map_to_scenarios_by_name_or_text() {
        assert_eq!(pick("anything at all").2, scenarios()[0].name);
        assert_eq!(pick("run the settings scenario").2, "settings");
        let form = scenarios().into_iter().find(|s| s.name == "form").unwrap();
        assert_eq!(pick(form.task).2, "form");
        assert_eq!(pick("Send the mail").2, "send");
    }

    #[tokio::test]
    async fn the_fake_session_runs_to_done_without_a_screen() {
        let runtime = runtime(
            &Config::default(),
            "note",
            Arc::new(opendive_core::overlay::NullOverlay),
        );
        let outcome = runtime
            .start("Create a new note titled Groceries with the body: milk, eggs, bread")
            .await
            .unwrap();
        assert_eq!(
            outcome.status,
            opendive_core::engine::Status::Done,
            "{}",
            outcome.summary
        );
        assert!(outcome.actions >= 4);
    }
}
