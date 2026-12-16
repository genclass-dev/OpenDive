// `opendive run` and the interactive prompt: a live session on the real screen.

use std::sync::{Arc, OnceLock};

use opendive_core::engine::{Engine, EngineEvent, Outcome, Status};
use opendive_core::overlay::{NullOverlay, Overlay, OverlayCmd};
use opendive_core::types::PermissionKind;
use opendive_overlay::{NativeOverlay, OverlayEvent};
use opendive_runtime::{build_model, native_platform, Config, Runtime};
use tokio::sync::mpsc;

use crate::term::{exit_code, Ui};

/// Run a task (or the interactive prompt when `task` is `None`) and exit the process.
pub fn run(cfg: Config, task: Option<String>, ui: Ui) -> ! {
    if crate::screen_is_off() {
        std::process::exit(2);
    }
    let overlay = cfg.overlay && !ui.json;
    // The self-update runs beside the task and is reported after it; it never delays a run.
    let pending = crate::misc::auto_update(&cfg);
    if overlay {
        opendive_overlay::run_app(move || {
            let code = session(cfg, task, ui, true);
            crate::misc::finish_auto_update(pending, ui);
            std::process::exit(code);
        })
    } else {
        let code = session(cfg, task, ui, false);
        crate::misc::finish_auto_update(pending, ui);
        std::process::exit(code)
    }
}

fn session(cfg: Config, task: Option<String>, ui: Ui, native_overlay: bool) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("opendive: cannot start: {e}");
            return 1;
        }
    };
    rt.block_on(session_async(cfg, task, ui, native_overlay))
}

/// The real screen, the configured model and (when asked for) the on-screen overlay, ready
/// for a session. Prints what is missing and gives the exit code when it cannot be set up.
pub(crate) fn open(
    cfg: Config,
    ui: Ui,
    native_overlay: bool,
) -> Result<(Runtime, Arc<dyn Overlay>), i32> {
    let platform = match native_platform() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("opendive: {e}");
            return Err(2);
        }
    };
    let perms = platform.permissions();
    if !perms.accessibility {
        eprintln!(
            "{} OpenDive needs the Accessibility permission to read and control apps.",
            ui.bad()
        );
        eprintln!("  Open System Settings > Privacy & Security > Accessibility and turn it on for the app you started OpenDive from (your terminal), then run this again.");
        platform.request_permission(PermissionKind::Accessibility);
        return Err(2);
    }
    if !perms.screen_capture && !ui.json {
        eprintln!("{} Screen Recording is off: working from the accessibility listing only, with fixed waits. Run `opendive doctor` to see how to turn it on.", ui.amber("!"));
    }
    let model = match build_model(&cfg) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{} {e}", ui.bad());
            return Err(2);
        }
    };

    let slot: Arc<OnceLock<Engine>> = Arc::new(OnceLock::new());
    let overlay: Arc<dyn Overlay> = if native_overlay {
        let s = slot.clone();
        match NativeOverlay::new(Arc::new(move |ev: OverlayEvent| {
            if let Some(engine) = s.get() {
                match ev {
                    OverlayEvent::Stop => engine.stop(),
                    OverlayEvent::ReviewApproved => engine.review(true),
                    OverlayEvent::ReviewCancelled => engine.review(false),
                }
            }
        })) {
            Ok(o) => o,
            Err(e) => {
                eprintln!(
                    "{} overlay unavailable ({e}); continuing without it",
                    ui.amber("!")
                );
                Arc::new(NullOverlay)
            }
        }
    } else {
        Arc::new(NullOverlay)
    };

    let runtime = Runtime::with_parts(cfg, platform, model, overlay.clone())
        .with_apps(crate::apps_cmd::host());
    let _ = slot.set(runtime.engine.clone());
    Ok((runtime, overlay))
}

async fn session_async(cfg: Config, task: Option<String>, ui: Ui, native_overlay: bool) -> i32 {
    let (runtime, overlay) = match open(cfg, ui, native_overlay) {
        Ok(opened) => opened,
        Err(code) => return code,
    };
    if !ui.json {
        println!(
            "{} {} · {} · {}",
            ui.bold("OpenDive"),
            env!("CARGO_PKG_VERSION"),
            runtime.model.id(),
            runtime.platform.os().code()
        );
    }

    let mut lines = stdin_lines();
    let mut lines_open = true;
    let code = match task {
        Some(task) => {
            if !ui.json {
                println!("{} {}", ui.accent("›"), task);
            }
            let outcome = drive(&runtime, task, &mut lines, &mut lines_open, ui).await;
            ui.outcome(&outcome);
            exit_code(outcome.status)
        }
        None => {
            println!("{}", ui.dim("Type what you want done and press Enter. While it works: type to redirect it, Esc twice or `stop` to stop it. Ctrl-C to quit."));
            let mut last = 0;
            loop {
                print_prompt(&ui);
                let Some(line) = lines.recv().await else {
                    break;
                };
                let task = line.trim().to_string();
                if task.is_empty() {
                    continue;
                }
                if matches!(task.as_str(), "quit" | "exit" | "q") {
                    break;
                }
                let outcome = drive(&runtime, task, &mut lines, &mut lines_open, ui).await;
                ui.outcome(&outcome);
                last = exit_code(outcome.status);
                if !lines_open {
                    break;
                }
            }
            last
        }
    };
    overlay.send(OverlayCmd::Hide);
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    code
}

fn print_prompt(ui: &Ui) {
    use std::io::Write;
    print!("{} ", ui.accent("›"));
    let _ = std::io::stdout().flush();
}

/// Lines typed into the terminal, read on their own thread.
pub(crate) fn stdin_lines() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("opendive-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            loop {
                line.clear();
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx
                            .send(line.trim_end_matches(['\n', '\r']).to_string())
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        })
        .ok();
    rx
}

/// Run one task to its end, printing as it goes and passing typed lines to the session.
pub async fn drive(
    runtime: &Runtime,
    task: String,
    lines: &mut mpsc::UnboundedReceiver<String>,
    lines_open: &mut bool,
    ui: Ui,
) -> Outcome {
    let events = runtime.engine.subscribe();
    let handle = runtime.start(task);
    follow(runtime, events, handle, lines, lines_open, ui).await
}

/// Follow a session that has been started to its end, printing as it goes and passing typed
/// lines to it. `events` must have been subscribed before the session was started.
pub(crate) async fn follow(
    runtime: &Runtime,
    mut events: tokio::sync::broadcast::Receiver<EngineEvent>,
    handle: tokio::task::JoinHandle<Outcome>,
    lines: &mut mpsc::UnboundedReceiver<String>,
    lines_open: &mut bool,
    ui: Ui,
) -> Outcome {
    let mut reviewing = false;
    let mut interrupts = 0u32;
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(EngineEvent::Finished(o)) => {
                    ui.event(&EngineEvent::Finished(o), reviewing);
                    break;
                }
                Ok(ev) => reviewing = ui.event(&ev, reviewing),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            },
            line = lines.recv(), if *lines_open => match line {
                None => *lines_open = false,
                Some(line) => {
                    let text = line.trim();
                    let lower = text.to_lowercase();
                    if reviewing {
                        match lower.as_str() {
                            "" | "y" | "yes" | "ok" => runtime.engine.review(true),
                            "n" | "no" | "cancel" => runtime.engine.review(false),
                            _ => {
                                runtime.engine.review(false);
                                runtime.engine.say(text);
                            }
                        }
                    } else if matches!(lower.as_str(), "stop" | "q" | "quit") {
                        runtime.engine.stop();
                    } else if !text.is_empty() {
                        runtime.engine.say(text);
                    }
                }
            },
            _ = tokio::signal::ctrl_c() => {
                interrupts += 1;
                if interrupts > 1 {
                    std::process::exit(130);
                }
                runtime.engine.stop();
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
