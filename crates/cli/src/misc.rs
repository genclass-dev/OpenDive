// `opendive doctor`, `key`, `config`, `models`, `update`.

use std::io::{IsTerminal, Read};

use opendive_model::{ProviderConfig, Service};
use opendive_runtime::config::{config_path, Config, SettingsError};
use opendive_runtime::{build_model, doctor, keys, native_platform, update};

use crate::term::{ms, Ui};

pub async fn doctor_cmd(
    cfg: Config,
    no_model: bool,
    settings_error: Option<SettingsError>,
    ui: Ui,
) -> i32 {
    if crate::screen_is_off() {
        return 2;
    }
    let platform = match native_platform() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{} {e}", ui.bad());
            return 2;
        }
    };
    let (model, model_error) = if let Some(e) = &settings_error {
        // Which model the file names is not known, so none is tried; the file is listed as
        // the thing to fix.
        (
            None,
            Some(format!(
                "The settings file {} cannot be read ({}). Fix that file or remove it.",
                e.path.display(),
                crate::one_line(&e.reason)
            )),
        )
    } else if no_model {
        (None, None)
    } else {
        match build_model(&cfg) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e.to_string())),
        }
    };
    let provider = cfg.resolved_provider();
    let report = doctor::run(platform, model, model_error).await;
    if ui.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        return if report.problems.is_empty() { 0 } else { 1 };
    }
    let mark = |ok: bool| if ok { ui.ok() } else { ui.bad() };
    println!(
        "{} {} doctor",
        ui.bold("OpenDive"),
        env!("CARGO_PKG_VERSION")
    );
    let displays: Vec<String> = report
        .displays
        .iter()
        .map(|d| {
            format!(
                "{}x{} @{}x {:.0} Hz{}",
                d.bounds.w,
                d.bounds.h,
                d.scale,
                d.refresh_hz,
                if d.main { " (main)" } else { "" }
            )
        })
        .collect();
    println!(
        "  {:<15} {} · {}",
        "System",
        report.os,
        if displays.is_empty() {
            "no display found".to_string()
        } else {
            displays.join(", ")
        }
    );
    println!(
        "  {:<15} {} {}",
        "Accessibility",
        mark(report.permissions.accessibility),
        if report.permissions.accessibility {
            "granted"
        } else {
            "not granted"
        }
    );
    println!(
        "  {:<15} {} {}",
        "Screen capture",
        mark(report.permissions.screen_capture),
        if report.permissions.screen_capture {
            "granted"
        } else {
            "not granted"
        }
    );
    match &report.screen {
        Some(s) => println!(
            "  {:<15} {} {} \"{}\" · {} elements read in {} · encoded in {} · {} chars",
            "Screen read",
            ui.ok(),
            s.app,
            s.window,
            s.elements,
            ms(s.snapshot_ms),
            ms(s.encode_ms),
            s.chars
        ),
        None => println!(
            "  {:<15} {} {}",
            "Screen read",
            ui.bad(),
            report.screen_error
        ),
    }
    let key_state = if provider.service.info().local {
        "no key needed"
    } else if provider.api_key.is_empty() {
        "no key"
    } else {
        "key found"
    };
    if settings_error.is_some() {
        println!(
            "  {:<15} {} not known: the settings file cannot be read",
            "Provider",
            ui.bad()
        );
    } else {
        println!(
            "  {:<15} {} · {} · {}",
            "Provider",
            provider.service.name(),
            provider.effective_base_url(),
            key_state
        );
    }
    match &report.model {
        Some(m) if m.ok => println!(
            "  {:<15} {} {} · first text after {} · whole reply {} · images {}",
            "Model",
            ui.ok(),
            m.id,
            ms(m.first_text_ms),
            ms(m.total_ms),
            if m.vision { "yes" } else { "no" }
        ),
        Some(m) => println!(
            "  {:<15} {} {} · {}",
            "Model",
            ui.bad(),
            m.id,
            if m.error.is_empty() {
                "empty reply"
            } else {
                &m.error
            }
        ),
        None if no_model || settings_error.is_some() => {
            println!("  {:<15} {}", "Model", ui.dim("skipped"))
        }
        None => println!("  {:<15} {} not available", "Model", ui.bad()),
    }
    if report.problems.is_empty() {
        println!("{} Everything is ready. Try: opendive run \"open TextEdit and write a haiku about the sea\"", ui.ok());
        0
    } else {
        println!("{}", ui.bold("To fix:"));
        for p in &report.problems {
            println!("  {} {p}", ui.amber("•"));
        }
        1
    }
}

pub enum KeyCmd {
    Set(String),
    Remove(String),
    List,
}

pub fn key_cmd(cmd: KeyCmd, ui: Ui) -> i32 {
    match cmd {
        KeyCmd::List => {
            let saved = keys::services();
            if saved.is_empty() {
                println!("No saved keys. Save one with: opendive key set openai");
            }
            for s in saved {
                println!("{s}");
            }
            0
        }
        KeyCmd::Remove(service) => {
            // The same check as `key set`. A name that is in the key file is always taken, so
            // an entry written there by hand can still be removed.
            let name = match Service::from_name(&service) {
                Some(svc) => svc.name().to_string(),
                None if keys::services().contains(&service) => service,
                None => return unknown_service(&service, ui),
            };
            match keys::remove(&name) {
                Ok(true) => {
                    println!("{} removed the key for {name}", ui.ok());
                    0
                }
                Ok(false) => {
                    println!("No saved key for {name}.");
                    0
                }
                Err(e) => {
                    eprintln!("{} {e}", ui.bad());
                    1
                }
            }
        }
        KeyCmd::Set(service) => {
            let Some(svc) = Service::from_name(&service) else {
                return unknown_service(&service, ui);
            };
            let key = if std::io::stdin().is_terminal() {
                match rpassword::prompt_password(format!(
                    "Paste the {} API key (it will not be shown): ",
                    svc.name()
                )) {
                    Ok(k) => k,
                    Err(e) => {
                        eprintln!("{} {e}", ui.bad());
                        return 1;
                    }
                }
            } else {
                let mut s = String::new();
                if std::io::stdin().read_to_string(&mut s).is_err() {
                    eprintln!("{} could not read the key from standard input", ui.bad());
                    return 1;
                }
                s
            };
            let key = key.trim();
            if key.is_empty() {
                eprintln!("{} no key given", ui.bad());
                return 1;
            }
            if let Some(why) = key_looks_wrong(key) {
                eprintln!(
                    "{} {why} Nothing was saved. Run the command again, paste the key once and press Enter.",
                    ui.bad()
                );
                return 1;
            }
            let before = default_service();
            match keys::set(svc.name(), key) {
                Ok(()) => {
                    println!(
                        "{} saved the key for {} ({} characters, readable only by you)",
                        ui.ok(),
                        svc.name(),
                        key.chars().count()
                    );
                    if let Some(line) = default_line(svc, before, default_service()) {
                        println!("{line}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("{} {e}", ui.bad());
                    1
                }
            }
        }
    }
}

fn unknown_service(name: &str, ui: Ui) -> i32 {
    eprintln!(
        "{} unknown service \"{name}\". Run `opendive models` for the list.",
        ui.bad()
    );
    2
}

/// The service used when no flag names one: from the settings file, else the environment,
/// else a saved key, else a local Ollama. `None` when the settings file cannot be read.
fn default_service() -> Option<Service> {
    Config::load_checked()
        .ok()
        .map(|loaded| loaded.config.provider.service)
}

/// What to say after a key for `saved` was stored, given the default service before and
/// after: that it is now the default when the key made it so, or where the key is used when
/// another service stays the default.
fn default_line(saved: Service, before: Option<Service>, after: Option<Service>) -> Option<String> {
    let after = after?;
    let name = saved.name();
    if saved == Service::Custom {
        return Some("It is used for the server you name with --base-url URL.".to_string());
    }
    if after == saved {
        return (before != Some(saved)).then(|| format!("{name} is now the default service."));
    }
    Some(format!(
        "The default service is still {}. Pass --provider {name} to use this key.",
        after.name()
    ))
}

pub fn config_cmd(cfg: Config, init: bool, ui: Ui) -> i32 {
    let path = config_path();
    if init {
        if path.exists() {
            println!("{} already exists; edit it directly.", path.display());
            return 0;
        }
        let mut c = cfg.clone();
        if c.provider == ProviderConfig::default() {
            c.provider = ProviderConfig::preset(Service::Ollama);
        }
        return match c.save() {
            Ok(()) => {
                println!("{} wrote {}", ui.ok(), path.display());
                0
            }
            Err(e) => {
                eprintln!("{} {e}", ui.bad());
                1
            }
        };
    }
    println!(
        "{}",
        ui.dim(&format!(
            "# {}{}",
            path.display(),
            if path.exists() {
                ""
            } else {
                " (not created yet: these are the defaults; `opendive config --init` writes them)"
            }
        ))
    );
    print!("{}", cfg.to_toml());
    0
}

/// What `opendive models` prints in the model column for a service.
fn model_cell(model: &'static str) -> &'static str {
    if model.is_empty() {
        "(set with --model)"
    } else {
        model
    }
}

/// The header and the rows of `opendive models` share these widths: each column is as wide
/// as its longest entry, so a long model id does not push the rest of its row out of line.
fn models_widths() -> (usize, usize, usize) {
    let mut widths = (
        "provider".len(),
        "default model".len(),
        "key variable".len(),
    );
    for svc in Service::all().filter(|s| !matches!(s, Service::Mock)) {
        let info = svc.info();
        widths.0 = widths.0.max(info.name.len());
        widths.1 = widths.1.max(model_cell(info.model).len());
        widths.2 = widths.2.max(info.key_env.first().map_or(0, |v| v.len()));
    }
    widths
}

/// `opendive forget`: drop everything remembered about earlier requests.
pub fn forget_cmd(ui: Ui) -> i32 {
    let store = opendive_runtime::habits::FileHabits::open();
    let n = store.clear();
    if ui.json {
        println!("{}", serde_json::json!({ "forgotten": n }));
    } else if n == 0 {
        println!("Nothing was remembered.");
    } else {
        println!(
            "{} forgot how {} request{} {} carried out",
            ui.ok(),
            n,
            if n == 1 { "" } else { "s" },
            if n == 1 { "was" } else { "were" }
        );
    }
    0
}

pub fn models_cmd(ui: Ui) -> i32 {
    let (name_w, model_w, var_w) = models_widths();
    println!(
        "{}",
        ui.bold(&format!(
            "{:<name_w$} {:<model_w$} {:<var_w$} {}",
            "provider", "default model", "key variable", "key"
        ))
    );
    for svc in Service::all() {
        let info = svc.info();
        if matches!(svc, Service::Mock) {
            continue;
        }
        let var = info.key_env.first().copied().unwrap_or("");
        let found = info.local
            || info
                .key_env
                .iter()
                .any(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()))
            || keys::get(info.name).is_some();
        let state = if info.local {
            ui.dim("local, no key")
        } else if found {
            ui.green("found")
        } else {
            ui.dim("not set")
        };
        println!(
            "{:<name_w$} {:<model_w$} {:<var_w$} {}",
            info.name,
            model_cell(info.model),
            var,
            state
        );
    }
    println!(
        "{}",
        ui.dim("Any other OpenAI-compatible server: --base-url http://host:port/v1 --model NAME")
    );
    0
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// `opendive update`: move to the newest release, or with `--check` only report it.
pub async fn update_cmd(check_only: bool, ui: Ui) -> i32 {
    let found = match update::check(VERSION).await {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{} {e}", ui.bad());
            return 1;
        }
    };
    if ui.json && check_only {
        println!(
            "{}",
            serde_json::to_string_pretty(&found).unwrap_or_default()
        );
        return 0;
    }
    match found {
        update::Check::UpToDate { current, .. } => {
            println!("{} OpenDive {current} is the newest version.", ui.ok());
            0
        }
        update::Check::NoBuild { latest, platform } => {
            println!("OpenDive {latest} is out, but it has no build for this computer ({platform}). Build it from source: cargo install --git https://github.com/genclass-dev/OpenDive opendive-cli");
            0
        }
        update::Check::Available(u) => {
            println!(
                "OpenDive {} is available (this is {VERSION}).",
                ui.bold(&u.version)
            );
            if !u.notes.trim().is_empty() {
                for line in u.notes.lines().take(12) {
                    println!("  {}", ui.dim(line));
                }
            }
            if check_only {
                println!("Run {} to install it.", ui.bold("opendive update"));
                return 0;
            }
            println!(
                "{}",
                ui.dim(&format!(
                    "Downloading {:.1} MB and checking it",
                    u.size as f64 / 1_048_576.0
                ))
            );
            let program = match update::download(&u).await {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{} {e}", ui.bad());
                    return 1;
                }
            };
            match update::install(&program) {
                Ok(path) => {
                    println!("{} Updated to {}. ({})", ui.ok(), u.version, path.display());
                    0
                }
                Err(e) => {
                    eprintln!("{} {e}", ui.bad());
                    1
                }
            }
        }
    }
}

/// A background update that started with this run.
pub struct PendingUpdate {
    found: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: std::thread::JoinHandle<Option<String>>,
}

/// Start the automatic update, at most once every few hours and only when the settings allow
/// it. It runs beside the task and never delays it.
pub fn auto_update(cfg: &Config) -> Option<PendingUpdate> {
    if !cfg.auto_update || std::env::var_os("OPENDIVE_NO_UPDATE").is_some() || !update::due() {
        return None;
    }
    let found = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = found.clone();
    let handle = std::thread::Builder::new()
        .name("opendive-update".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            rt.block_on(async {
                let update::Check::Available(u) = update::check(VERSION).await.ok()? else {
                    return None;
                };
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                let program = update::download(&u).await.ok()?;
                update::install(&program).ok()?;
                Some(u.version)
            })
        })
        .ok()?;
    Some(PendingUpdate { found, handle })
}

/// After the task: if a newer version was found, let its install finish and say so.
pub fn finish_auto_update(pending: Option<PendingUpdate>, ui: Ui) {
    let Some(p) = pending else { return };
    if !p.found.load(std::sync::atomic::Ordering::SeqCst) && !p.handle.is_finished() {
        // Still asking the release page. Not worth waiting for; the next run will ask again.
        return;
    }
    if let Ok(Some(version)) = p.handle.join() {
        eprintln!(
            "{}",
            ui.dim(&format!(
                "OpenDive updated itself to {version}. It is in use from the next run."
            ))
        );
    }
}

/// A reason to refuse what was pasted, when it cannot be one key.
///
/// The key is not shown while it is pasted, so a second paste "to be sure" is easy to make;
/// it gives two keys in a row, which the service refuses with a message about a wrong key.
fn key_looks_wrong(key: &str) -> Option<String> {
    let n = key.chars().count();
    if key.chars().any(char::is_whitespace) {
        return Some(format!(
            "What was pasted has a space or a line break in it ({n} characters), so it is not one key."
        ));
    }
    // A key that starts again inside itself: the same key twice, or a cut-off paste and
    // then a whole one.
    let head: String = key.chars().take(8).collect();
    if n >= 24 && key[head.len()..].contains(&head) {
        return Some(format!(
            "That looks like two keys pasted one after the other ({n} characters)."
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_pasted_twice_or_with_a_break_in_it_is_refused() {
        let one = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
        assert_eq!(key_looks_wrong(one), None);
        // Twice in a row, and a cut-off paste followed by a whole one.
        let twice = format!("{one}{one}");
        assert!(key_looks_wrong(&twice).unwrap().contains("two keys"));
        let cut = format!("{}{one}", &one[..20]);
        let why = key_looks_wrong(&cut).unwrap();
        assert!(
            why.contains("two keys") && why.contains("64 characters"),
            "{why}"
        );
        // A line break or a space in the middle.
        assert!(key_looks_wrong("sk-abc\ndef")
            .unwrap()
            .contains("line break"));
        assert!(key_looks_wrong("sk-abc def").is_some());
        // Short keys and keys with no prefix are left alone.
        assert_eq!(key_looks_wrong("abc"), None);
        assert_eq!(key_looks_wrong("9f3c1a7e5b2d8064c1e7a39b5d2f8046"), None);
        // The reason never repeats the key.
        assert!(!key_looks_wrong(&twice).unwrap().contains("AbCd"));
    }

    #[test]
    fn saving_a_key_says_which_service_is_the_default_when_that_changed() {
        use Service::{Anthropic, Custom, Ollama, OpenAi};
        // The key made its service the default.
        assert_eq!(
            default_line(OpenAi, Some(Ollama), Some(OpenAi)).as_deref(),
            Some("openai is now the default service.")
        );
        // It already was: nothing to add.
        assert_eq!(default_line(OpenAi, Some(OpenAi), Some(OpenAi)), None);
        assert_eq!(default_line(Ollama, Some(Ollama), Some(Ollama)), None);
        // Something else names the default (a settings file, a key variable, an earlier key).
        assert_eq!(
            default_line(OpenAi, Some(Anthropic), Some(Anthropic)).as_deref(),
            Some("The default service is still anthropic. Pass --provider openai to use this key.")
        );
        // A key for `custom` names no server.
        assert_eq!(
            default_line(Custom, Some(Ollama), Some(Ollama)).as_deref(),
            Some("It is used for the server you name with --base-url URL.")
        );
        // The settings file cannot be read: the default is not known, so nothing is claimed.
        assert_eq!(default_line(OpenAi, None, None), None);
    }

    #[test]
    fn the_models_table_is_as_wide_as_its_longest_entries() {
        let (name_w, model_w, var_w) = models_widths();
        for svc in Service::all().filter(|s| !matches!(s, Service::Mock)) {
            let info = svc.info();
            assert!(info.name.len() <= name_w, "{}", info.name);
            assert!(model_cell(info.model).len() <= model_w, "{}", info.name);
            if let Some(var) = info.key_env.first() {
                assert!(var.len() <= var_w, "{}", info.name);
            }
        }
        assert_eq!(model_cell(""), "(set with --model)");
    }
}
