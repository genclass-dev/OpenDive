// `opendive apps`: the mini apps the agent (or the user, with `apps new`) has had written.
// A mini app is a small program that keeps running in a browser page on this computer and
// reacts to the camera or the microphone with MediaPipe, without any model call.
// Invariants: only `new`, `change` and `sound` ask the model for anything; nothing here
// opens a camera; `serve` is the one long-running command, and it is what the other commands
// start in the background when no server is running.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use opendive_apps::{AppEvent, Apps, Manifest, Runner, ServeOpts, Server};
use opendive_runtime::apps::{ensure_server, user_apps, vendor_dir, wants_computer, Host, Maker};
use opendive_runtime::{build_model, Config};

use crate::term::Ui;

/// What `opendive apps` was asked to do.
pub enum AppsCmd {
    List,
    New {
        request: String,
        no_open: bool,
    },
    Open {
        name: String,
    },
    Show {
        name: String,
    },
    Change {
        name: String,
        change: String,
    },
    Sound {
        name: String,
        file: PathBuf,
    },
    Allow {
        name: String,
        what: String,
        off: bool,
    },
    Remove {
        name: String,
    },
    Serve {
        port: u16,
        idle_exit: Option<u64>,
    },
    Stop,
}

/// The arguments the background server is started with. It ends by itself once no page has
/// been heard from for this many minutes.
const BACKGROUND: [&str; 4] = ["apps", "serve", "--idle-exit", "20"];

/// How long a task that a mini app asked for may take.
const TASK_LIMIT: Duration = Duration::from_secs(120);

/// How often one version of a mini app is rewritten after it failed.
const MENDS: u8 = 2;

/// The maker the agent uses on the real screen: pages are served by a background process.
pub fn host() -> Host {
    Host::own_process(&BACKGROUND)
}

pub async fn apps_cmd(cfg: Config, cmd: AppsCmd, ui: Ui) -> i32 {
    let apps = user_apps();
    match cmd {
        AppsCmd::List => list(&apps, ui),
        AppsCmd::Show { name } => show(&apps, &name, ui),
        AppsCmd::Allow { name, what, off } => allow(&apps, &name, &what, off, ui),
        AppsCmd::Remove { name } => remove(&apps, &name, ui),
        AppsCmd::Stop => stop(&apps, ui),
        AppsCmd::Open { name } => open(&apps, &name, ui).await,
        AppsCmd::Serve { port, idle_exit } => serve(cfg, apps, port, idle_exit, ui).await,
        AppsCmd::New { request, no_open } => new(cfg, apps, &request, no_open, ui).await,
        AppsCmd::Change { name, change } => change_cmd(cfg, apps, &name, &change, ui).await,
        AppsCmd::Sound { name, file } => sound(cfg, apps, &name, &file, ui).await,
    }
}

fn list(apps: &Apps, ui: Ui) -> i32 {
    let all = apps.list();
    if ui.json {
        println!(
            "{}",
            serde_json::json!({ "apps": all.iter().map(as_json).collect::<Vec<_>>() })
        );
        return 0;
    }
    if all.is_empty() {
        println!("No mini apps yet. Have one written, for example:");
        println!("  opendive apps new \"say do your work when I look away from the screen\"");
        return 0;
    }
    let width = all.iter().map(|m| m.name.len()).max().unwrap_or(4).max(4);
    for m in &all {
        let mut tail = m.needs.join(", ");
        if wants_computer(m) {
            tail.push_str(" (the computer is not allowed yet)");
        }
        println!(
            "{:<width$}  {}  {}",
            ui.bold(&m.name),
            m.about,
            ui.dim(&format!("[{tail}]"))
        );
    }
    println!();
    println!("Open one with: opendive apps open NAME");
    0
}

fn as_json(m: &Manifest) -> serde_json::Value {
    serde_json::json!({
        "name": m.name,
        "about": m.about,
        "request": m.request,
        "needs": m.needs,
        "allowed": m.allowed,
        "version": m.version,
    })
}

fn show(apps: &Apps, name: &str, ui: Ui) -> i32 {
    let Some(app) = apps.get(name) else {
        return missing(name, ui);
    };
    if ui.json {
        let mut v = as_json(&app.manifest);
        v["code"] = serde_json::Value::String(app.code);
        println!("{v}");
    } else {
        print!("{}", app.code);
        if !app.code.ends_with('\n') {
            println!();
        }
    }
    0
}

fn missing(name: &str, ui: Ui) -> i32 {
    eprintln!(
        "{} there is no mini app named {name}. `opendive apps` lists them.",
        ui.bad()
    );
    1
}

fn allow(apps: &Apps, name: &str, what: &str, off: bool, ui: Ui) -> i32 {
    if apps.get(name).is_none() {
        return missing(name, ui);
    }
    match apps.allow(name, what, !off) {
        Ok(_) if off => {
            println!("{} {name} may no longer use: {what}", ui.ok());
            0
        }
        Ok(_) => {
            println!("{} {name} may now use: {what}", ui.ok());
            if what == "computer" {
                println!("  It can ask OpenDive to carry out tasks on this computer while its page is running.");
                println!("  Take that back with: opendive apps allow {name} computer --off");
            }
            0
        }
        Err(why) => {
            eprintln!("{} {why}", ui.bad());
            1
        }
    }
}

fn remove(apps: &Apps, name: &str, ui: Ui) -> i32 {
    match apps.remove(name) {
        Ok(true) => {
            println!("{} removed {name}", ui.ok());
            0
        }
        Ok(false) => missing(name, ui),
        Err(why) => {
            eprintln!("{} {why}", ui.bad());
            1
        }
    }
}

fn stop(apps: &Apps, ui: Ui) -> i32 {
    let Some(running) = opendive_apps::running(apps.dir()) else {
        println!("No mini app server is running.");
        return 0;
    };
    if running.pid == std::process::id() || !end_process(running.pid) {
        eprintln!(
            "{} could not stop the server (process {}).",
            ui.bad(),
            running.pid
        );
        return 1;
    }
    println!("{} stopped the mini app server", ui.ok());
    println!("  Pages that are open keep running until you close them, but can no longer load sounds or act on the computer.");
    0
}

/// Ask a process of ours to end.
fn end_process(pid: u32) -> bool {
    use std::process::{Command, Stdio};
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("kill");
        c.arg(pid.to_string());
        c
    };
    #[cfg(not(unix))]
    let mut cmd = {
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/F"]);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The address of an app's page, with the background server started when there is none.
async fn address(apps: &Apps, name: &str) -> Result<String, String> {
    let Host::Process { exe, args } = host() else {
        return Err("cannot find this program's own file to start the server with".into());
    };
    let running = ensure_server(apps.dir(), &exe, &args).await?;
    Ok(opendive_apps::url_for(&running, name))
}

async fn open(apps: &Apps, name: &str, ui: Ui) -> i32 {
    if apps.get(name).is_none() {
        return missing(name, ui);
    }
    let url = match address(apps, name).await {
        Ok(url) => url,
        Err(why) => {
            eprintln!("{} {why}", ui.bad());
            return 1;
        }
    };
    if ui.json {
        println!("{}", serde_json::json!({ "name": name, "url": url }));
        return 0;
    }
    if let Err(why) = opendive_apps::open_in_browser(&url) {
        eprintln!(
            "{} could not open the browser ({why}). The page is at:",
            ui.amber("!")
        );
        println!("{url}");
        return 1;
    }
    println!(
        "{} opened {name} in the browser. Press Start on that page.",
        ui.ok()
    );
    0
}

fn maker(cfg: &Config, apps: Apps, ui: Ui) -> Result<Maker, i32> {
    match build_model(cfg) {
        Ok(model) => Ok(Maker::new(model, apps, Host::Nowhere)),
        Err(e) => {
            eprintln!("{} {e}", ui.bad());
            Err(2)
        }
    }
}

fn describe(m: &Manifest, ui: Ui) {
    println!("{} {}  {}", ui.ok(), ui.bold(&m.name), m.about);
    println!("  uses: {}", m.needs.join(", "));
    if wants_computer(m) {
        println!(
            "  It wants to act on this computer. That stays off until you run: opendive apps allow {} computer",
            m.name
        );
    }
}

async fn new(cfg: Config, apps: Apps, request: &str, no_open: bool, ui: Ui) -> i32 {
    if request.trim().is_empty() {
        eprintln!("Say what it should do, for example:");
        eprintln!("  opendive apps new \"say do your work when I look away from the screen\"");
        return 2;
    }
    let maker = match maker(&cfg, apps.clone(), ui) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if !ui.json {
        println!("{}", ui.dim("Writing it..."));
    }
    let started = Instant::now();
    let made = match maker.make(request).await {
        Ok(m) => m,
        Err(why) => {
            eprintln!("{} {why}", ui.bad());
            return 1;
        }
    };
    if ui.json {
        let mut v = as_json(&made);
        v["ms"] = serde_json::json!(started.elapsed().as_millis() as u64);
        println!("{v}");
    } else {
        describe(&made, ui);
        println!(
            "  {}",
            ui.dim(&format!(
                "written in {:.1} s; see it with: opendive apps show {}",
                started.elapsed().as_secs_f32(),
                made.name
            ))
        );
    }
    if no_open || ui.json {
        return 0;
    }
    open(&apps, &made.name, ui).await
}

async fn change_cmd(cfg: Config, apps: Apps, name: &str, change: &str, ui: Ui) -> i32 {
    if apps.get(name).is_none() {
        return missing(name, ui);
    }
    if change.trim().is_empty() {
        eprintln!("Say what should be different, for example:");
        eprintln!("  opendive apps change {name} \"wait three seconds before saying it\"");
        return 2;
    }
    let maker = match maker(&cfg, apps, ui) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if !ui.json {
        println!("{}", ui.dim("Rewriting it..."));
    }
    match maker.change(name, change).await {
        Ok(m) => {
            if ui.json {
                println!("{}", as_json(&m));
            } else {
                describe(&m, ui);
                println!(
                    "  Reload its page (or run: opendive apps open {name}) to use the new one."
                );
            }
            0
        }
        Err(why) => {
            eprintln!("{} {why}", ui.bad());
            1
        }
    }
}

async fn sound(cfg: Config, apps: Apps, name: &str, file: &Path, ui: Ui) -> i32 {
    if apps.get(name).is_none() {
        return missing(name, ui);
    }
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{} cannot read {}: {e}", ui.bad(), file.display());
            return 1;
        }
    };
    let file_name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let kept = match apps.add_file(name, &file_name, &bytes) {
        Ok(path) => path,
        Err(why) => {
            eprintln!("{} {why}", ui.bad());
            return 1;
        }
    };
    let kept_name = kept
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or(file_name);
    println!("{} added the sound as files/{kept_name}", ui.ok());
    let change = format!(
        "The app now has the sound file \"files/{kept_name}\". Play it with od.play(\"files/{kept_name}\") wherever the app spoke or made a sound to get the user's attention. Change nothing else."
    );
    change_cmd(cfg, apps, name, &change, ui).await
}

/// Carries out what a mini app asks for by running this program again with the task.
struct RunTask {
    exe: PathBuf,
}

#[async_trait]
impl Runner for RunTask {
    async fn run(&self, _app: &str, task: &str) -> Result<String, String> {
        let exe = self.exe.clone();
        let task = task.to_string();
        tokio::task::spawn_blocking(move || run_task(&exe, &task))
            .await
            .map_err(|e| e.to_string())?
    }
}

/// Run `opendive --json run TASK` and give its one-line result.
fn run_task(exe: &Path, task: &str) -> Result<String, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(exe)
        .args(["--json", "run", task])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start the task: {e}"))?;
    let mut out = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(out) = out.as_mut() {
            let _ = out.read_to_string(&mut text);
        }
        text
    });
    let deadline = Instant::now() + TASK_LIMIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the task took too long and was stopped".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let text = reader.join().unwrap_or_default();
    match finished(&text) {
        Some((true, summary)) => Ok(summary),
        Some((false, summary)) => Err(if summary.is_empty() {
            "the task did not finish".into()
        } else {
            summary
        }),
        None if status.success() => Ok(String::new()),
        None => Err("the task could not be run here".into()),
    }
}

/// The last "Finished" event in a `--json` run: whether it was done, and its summary.
fn finished(out: &str) -> Option<(bool, String)> {
    out.lines().rev().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        let f = v.get("Finished")?;
        let done = f.get("status").and_then(|s| s.as_str()) == Some("Done");
        let summary = f
            .get("summary")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_string();
        Some((done, summary))
    })
}

async fn serve(cfg: Config, apps: Apps, port: u16, idle_exit: Option<u64>, ui: Ui) -> i32 {
    if let Some(running) = opendive_apps::running(apps.dir()) {
        println!(
            "Mini apps are already being served on port {} (process {}). Stop that one with: opendive apps stop",
            running.port, running.pid
        );
        return 0;
    }
    let runner: Option<Arc<dyn Runner>> = std::env::current_exe()
        .ok()
        .map(|exe| Arc::new(RunTask { exe }) as Arc<dyn Runner>);
    let server = match Server::start(
        apps.clone(),
        ServeOpts {
            port,
            cache_dir: vendor_dir(),
            runner,
            offline: false,
        },
    )
    .await
    {
        Ok(s) => s,
        Err(why) => {
            eprintln!("{} {why}", ui.bad());
            return 1;
        }
    };
    println!("Serving mini apps on http://127.0.0.1:{}", server.port());
    println!(
        "{}",
        ui.dim("Open one with: opendive apps open NAME. Ctrl-C ends this.")
    );
    // A mini app that fails when it runs is rewritten by the model that wrote it, when a
    // model is set up. Without one the failure is only shown.
    let mender = build_model(&cfg)
        .ok()
        .map(|model| Arc::new(Maker::new(model, apps.clone(), Host::Nowhere)));
    let mut mended: HashMap<(String, u32), u8> = HashMap::new();
    let mut events = server.events();
    loop {
        let event = tokio::select! {
            event = events.recv() => event,
            // Ctrl-C ends it the tidy way, so the note that says where it runs is removed.
            _ = tokio::signal::ctrl_c() => break,
            _ = tokio::time::sleep(Duration::from_secs(20)) => {
                match idle_exit {
                    // An open page asks about its app once a minute.
                    Some(minutes) if server.quiet_for() >= Duration::from_secs(minutes * 60) => {
                        break
                    }
                    _ => continue,
                }
            }
        };
        match event {
            Ok(AppEvent::Log { app, level, text }) => {
                if level == "info" {
                    println!("{} {text}", ui.dim(&format!("{app}:")));
                } else {
                    println!("{} {} {text}", ui.dim(&format!("{app}:")), ui.amber(&level));
                }
            }
            Ok(AppEvent::State { app, state, detail }) => {
                if state != "error" {
                    if detail.is_empty() {
                        println!("{} {state}", ui.dim(&format!("{app}:")));
                    } else {
                        println!("{} {state} ({detail})", ui.dim(&format!("{app}:")));
                    }
                    continue;
                }
                println!(
                    "{} {} {detail}",
                    ui.dim(&format!("{app}:")),
                    ui.red("failed:")
                );
                let Some(mender) = mender.clone() else {
                    continue;
                };
                let Some(version) = apps.get(&app).map(|a| a.manifest.version) else {
                    continue;
                };
                let tries = mended.entry((app.clone(), version)).or_insert(0);
                if *tries >= MENDS || detail.trim().is_empty() {
                    continue;
                }
                *tries += 1;
                // A rewrite is a new version, so it gets its own count; carry this one over
                // so that a program the model cannot get right is not rewritten for ever.
                let carried = *tries;
                let problem = format!("It failed when it ran in the page. The error was: {detail}");
                match mender.change(&app, &problem).await {
                    Ok(next) => {
                        mended.insert((app.clone(), next.version), carried);
                        println!(
                            "{} rewritten after that failure; its page loads the new one by itself",
                            ui.dim(&format!("{app}:"))
                        );
                    }
                    Err(why) => println!(
                        "{} could not be rewritten: {why}",
                        ui.dim(&format!("{app}:"))
                    ),
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
    server.stop().await;
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_result_of_a_task_is_read_from_its_last_finished_line() {
        let out = "{\"Phase\":\"Thinking\"}\n{\"Finished\":{\"status\":\"Done\",\"summary\":\"Opened Notes\",\"turns\":1,\"actions\":1,\"total_ms\":900}}\n";
        assert_eq!(finished(out), Some((true, "Opened Notes".into())));
        let out = "{\"Finished\":{\"status\":\"Failed\",\"summary\":\"no key\"}}\nnot json\n";
        assert_eq!(finished(out), Some((false, "no key".into())));
        assert_eq!(finished("nothing here\n"), None);
    }
}
