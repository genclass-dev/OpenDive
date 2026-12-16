// The `opendive` program from the outside: exit codes and messages of the commands that need no
// screen.
// Invariants: every run here gets an empty environment, a settings folder of its own
// (`OPENDIVE_HOME`) and `OPENDIVE_NO_SCREEN`, so no test can read or control the real screen,
// ask for a permission, or see a real key, whatever the program does with its arguments. The
// only servers spoken to are listeners these tests open on 127.0.0.1.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// What the program says when the switch above stopped it from touching the screen.
const SCREEN_OFF: &str = "OPENDIVE_NO_SCREEN is set";

/// A settings folder of its own, removed when dropped.
struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "opendive-cli-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Home(dir)
    }

    fn settings_file(&self) -> PathBuf {
        self.0.join("config.toml")
    }

    fn write_settings(&self, text: &str) {
        std::fs::write(self.settings_file(), text).unwrap();
    }

    /// The program, ready to run in this folder with nothing else in its environment.
    fn opendive(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_opendive"));
        cmd.env_clear()
            .env("OPENDIVE_HOME", &self.0)
            .env("OPENDIVE_NO_SCREEN", "1")
            .env("OPENDIVE_NO_UPDATE", "1")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null());
        // Windows needs this one to open a socket.
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        cmd
    }

    fn run(&self, args: &[&str]) -> Ran {
        Ran::of(self.opendive().args(args).output().unwrap())
    }

    fn run_with_env(&self, env: &[(&str, &str)], args: &[&str]) -> Ran {
        let mut cmd = self.opendive();
        for (name, value) in env {
            cmd.env(name, value);
        }
        Ran::of(cmd.args(args).output().unwrap())
    }

    /// Save a made-up key the way a script does: on standard input.
    fn save_key(&self, service: &str, key: &str) -> Ran {
        let mut child = self
            .opendive()
            .args(["key", "set", service])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{key}\n").as_bytes())
            .unwrap();
        Ran::of(child.wait_with_output().unwrap())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// How a run ended.
#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Ran {
    fn of(output: Output) -> Self {
        Ran {
            code: output.status.code(),
            out: String::from_utf8_lossy(&output.stdout).into_owned(),
            err: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// The program never got as far as the screen, and never panicked.
    fn assert_started_nothing(&self) {
        assert!(!self.err.contains(SCREEN_OFF), "{self:?}");
        assert!(!self.err.contains("panicked"), "{self:?}");
        assert!(!self.out.contains("OpenDive"), "{self:?}");
    }
}

/// The `service = "..."` line of `opendive config`.
fn service_of(config_output: &str) -> &str {
    config_output
        .lines()
        .find_map(|l| l.strip_prefix("service = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or("")
}

// ---- A mistyped command is an error, never a task ----

#[test]
fn an_unknown_first_word_is_an_error_with_exit_code_2_and_starts_nothing() {
    let home = Home::new();
    for (args, word) in [
        (&["docter"][..], "docter"),
        (&["key list"][..], "key list"),
        (&["--provider", "mock", "docter"][..], "docter"),
        (
            &["--provider", "mock", "--no-overlay", "key list"][..],
            "key list",
        ),
        (&["open", "Notes"][..], "open"),
    ] {
        let ran = home.run(args);
        assert_eq!(ran.code, Some(2), "{args:?}: {ran:?}");
        assert!(
            ran.err
                .contains(&format!("unrecognized subcommand '{word}'")),
            "{args:?}: {ran:?}"
        );
        assert!(ran.out.is_empty(), "{args:?}: {ran:?}");
        ran.assert_started_nothing();
    }
    // Nothing was written either: no settings, no keys, no history.
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

#[test]
fn a_task_goes_through_run_or_the_prompt_and_both_respect_the_screen_switch() {
    let home = Home::new();
    for args in [
        &["run", "write a haiku"][..],
        &["--provider", "mock", "run", "write", "a", "haiku"][..],
        &[][..],
        &["state"][..],
        &["doctor", "--no-model"][..],
    ] {
        let ran = home.run(args);
        assert_eq!(ran.code, Some(2), "{args:?}: {ran:?}");
        assert!(ran.err.contains(SCREEN_OFF), "{args:?}: {ran:?}");
        assert!(ran.out.is_empty(), "{args:?}: {ran:?}");
    }
}

// ---- The default service ----

#[test]
fn a_saved_key_makes_its_service_the_default_and_says_so() {
    let home = Home::new();
    assert_eq!(service_of(&home.run(&["config"]).out), "ollama");

    let ran = home.save_key("openai", "not-a-real-key");
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.out.contains("saved the key for openai"), "{ran:?}");
    assert!(
        ran.out.contains("openai is now the default service."),
        "{ran:?}"
    );
    assert!(!ran.out.contains("not-a-real-key"), "{ran:?}");

    let config = home.run(&["config"]);
    assert_eq!(config.code, Some(0), "{config:?}");
    assert_eq!(service_of(&config.out), "openai");
    assert!(
        config.out.contains("model = \"gpt-6.1-terra\""),
        "{config:?}"
    );
    assert!(!config.out.contains("not-a-real-key"), "{config:?}");

    // Saving it again changes nothing, so nothing more is said.
    let again = home.save_key("openai", "not-a-real-key");
    assert!(!again.out.contains("default service"), "{again:?}");
}

#[test]
fn with_several_saved_keys_the_first_in_the_order_of_the_models_table_is_the_default() {
    let home = Home::new();
    let ran = home.save_key("groq", "not-a-real-key");
    assert!(
        ran.out.contains("groq is now the default service."),
        "{ran:?}"
    );
    // openai comes before groq in `opendive models`, so it takes over.
    let ran = home.save_key("openai", "not-a-real-key");
    assert!(
        ran.out.contains("openai is now the default service."),
        "{ran:?}"
    );
    // mistral comes after both.
    let ran = home.save_key("mistral", "not-a-real-key");
    assert!(
        ran.out.contains(
            "The default service is still openai. Pass --provider mistral to use this key."
        ),
        "{ran:?}"
    );
    assert_eq!(service_of(&home.run(&["config"]).out), "openai");

    let models = home.run(&["models"]).out;
    let row = |name: &str| {
        models
            .lines()
            .position(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("no row for {name}:\n{models}"))
    };
    assert!(row("openai") < row("groq") && row("groq") < row("mistral"));

    assert_eq!(home.run(&["key", "rm", "openai"]).code, Some(0));
    assert_eq!(service_of(&home.run(&["config"]).out), "groq");
    assert_eq!(home.run(&["key", "rm", "groq"]).code, Some(0));
    assert_eq!(service_of(&home.run(&["config"]).out), "mistral");
    assert_eq!(home.run(&["key", "rm", "mistral"]).code, Some(0));
    assert_eq!(service_of(&home.run(&["config"]).out), "ollama");
}

#[test]
fn a_key_variable_or_a_settings_file_that_names_a_service_wins_over_a_saved_key() {
    let home = Home::new();
    home.save_key("openai", "not-a-real-key");

    let ran = home.run_with_env(&[("ANTHROPIC_API_KEY", "not-a-real-key")], &["config"]);
    assert_eq!(service_of(&ran.out), "anthropic", "{ran:?}");
    let ran = home.run_with_env(&[("OPENDIVE_PROVIDER", "groq")], &["config"]);
    assert_eq!(service_of(&ran.out), "groq", "{ran:?}");
    let ran = home.run(&["--provider", "gemini", "config"]);
    assert_eq!(service_of(&ran.out), "gemini", "{ran:?}");

    // A file with other settings only leaves the choice to the saved key.
    home.write_settings("auto_update = false\n");
    assert_eq!(service_of(&home.run(&["config"]).out), "openai");
    // A file that names a service keeps it, the local Ollama included.
    home.write_settings("[provider]\nservice = \"ollama\"\n");
    assert_eq!(service_of(&home.run(&["config"]).out), "ollama");
    let ran = home.save_key("groq", "not-a-real-key");
    assert!(
        ran.out
            .contains("The default service is still ollama. Pass --provider groq to use this key."),
        "{ran:?}"
    );
}

#[test]
fn a_key_for_custom_names_no_server_so_it_is_not_the_default() {
    let home = Home::new();
    let ran = home.save_key("custom", "not-a-real-key");
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(
        ran.out
            .contains("It is used for the server you name with --base-url URL."),
        "{ran:?}"
    );
    assert_eq!(service_of(&home.run(&["config"]).out), "ollama");
}

#[test]
fn config_init_writes_the_service_of_the_saved_key() {
    let home = Home::new();
    home.save_key("openai", "not-a-real-key");
    let ran = home.run(&["config", "--init"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let written = std::fs::read_to_string(home.settings_file()).unwrap();
    assert_eq!(service_of(&written), "openai", "{written}");
    assert!(written.contains("vision = \"auto\""), "{written}");
    assert!(!written.contains("not-a-real-key"), "{written}");
    // And the written file loads without a word on standard error.
    let ran = home.run(&["config"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.err.is_empty(), "{ran:?}");
}

// ---- key rm, models ----

#[test]
fn key_rm_checks_the_service_name_like_key_set() {
    let home = Home::new();
    for args in [&["key", "rm", "nope"][..], &["key", "set", "nope"][..]] {
        let ran = home.run(args);
        assert_eq!(ran.code, Some(2), "{args:?}: {ran:?}");
        assert!(
            ran.err
                .contains("unknown service \"nope\". Run `opendive models` for the list."),
            "{args:?}: {ran:?}"
        );
    }
    let ran = home.run(&["key", "rm", "openai"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.out.contains("No saved key for openai."), "{ran:?}");

    // Another spelling of a service removes that service's key.
    home.save_key("anthropic", "not-a-real-key");
    let ran = home.run(&["key", "rm", "claude"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.out.contains("removed the key for anthropic"), "{ran:?}");
    assert!(home.run(&["key", "list"]).out.contains("No saved keys"));
}

#[test]
fn every_row_of_the_models_table_lines_up_with_the_header() {
    let home = Home::new();
    let ran = home.run(&["models"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let mut lines = ran.out.lines();
    let header = lines.next().unwrap();
    let model_at = header.find("default model").unwrap();
    let var_at = header.find("key variable").unwrap();
    let key_at = header.rfind("key").unwrap();
    let mut rows = 0;
    for line in lines.filter(|l| !l.starts_with("Any other")) {
        rows += 1;
        let bytes = line.as_bytes();
        // A space ends every column, and the model and key cells begin where the header's do.
        // (The key variable cell is empty for `custom`.)
        for at in [model_at, var_at, key_at] {
            assert_eq!(bytes[at - 1], b' ', "column {at} in: {line}\n{}", ran.out);
        }
        for at in [model_at, key_at] {
            assert_ne!(bytes[at], b' ', "column {at} in: {line}\n{}", ran.out);
        }
    }
    assert!(rows >= 16, "{}", ran.out);
    let fireworks = ran
        .out
        .lines()
        .find(|l| l.starts_with("fireworks"))
        .unwrap();
    assert_eq!(
        fireworks.find("FIREWORKS_API_KEY"),
        Some(var_at),
        "{}",
        ran.out
    );
}

// ---- The settings file ----

#[test]
fn vision_is_accepted_in_lower_case_and_capitalised_and_shown_in_lower_case() {
    let home = Home::new();
    for (written, shown) in [
        ("auto", "auto"),
        ("off", "off"),
        ("always", "always"),
        ("Auto", "auto"),
        ("Off", "off"),
        ("Always", "always"),
    ] {
        home.write_settings(&format!("auto_update = false\nvision = \"{written}\"\n"));
        let ran = home.run(&["config"]);
        assert_eq!(ran.code, Some(0), "{written}: {ran:?}");
        assert!(ran.err.is_empty(), "{written}: {ran:?}");
        assert!(
            ran.out.contains(&format!("vision = \"{shown}\"\n")),
            "{written}: {ran:?}"
        );
        // The other setting of the file is in force too.
        assert!(
            ran.out.contains("auto_update = false\n"),
            "{written}: {ran:?}"
        );
    }
}

#[test]
fn a_settings_file_that_cannot_be_read_stops_the_commands_that_act() {
    let home = Home::new();
    home.write_settings("auto_update = false\nvision = \"sometimes\"\n");
    let sentence = format!(
        "opendive: the settings file {} cannot be read: ",
        home.settings_file().display()
    );
    for args in [
        &["run", "write a haiku"][..],
        &[][..],
        &["demo", "--provider", "mock"][..],
        &["bench", "--floor"][..],
        &["bench", "--provider", "mock", "--scenario", "note"][..],
        &["config"][..],
        &["config", "--init"][..],
    ] {
        let ran = home.run(args);
        assert_eq!(ran.code, Some(2), "{args:?}: {ran:?}");
        assert!(ran.err.contains(&sentence), "{args:?}: {ran:?}");
        assert!(ran.err.contains("line 2"), "{args:?}: {ran:?}");
        assert!(
            ran.err.contains(
                "unknown value \"sometimes\" for vision: use \"off\", \"auto\" or \"always\""
            ),
            "{args:?}: {ran:?}"
        );
        assert!(
            ran.err
                .contains("Fix that file or remove it, then run this again."),
            "{args:?}: {ran:?}"
        );
        assert!(ran.out.is_empty(), "{args:?}: {ran:?}");
        ran.assert_started_nothing();
    }

    // The commands that do not read the settings work and say nothing about the file.
    for args in [&["key", "list"][..], &["models"][..]] {
        let ran = home.run(args);
        assert_eq!(ran.code, Some(0), "{args:?}: {ran:?}");
        assert!(ran.err.is_empty(), "{args:?}: {ran:?}");
    }

    // A file that is not text at all is the same kind of stop.
    std::fs::remove_file(home.settings_file()).unwrap();
    std::fs::create_dir(home.settings_file()).unwrap();
    let ran = home.run(&["bench", "--floor"]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains(&sentence), "{ran:?}");
    ran.assert_started_nothing();
}

#[test]
fn an_unknown_setting_is_a_warning_and_the_rest_of_the_file_is_used() {
    let home = Home::new();
    home.write_settings("auto_update = false\ncolour = \"blue\"\n\n[voice]\nspeek = true\n");
    let warning = |name: &str| {
        format!(
            "opendive: the settings file {} has an unknown setting `{name}`; it is skipped\n",
            home.settings_file().display()
        )
    };

    let ran = home.run(&["config"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(
        ran.err,
        warning("colour") + &warning("voice.speek"),
        "{ran:?}"
    );
    assert!(ran.out.contains("auto_update = false\n"), "{ran:?}");
    assert!(!ran.out.contains("colour"), "{ran:?}");

    let ran = home.run(&["bench", "--floor", "--scenario", "note"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.err.contains(&warning("colour")), "{ran:?}");
    assert!(ran.out.contains("note"), "{ran:?}");
}

// ---- bench and demo on the practice desktop ----

#[test]
fn the_floor_alone_passes_with_no_key_and_no_settings() {
    let home = Home::new();
    let ran = home.run(&["bench", "--floor", "--scenario", "tabs"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.out.contains("Floor:"), "{ran:?}");
    assert!(ran.err.is_empty(), "{ran:?}");
}

#[test]
fn bench_with_a_missing_key_runs_the_floor_and_then_fails_with_exit_code_2() {
    let home = Home::new();
    let ran = home.run(&["bench", "--provider", "openai", "--scenario", "tabs"]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(
        ran.err
            .contains("no API key for openai. Set OPENAI_API_KEY or run: opendive key set openai"),
        "{ran:?}"
    );
    assert!(
        ran.err
            .contains("The model was not run, so this is not a pass."),
        "{ran:?}"
    );
    // The floor still ran, and passed.
    assert!(ran.out.contains("Floor:"), "{ran:?}");
    assert!(ran.out.contains("tabs"), "{ran:?}");

    // The same with --json: the floor's numbers are printed, the exit code still says no.
    let ran = home.run(&[
        "bench",
        "--provider",
        "openai",
        "--scenario",
        "tabs",
        "--json",
    ]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.out.contains("\"floor\""), "{ran:?}");
}

// ---- Saving a key ----

#[test]
fn a_key_pasted_twice_is_refused_and_nothing_is_saved() {
    let home = Home::new();
    let one = "sk-made-up-0123456789abcdefghij";
    let ran = home.save_key("openai", &format!("{one}{one}"));
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.err.contains("two keys"), "{ran:?}");
    assert!(ran.err.contains("Nothing was saved"), "{ran:?}");
    assert!(
        !ran.err.contains("made-up"),
        "the key is never repeated: {ran:?}"
    );
    assert!(home.run(&["key", "list"]).out.contains("No saved keys"));

    // Pasted once, it is saved, and the answer says how long it was.
    let ran = home.save_key("openai", one);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(
        ran.out.contains("(31 characters, readable only by you)"),
        "{ran:?}"
    );
}

// ---- What it remembers ----

#[test]
fn forget_clears_what_was_remembered_and_says_how_much() {
    let home = Home::new();
    let ran = home.run(&["forget"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.out.contains("Nothing was remembered."), "{ran:?}");

    let file = home.0.join("habits.json");
    std::fs::write(
        &file,
        r#"[{"key":"open safari","lines":["open \"Safari\""],"launch":1,"screen":7,"uses":2},
            {"key":"open mail","lines":["open \"Mail\""],"launch":1,"screen":9}]"#,
    )
    .unwrap();
    let ran = home.run(&["forget"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(
        ran.out.contains("forgot how 2 requests were carried out"),
        "{ran:?}"
    );
    assert!(!file.exists());
    let ran = home.run(&["--json", "forget"]);
    assert!(ran.out.contains("\"forgotten\":0"), "{ran:?}");
}

#[test]
fn remembering_is_a_setting_that_is_on_unless_turned_off() {
    let home = Home::new();
    let ran = home.run(&["config"]);
    assert!(ran.out.contains("remember = true"), "{ran:?}");
    home.write_settings("remember = false\n");
    let ran = home.run(&["config"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.out.contains("remember = false"), "{ran:?}");
    let ran = home.run(&["--no-remember", "config"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

// ---- Speaking a task ----

#[test]
fn listen_on_the_real_screen_respects_the_screen_switch() {
    let home = Home::new();
    for args in [&["listen"][..], &["listen", "--once"][..]] {
        let ran = home.run(args);
        assert_eq!(ran.code, Some(2), "{args:?}: {ran:?}");
        assert!(ran.err.contains(SCREEN_OFF), "{args:?}: {ran:?}");
        assert!(!ran.out.contains("Listening"), "{args:?}: {ran:?}");
    }
}

#[test]
fn listen_without_a_transcription_service_says_so_before_it_listens() {
    // The practice desktop needs no screen. With no key anywhere the model is a local Ollama,
    // which cannot turn speech into text.
    let home = Home::new();
    let ran = home.run(&["listen", "--practice", "note"]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("transcription service"), "{ran:?}");
    assert!(!ran.err.contains("panicked"), "{ran:?}");
    assert!(!ran.out.contains("Listening"), "{ran:?}");

    // Voice switched off in the settings is said in those words.
    home.write_settings("[voice]\nenabled = false\n");
    let ran = home.run_with_env(
        &[("OPENAI_API_KEY", "made-up")],
        &["listen", "--practice", "note"],
    );
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("turned off"), "{ran:?}");
}

#[test]
fn listen_with_an_unknown_practice_task_exits_2_and_names_the_real_ones() {
    let home = Home::new();
    let ran = home.run_with_env(
        &[("OPENAI_API_KEY", "made-up")],
        &["listen", "--practice", "nope"],
    );
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("no such practice task"), "{ran:?}");
    assert!(ran.err.contains("note, settings"), "{ran:?}");
    assert!(!ran.out.contains("Listening"), "{ran:?}");
}

#[test]
fn bench_and_demo_with_an_unknown_scenario_exit_2() {
    let home = Home::new();
    for args in [
        &["bench", "--floor", "--scenario", "nope"][..],
        &["demo", "--provider", "mock", "write a haiku"][..],
    ] {
        let ran = home.run(args);
        assert_eq!(ran.code, Some(2), "{args:?}: {ran:?}");
        assert!(ran.err.contains("no such scenario"), "{args:?}: {ran:?}");
    }
}

#[test]
fn demo_says_that_the_model_could_not_be_reached_with_the_port_and_the_model_flag() {
    let home = Home::new();
    // A port nothing listens on: open one, note its number, close it again.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}/v1");
    let ran = home.run(&["demo", "--provider", "ollama", "--base-url", &url]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(
        ran.out.contains(&format!(
            "The model could not be reached at {url} (ollama). Start that server, or choose another service with --provider NAME."
        )),
        "{ran:?}"
    );
    assert!(ran.out.contains("--model NAME"), "{ran:?}");
    assert!(!ran.out.contains("The end state is wrong"), "{ran:?}");
}

#[test]
fn demo_with_a_model_that_answers_wrongly_still_blames_the_end_state() {
    let home = Home::new();
    // The mock only ever says that it is done.
    let ran = home.run(&["demo", "--provider", "mock"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.out.contains("practice desktop"), "{ran:?}");
    assert!(ran.out.contains("The end state is wrong:"), "{ran:?}");
}

// ---- --base-url and keys ----

/// A stand-in for an OpenAI-compatible server on 127.0.0.1: it answers every request with
/// "401" and keeps what it was sent (request line and headers, lower-cased).
struct Listener {
    url: String,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Listener {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/v1",
            listener.local_addr().unwrap().port()
        );
        let heads = Arc::new(Mutex::new(Vec::new()));
        let seen = heads.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let seen = seen.clone();
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    // One request for each connection: read the head, then the body.
                    let head_end = loop {
                        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                    let body_len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + body_len {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    seen.lock().unwrap().push(head);
                    let body = r#"{"error":{"message":"this is a test listener"}}"#;
                    let _ = stream.write_all(
                        format!(
                            "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    );
                });
            }
        });
        Listener { url, heads }
    }

    /// Everything the server was sent so far, and forget it.
    fn take(&self) -> String {
        std::mem::take(&mut *self.heads.lock().unwrap()).join("\n")
    }
}

#[test]
fn a_base_url_alone_never_gets_the_key_of_another_service() {
    let home = Home::new();
    let server = Listener::start();
    let demo = ["demo", "--base-url", &server.url, "--model", "test-model"];

    // The key of the service chosen before (here by its variable) stays at home.
    let ran = home.run_with_env(&[("OPENAI_API_KEY", "key-of-openai")], &demo);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let sent = server.take();
    assert!(sent.contains("/v1/chat/completions"), "{sent}\n{ran:?}");
    assert!(!sent.contains("key-of-openai"), "{sent}");
    assert!(!sent.contains("authorization:"), "{sent}");

    // The same when the earlier service came from a saved key.
    home.save_key("openai", "saved-key-of-openai");
    let ran = home.run(&demo);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let sent = server.take();
    assert!(sent.contains("/v1/chat/completions"), "{sent}\n{ran:?}");
    assert!(!sent.contains("saved-key-of-openai"), "{sent}");
    assert!(!sent.contains("authorization:"), "{sent}");

    // A key saved for `custom` is meant for such a server.
    home.save_key("custom", "key-for-custom");
    let ran = home.run_with_env(&[("OPENAI_API_KEY", "key-of-openai")], &demo);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let sent = server.take();
    assert!(
        sent.contains("authorization: bearer key-for-custom"),
        "{sent}"
    );
    assert!(!sent.contains("key-of-openai"), "{sent}");

    // OPENDIVE_API_KEY is the key for whatever server is named, and comes first.
    let ran = home.run_with_env(
        &[
            ("OPENAI_API_KEY", "key-of-openai"),
            ("OPENDIVE_API_KEY", "key-from-opendive-variable"),
        ],
        &demo,
    );
    assert_eq!(ran.code, Some(1), "{ran:?}");
    let sent = server.take();
    assert!(
        sent.contains("authorization: bearer key-from-opendive-variable"),
        "{sent}"
    );
    assert!(!sent.contains("key-of-openai"), "{sent}");
    assert!(!sent.contains("key-for-custom"), "{sent}");
}

// ---- A reader that goes away ----

#[cfg(unix)]
#[test]
fn a_closed_pipe_ends_the_program_quietly() {
    use std::os::unix::process::ExitStatusExt;

    let home = Home::new();
    // `key set` waits for the key on standard input, so the reader of its output can be gone
    // for certain before it prints.
    let mut child = home
        .opendive()
        .args(["key", "set", "openai"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"not-a-real-key\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.is_empty(), "{err}");
    // No panic and no exit code 101: the system's default action for a closed pipe ended it.
    assert_eq!(output.status.code(), None, "{:?}", output.status);
    assert_eq!(output.status.signal(), Some(13), "{:?}", output.status);
    // The key was saved before the print.
    assert!(home.run(&["key", "list"]).out.contains("openai"));
}
