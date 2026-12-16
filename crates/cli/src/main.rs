// The `opendive` command: a live session on the real screen, plus the tools around it.
// Invariants: a task is only ever started by `opendive run "..."` or typed at the prompt of
// bare `opendive`, so a mistyped command is an error and never a task; the commands that act
// (`run`, the prompt, `demo`, `bench`) and `config` stop when the settings file cannot be
// read, instead of going on with the defaults.

mod apps_cmd;
mod bench_cmd;
mod listen;
mod misc;
mod run;
mod state;
mod term;

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use opendive_core::engine::Vision;
use opendive_model::{ProviderConfig, Service};
use opendive_runtime::config::SettingsError;
use opendive_runtime::{Config, Pointer, SpeedTier};

use term::Ui;

#[derive(Parser)]
#[command(name = "opendive", version, about = "An open-source agent that sees your screen and works your computer in real time, with any model.", long_about = None)]
struct Cli {
    #[command(flatten)]
    opts: Opts,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Args, Clone)]
struct Opts {
    /// Model service: openai, anthropic, openrouter, groq, cerebras, gemini, xai, mistral, deepseek, together, fireworks, azure, ollama, lmstudio, llamacpp, vllm, custom
    #[arg(long, global = true)]
    provider: Option<String>,
    /// Model id, or provider/model (for example anthropic/claude-haiku-5-5)
    #[arg(short, long, global = true)]
    model: Option<String>,
    /// Base URL of any OpenAI-compatible server
    #[arg(long, global = true)]
    base_url: Option<String>,
    #[arg(long, global = true, value_enum)]
    speed: Option<SpeedArg>,
    #[arg(long, global = true, value_enum)]
    pointer: Option<PointerArg>,
    /// Pictures for the model: off, auto (a small one of what the text cannot describe, a full one when asked), always
    #[arg(long, global = true, value_enum)]
    vision: Option<VisionArg>,
    /// Do not pause before sending, deleting or running commands (payments still wait for a yes)
    #[arg(long, global = true)]
    no_review: bool,
    /// Do not draw the on-screen overlay
    #[arg(long, global = true)]
    no_overlay: bool,
    /// Do not start requests from memory, and learn nothing from this one
    #[arg(long, global = true)]
    no_remember: bool,
    /// Machine-readable output
    #[arg(long, global = true)]
    json: bool,
    /// Print where the time of every turn went
    #[arg(long, global = true)]
    timing: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum SpeedArg {
    Default,
    Fastest,
}

#[derive(Clone, Copy, ValueEnum)]
enum PointerArg {
    Careful,
    Normal,
    Quick,
}

#[derive(Clone, Copy, ValueEnum)]
enum VisionArg {
    Off,
    Auto,
    Always,
}

#[derive(Subcommand)]
enum Cmd {
    /// Do a task on this computer: opendive run "open Notes and start a shopping list"
    Run {
        /// What to do, in plain words
        task: Vec<String>,
    },
    /// Say tasks instead of typing them: speak, and it starts when you stop
    Listen {
        /// Take one request and exit
        #[arg(long)]
        once: bool,
        /// A recording to use in place of the microphone (WAV)
        #[arg(long)]
        file: Option<PathBuf>,
        /// Use a practice desktop instead of this computer: note, settings, export, search, form, tabs or look
        #[arg(long)]
        practice: Option<String>,
        /// Close the microphone while a task runs, so nothing you say (or play aloud) can interrupt it
        #[arg(long)]
        no_interrupt: bool,
        /// A second recording, played while the task runs as if you spoke over it (WAV)
        #[arg(long, requires = "file")]
        then: Option<PathBuf>,
        /// Milliseconds after the task's first action at which the second recording starts
        #[arg(long, default_value_t = 0, requires = "then")]
        then_after: u64,
        /// Play the recording as a microphone would hear it: wait for a voice, end on silence
        #[arg(long, requires = "file")]
        as_mic: bool,
        /// Speak the answers aloud (it is silent otherwise)
        #[arg(long)]
        speak: bool,
    },
    /// Check permissions, screen reading speed and the model connection
    Doctor {
        /// Skip the model check
        #[arg(long)]
        no_model: bool,
    },
    /// Print what the model would read about the screen right now
    State {
        /// Keep printing changes as they happen
        #[arg(long)]
        watch: bool,
        /// Seconds to wait first, so you can switch to another app
        #[arg(long, default_value_t = 0.0)]
        delay: f32,
        /// Also save a screenshot to this file
        #[arg(long)]
        shot: Option<PathBuf>,
        /// Leave out plain text, list controls only
        #[arg(long)]
        no_text: bool,
        /// Most elements to list
        #[arg(long)]
        max: Option<usize>,
    },
    /// Time the loop on a practice desktop (touches nothing real)
    Bench {
        /// Only the scripted floor, no model
        #[arg(long)]
        floor: bool,
        /// Runs per scenario
        #[arg(long, default_value_t = 1)]
        runs: u32,
        /// One scenario: note, settings, export, search, form, tabs, look
        #[arg(long)]
        scenario: Option<String>,
    },
    /// Watch your model do one task on a practice desktop (touches nothing real)
    Demo {
        /// note, settings, export, search, form, tabs or look
        scenario: Option<String>,
        /// Do the task a second time on a fresh practice desktop, starting from memory
        #[arg(long)]
        again: bool,
    },
    /// Forget how earlier requests were carried out
    Forget,
    /// Mini apps: small programs the agent writes that keep running (camera, microphone, timers)
    Apps {
        #[command(subcommand)]
        cmd: Option<AppsSub>,
    },
    /// Save, remove or list API keys
    Key {
        #[command(subcommand)]
        cmd: KeySub,
    },
    /// Show the settings, or write the settings file
    Config {
        /// Write the settings file with the current values
        #[arg(long)]
        init: bool,
    },
    /// List the model services OpenDive knows
    Models,
    /// Move to the newest release now
    Update {
        /// Only say whether a newer version exists
        #[arg(long)]
        check: bool,
    },
}

#[derive(Subcommand)]
enum AppsSub {
    /// List the mini apps
    List,
    /// Have one written: opendive apps new "say do your work when I look away"
    New {
        /// What it should do, in plain words
        #[arg(required = true)]
        request: Vec<String>,
        /// Write it, but do not open its page
        #[arg(long)]
        no_open: bool,
    },
    /// Open one in the browser
    Open { name: String },
    /// Print the program
    Show { name: String },
    /// Have one rewritten: opendive apps change focus-guard "wait three seconds first"
    Change {
        name: String,
        /// What should be different
        #[arg(required = true)]
        change: Vec<String>,
    },
    /// Give one a sound file to play: opendive apps sound focus-guard clip.mp3
    Sound { name: String, file: PathBuf },
    /// Let one act on this computer (or take that back with --off)
    Allow {
        name: String,
        /// What to allow
        #[arg(default_value = "computer")]
        what: String,
        /// Take it back
        #[arg(long)]
        off: bool,
    },
    /// Remove one
    #[command(alias = "rm")]
    Remove { name: String },
    /// Serve the pages in this terminal (normally started in the background when needed)
    Serve {
        /// Port to listen on (0: 47800 or the next free one)
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// End after this many minutes without a sign of life from any page
        #[arg(long, hide = true)]
        idle_exit: Option<u64>,
    },
    /// Stop the background server
    Stop,
}

#[derive(Subcommand)]
enum KeySub {
    /// Save a key: opendive key set openai
    Set { service: String },
    /// Remove a saved key
    Rm { service: String },
    /// List the services that have a saved key
    List,
}

/// The settings with the command-line flags applied, and what reading the file turned up.
struct Settings {
    cfg: Config,
    /// One sentence for each setting in the file that this version does not know.
    warnings: Vec<String>,
    /// The settings file is there but cannot be read. `cfg` then holds the defaults, for the
    /// commands that do not depend on the file.
    file_error: Option<SettingsError>,
}

fn settings(opts: &Opts) -> Result<Settings, String> {
    let (cfg, warnings, file_error) = match Config::load_checked() {
        Ok(loaded) => (loaded.config, loaded.warnings, None),
        Err(e) => (Config::from_env(), Vec::new(), Some(e)),
    };
    Ok(Settings {
        cfg: apply_flags(cfg, opts)?,
        warnings,
        file_error,
    })
}

/// `cfg` with the command-line flags applied.
fn apply_flags(mut cfg: Config, opts: &Opts) -> Result<Config, String> {
    let mut model = opts.model.clone();
    if let Some(name) = &opts.provider {
        cfg.provider = ProviderConfig::named(name).ok_or_else(|| {
            format!("unknown provider \"{name}\". Run `opendive models` for the list.")
        })?;
    } else if let Some(m) = &model {
        // provider/model, unless the current service's own model ids are written that way.
        let namespaced = cfg.provider.service.info().model.contains('/');
        if let Some((head, rest)) = m.split_once('/') {
            if let Some(svc) = Service::from_name(head) {
                if !namespaced && !rest.is_empty() {
                    if cfg.provider.service != svc {
                        cfg.provider = ProviderConfig::preset(svc);
                    }
                    model = Some(rest.to_string());
                }
            }
        }
    }
    if let Some(url) = &opts.base_url {
        if opts.provider.is_none()
            && cfg.provider.service.info().base_url != url.trim_end_matches('/')
        {
            // Another server than the chosen service's own. The key found for that service
            // (in its environment variable, say) is not sent there: the key stays empty, so
            // only OPENDIVE_API_KEY or a key saved for `custom` is used (`resolved_provider`).
            cfg.provider = ProviderConfig::custom(url.clone());
        } else {
            cfg.provider.base_url = url.clone();
        }
    }
    if let Some(m) = model {
        cfg.provider.model = m;
    }
    if let Some(s) = opts.speed {
        cfg.speed = match s {
            SpeedArg::Default => SpeedTier::Default,
            SpeedArg::Fastest => SpeedTier::Fastest,
        };
    }
    if let Some(p) = opts.pointer {
        cfg.pointer = match p {
            PointerArg::Careful => Pointer::Careful,
            PointerArg::Normal => Pointer::Normal,
            PointerArg::Quick => Pointer::Quick,
        };
    }
    if let Some(v) = opts.vision {
        cfg.vision = match v {
            VisionArg::Off => Vision::Off,
            VisionArg::Auto => Vision::Auto,
            VisionArg::Always => Vision::Always,
        };
    }
    if opts.no_review {
        cfg.review = false;
    }
    if opts.no_overlay {
        cfg.overlay = false;
    }
    if opts.no_remember {
        cfg.remember = false;
    }
    Ok(cfg)
}

fn block_on<F: std::future::Future<Output = i32>>(f: F) -> i32 {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(f),
        Err(e) => {
            eprintln!("opendive: cannot start: {e}");
            1
        }
    }
}

/// When the reader of standard output goes away (`opendive models | head -1`), end quietly the
/// way other command-line tools do, instead of with a panic from the next print. Rust starts
/// every program with SIGPIPE ignored; this puts the system's default action back.
#[cfg(unix)]
fn end_quietly_on_a_closed_pipe() {
    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    // SIGPIPE is 13 on every Unix system Rust runs on; SIG_DFL is the null handler.
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    // SAFETY: `signal` is the C library's own function with this signature, and setting a
    // signal back to its default action has no other effect on the process.
    unsafe {
        signal(SIGPIPE, SIG_DFL);
    }
}

#[cfg(not(unix))]
fn end_quietly_on_a_closed_pipe() {}

/// Whether everything that reads or controls the real screen is switched off. Set
/// `OPENDIVE_NO_SCREEN` (to anything) in tests and scripts that must never start a session,
/// read the screen or ask for a permission: `run`, the prompt, `state` and `doctor` then stop
/// with exit code 2 before they do anything.
pub(crate) fn screen_is_off() -> bool {
    if std::env::var_os("OPENDIVE_NO_SCREEN").is_none() {
        return false;
    }
    eprintln!(
        "opendive: OPENDIVE_NO_SCREEN is set, so nothing that reads or controls the real screen is started."
    );
    true
}

/// A parser's or the system's message on one line: where, then what.
pub(crate) fn one_line(reason: &str) -> String {
    let mut lines = reason.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or_default();
    match lines.next_back() {
        Some(last) => format!("{first}: {last}"),
        None => first.to_string(),
    }
}

fn main() {
    end_quietly_on_a_closed_pipe();
    let cli = Cli::parse();
    let ui = Ui::new(cli.opts.json, cli.opts.timing);
    let Settings {
        cfg,
        warnings,
        file_error,
    } = match settings(&cli.opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("opendive: {e}");
            std::process::exit(2);
        }
    };
    // `key`, `models`, `update` and `state` do not read the settings, so they say nothing
    // about the file. `doctor` goes on and lists a file it cannot read as a problem. Every
    // other command stops on one.
    let reads_settings = !matches!(
        cli.cmd,
        Some(Cmd::Key { .. } | Cmd::Models | Cmd::Update { .. } | Cmd::State { .. })
    );
    if reads_settings {
        for warning in &warnings {
            eprintln!("opendive: {warning}");
        }
        if let Some(e) = &file_error {
            eprintln!("opendive: {e}");
            if !matches!(cli.cmd, Some(Cmd::Doctor { .. })) {
                eprintln!("Fix that file or remove it, then run this again.");
                std::process::exit(2);
            }
        }
    }
    let code = match cli.cmd {
        None => run::run(cfg, None, ui),
        Some(Cmd::Run { task }) => {
            let task = task.join(" ");
            let task = task.trim();
            run::run(
                cfg,
                if task.is_empty() {
                    None
                } else {
                    Some(task.to_string())
                },
                ui,
            )
        }
        Some(Cmd::Listen {
            once,
            file,
            practice,
            no_interrupt,
            then,
            then_after,
            as_mic,
            speak,
        }) => listen::listen(
            cfg,
            listen::ListenArgs {
                file,
                practice,
                once,
                no_interrupt,
                then,
                then_after_ms: then_after,
                as_mic,
                speak,
            },
            ui,
        ),
        Some(Cmd::Doctor { no_model }) => block_on(misc::doctor_cmd(cfg, no_model, file_error, ui)),
        Some(Cmd::State {
            watch,
            delay,
            shot,
            no_text,
            max,
        }) => state::state(
            state::StateArgs {
                watch,
                delay,
                shot,
                no_text,
                max,
            },
            ui,
        ),
        Some(Cmd::Bench {
            floor,
            runs,
            scenario,
        }) => block_on(bench_cmd::bench(
            cfg,
            bench_cmd::BenchArgs {
                floor,
                runs,
                scenario,
            },
            ui,
        )),
        Some(Cmd::Demo { scenario, again }) => block_on(bench_cmd::demo(cfg, scenario, again, ui)),
        Some(Cmd::Forget) => misc::forget_cmd(ui),
        Some(Cmd::Apps { cmd }) => block_on(apps_cmd::apps_cmd(
            cfg,
            match cmd.unwrap_or(AppsSub::List) {
                AppsSub::List => apps_cmd::AppsCmd::List,
                AppsSub::New { request, no_open } => apps_cmd::AppsCmd::New {
                    request: request.join(" "),
                    no_open,
                },
                AppsSub::Open { name } => apps_cmd::AppsCmd::Open { name },
                AppsSub::Show { name } => apps_cmd::AppsCmd::Show { name },
                AppsSub::Change { name, change } => apps_cmd::AppsCmd::Change {
                    name,
                    change: change.join(" "),
                },
                AppsSub::Sound { name, file } => apps_cmd::AppsCmd::Sound { name, file },
                AppsSub::Allow { name, what, off } => apps_cmd::AppsCmd::Allow { name, what, off },
                AppsSub::Remove { name } => apps_cmd::AppsCmd::Remove { name },
                AppsSub::Serve { port, idle_exit } => apps_cmd::AppsCmd::Serve { port, idle_exit },
                AppsSub::Stop => apps_cmd::AppsCmd::Stop,
            },
            ui,
        )),
        Some(Cmd::Key { cmd }) => misc::key_cmd(
            match cmd {
                KeySub::Set { service } => misc::KeyCmd::Set(service),
                KeySub::Rm { service } => misc::KeyCmd::Remove(service),
                KeySub::List => misc::KeyCmd::List,
            },
            ui,
        ),
        Some(Cmd::Config { init }) => misc::config_cmd(cfg, init, ui),
        Some(Cmd::Models) => misc::models_cmd(ui),
        Some(Cmd::Update { check }) => block_on(misc::update_cmd(check, ui)),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("opendive").chain(args.iter().copied()))
    }

    fn opts(args: &[&str]) -> Opts {
        match parse(args) {
            Ok(cli) => cli.opts,
            Err(e) => panic!("{args:?}: {e}"),
        }
    }

    #[test]
    fn the_command_line_definition_is_sound() {
        Cli::command().debug_assert();
    }

    // Parsing only: nothing here can start a session, whatever the parser does.
    #[test]
    fn an_unknown_first_word_is_an_error_and_never_a_task() {
        for (args, word) in [
            (&["docter"][..], "docter"),
            (&["key list"][..], "key list"),
            (&["keys"][..], "keys"),
            (&["version"][..], "version"),
            (&["status"][..], "status"),
            (&["open", "Notes", "and", "start", "a", "list"][..], "open"),
            (&["--provider", "mock", "docter"][..], "docter"),
            (&["--no-overlay", "--json", "key list"][..], "key list"),
        ] {
            let err = match parse(args) {
                Err(e) => e,
                Ok(_) => panic!("{args:?} was accepted"),
            };
            assert_eq!(err.kind(), ErrorKind::InvalidSubcommand, "{args:?}");
            assert_eq!(err.exit_code(), 2, "{args:?}");
            let text = err.to_string();
            assert!(
                text.contains(&format!("unrecognized subcommand '{word}'")),
                "{args:?}: {text}"
            );
        }
    }

    #[test]
    fn a_task_is_given_to_run_and_bare_opendive_is_the_prompt() {
        match parse(&["run", "open", "Notes"]).ok().and_then(|c| c.cmd) {
            Some(Cmd::Run { task }) => assert_eq!(task, ["open", "Notes"]),
            _ => panic!("`run` with words is a task"),
        }
        assert!(matches!(parse(&[]).map(|c| c.cmd), Ok(None)));
        assert!(matches!(
            parse(&["key", "list"]).map(|c| c.cmd),
            Ok(Some(Cmd::Key { cmd: KeySub::List }))
        ));
    }

    #[test]
    fn a_base_url_alone_does_not_carry_the_key_of_the_service_chosen_before() {
        // What the environment gives when OPENAI_API_KEY is set.
        let cfg = Config {
            provider: ProviderConfig::preset(Service::OpenAi).with_api_key("key-of-openai"),
            ..Config::default()
        };

        let out = apply_flags(
            cfg.clone(),
            &opts(&["--base-url", "http://localhost:8080/v1", "config"]),
        )
        .unwrap();
        assert_eq!(out.provider.service, Service::Custom);
        assert_eq!(out.provider.base_url, "http://localhost:8080/v1");
        assert!(out.provider.api_key.is_empty());

        // The service's own address is no other server: service and key stay.
        let out = apply_flags(
            cfg.clone(),
            &opts(&["--base-url", "https://api.openai.com/v1/", "config"]),
        )
        .unwrap();
        assert_eq!(out.provider.service, Service::OpenAi);
        assert_eq!(out.provider.api_key, "key-of-openai");

        // With --provider the address belongs to the named service, whose own key is looked
        // up later; the earlier service's key is not carried over either.
        let out = apply_flags(
            cfg,
            &opts(&[
                "--provider",
                "groq",
                "--base-url",
                "http://localhost:9000/v1",
                "config",
            ]),
        )
        .unwrap();
        assert_eq!(out.provider.service, Service::Groq);
        assert_eq!(out.provider.base_url, "http://localhost:9000/v1");
        assert!(out.provider.api_key.is_empty());
    }

    #[test]
    fn an_unknown_provider_is_an_error() {
        let err = apply_flags(Config::default(), &opts(&["--provider", "nope", "config"]));
        assert_eq!(
            err.err().as_deref(),
            Some("unknown provider \"nope\". Run `opendive models` for the list.")
        );
    }

    #[test]
    fn a_long_message_is_put_on_one_line() {
        assert_eq!(
            one_line("TOML parse error at line 2, column 10\n  |\n2 | vision = \"x\"\n  |          ^^^\nunknown value\n"),
            "TOML parse error at line 2, column 10: unknown value"
        );
        assert_eq!(
            one_line("Is a directory (os error 21)"),
            "Is a directory (os error 21)"
        );
    }
}
