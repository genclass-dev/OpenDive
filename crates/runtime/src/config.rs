// Settings: one TOML file, with the speed tiers turned into engine settings.
// Invariants: the settings file never holds an API key (keys live in the environment or in the
// key file, see `keys.rs`); every field has a default, so a missing or partial file works; a
// file that is there but cannot be read is an error for the caller (`load_checked`), never a
// quiet return to the defaults; a setting this version does not know is a warning.

use std::path::{Path, PathBuf};

use opendive_core::engine::{EngineConfig, SettleConfig, Vision};
use opendive_core::{Error, Result};
use opendive_model::{ProviderConfig, Service};
use serde::{Deserialize, Serialize};

use crate::keys;

/// How hard OpenDive pushes for speed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeedTier {
    /// Waits a little longer for the screen after each action. The safe choice.
    #[default]
    Default,
    /// Shortest waits, buttons pressed directly where the app allows it.
    Fastest,
}

/// How the agent's pointer moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pointer {
    /// The pointer glides slowly and each click waits for it.
    Careful,
    /// The pointer glides and each click waits for it.
    Normal,
    /// The click lands at once; the pointer catches up.
    #[default]
    Quick,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub speed: SpeedTier,
    pub pointer: Pointer,
    /// Screenshots sent to the model: "off", "auto" or "always".
    #[serde(with = "vision_text")]
    pub vision: Vision,
    /// Pause before sending, deleting, paying, running terminal commands and system prompts.
    pub review: bool,
    /// Seconds a review waits before proceeding by itself. Payments always wait for a yes.
    pub review_seconds: u32,
    /// The global shortcut that opens the prompt bar.
    pub hotkey: String,
    /// Draw the on-screen overlay (edge glow, pointer, captions, stop button).
    pub overlay: bool,
    /// Install new versions by itself.
    pub auto_update: bool,
    /// Remember how a request was carried out and start the same request from memory next
    /// time, without waiting for the model. `opendive forget` clears what was remembered.
    pub remember: bool,
    pub max_turns: u32,
    /// Standing instructions given to the model with every task.
    pub instructions: String,
    /// Which model to use. Empty fields are filled from the service's preset.
    pub provider: ProviderConfig,
    /// Speech to text for voice input: an OpenAI-compatible transcription endpoint.
    pub voice: VoiceConfig,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    pub enabled: bool,
    /// The service whose key and base URL are used for transcription. Empty: the provider's.
    pub service: String,
    /// Transcription model id. Empty: the service's default.
    pub model: String,
    /// Speak the agent's words aloud with the system voice. Off unless asked for.
    pub speak: bool,
    /// The language that is spoken, as a code such as "en" or "fr". Empty: this computer's
    /// language. "detect": the recogniser guesses from each request, which goes wrong on
    /// short ones.
    pub language: String,
    /// Recognise speech while the person is still speaking, where the service offers it.
    pub streaming: bool,
    /// Ask the model as soon as the words look finished, before the recogniser has confirmed
    /// them. Nothing is shown or done until it has.
    pub early_start: bool,
    /// With streaming: also upload the finished recording, so that the words are confirmed
    /// by whichever recogniser answers first.
    pub double_check: bool,
    /// The shortcut that is held down to talk. Empty: none.
    pub talk_hotkey: String,
}

/// The shortcut held to talk unless the settings name another.
pub fn default_talk_hotkey() -> &'static str {
    // The bar's own shortcut with Shift added. (Control+Option+Space is taken on a Mac with
    // more than one keyboard layout: it switches the input source.)
    "Alt+Shift+Space"
}

/// `vision` in the settings file. It is written in lower case, like the `--vision` flag. Any
/// case is read, so a file with the capitalised names ("Off", "Auto", "Always") still loads.
mod vision_text {
    use opendive_core::engine::Vision;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Vision, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(match v {
            Vision::Off => "off",
            Vision::Auto => "auto",
            Vision::Always => "always",
        })
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vision, D::Error> {
        let text = String::deserialize(d)?;
        match text.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Vision::Off),
            "auto" => Ok(Vision::Auto),
            "always" => Ok(Vision::Always),
            _ => Err(serde::de::Error::custom(format!(
                "unknown value \"{text}\" for vision: use \"off\", \"auto\" or \"always\""
            ))),
        }
    }
}

/// A settings file that is there but cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsError {
    pub path: PathBuf,
    /// What is wrong, in the words of the parser or the system.
    pub reason: String,
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the settings file {} cannot be read: {}",
            self.path.display(),
            self.reason.trim_end()
        )
    }
}

impl std::error::Error for SettingsError {}

/// The settings, with what was skipped while reading them.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    pub config: Config,
    /// One sentence for each setting in the file that this version does not know.
    pub warnings: Vec<String>,
}

/// The settings the `[provider]` table and its `quirks` table may hold. Some of them are left
/// out of a written file while they are empty, so they are listed here. `headers`,
/// `extra_body` and `quirks.fast_body` take any name and are not looked into.
const PROVIDER_SETTINGS: &[&str] = &[
    "kind",
    "service",
    "base_url",
    "api_key",
    "model",
    "vision",
    "speed",
    "headers",
    "extra_body",
    "quirks",
];
const QUIRK_SETTINGS: &[&str] = &[
    "max_tokens_field",
    "temperature",
    "stream_usage",
    "fast_body",
    "auth",
    "discover_model",
    "strip_think",
];

/// The settings in the file that this version does not know, as dotted names
/// ("provider.modle").
fn unknown_settings(table: &toml::Table) -> Vec<String> {
    fn scan(
        table: &toml::Table,
        known: impl Fn(&str) -> bool,
        prefix: &str,
        out: &mut Vec<String>,
    ) {
        for key in table.keys() {
            if !known(key) {
                out.push(format!("{prefix}{key}"));
            }
        }
    }
    fn sub(table: &toml::Table, name: &str) -> Option<toml::Table> {
        table.get(name).and_then(|v| v.as_table()).cloned()
    }
    // Every setting of `Config` and of `VoiceConfig` is written by `to_toml` whatever its
    // value, so the written defaults are the list of their names.
    let Some(defaults) = toml::to_string(&Config::default())
        .ok()
        .and_then(|text| toml::from_str::<toml::Table>(&text).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    scan(table, |k| defaults.contains_key(k), "", &mut out);
    if let Some(provider) = sub(table, "provider") {
        scan(
            &provider,
            |k| PROVIDER_SETTINGS.contains(&k),
            "provider.",
            &mut out,
        );
        if let Some(quirks) = sub(&provider, "quirks") {
            scan(
                &quirks,
                |k| QUIRK_SETTINGS.contains(&k),
                "provider.quirks.",
                &mut out,
            );
        }
    }
    if let (Some(voice), Some(known)) = (sub(table, "voice"), sub(&defaults, "voice")) {
        scan(&voice, |k| known.contains_key(k), "voice.", &mut out);
    }
    out
}

/// The provider when the settings file names no service: the one the environment names, else
/// the service of a saved key, else a local Ollama.
fn default_provider() -> ProviderConfig {
    ProviderConfig::from_env_or(keys::default_service)
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            service: String::new(),
            model: String::new(),
            speak: false,
            language: String::new(),
            streaming: true,
            early_start: true,
            double_check: true,
            talk_hotkey: default_talk_hotkey().to_string(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            speed: SpeedTier::Default,
            pointer: Pointer::Quick,
            vision: Vision::Auto,
            review: true,
            review_seconds: 3,
            hotkey: default_hotkey().to_string(),
            overlay: true,
            auto_update: true,
            remember: true,
            max_turns: 60,
            instructions: String::new(),
            provider: ProviderConfig::default(),
            voice: VoiceConfig::default(),
        }
    }
}

/// Option+Space on macOS, Alt+Space on Windows: free on both by default, next to the thumb.
pub fn default_hotkey() -> &'static str {
    "Alt+Space"
}

/// Where OpenDive keeps its files.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OPENDIVE_HOME") {
        return PathBuf::from(dir);
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Library/Application Support/OpenDive");
        }
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("OpenDive");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("opendive");
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/opendive")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

impl Config {
    /// The saved settings, or the defaults when there is no settings file. A file that is
    /// there but cannot be read or parsed is an error. Settings this version does not know
    /// are skipped and come back as warnings.
    pub fn load_checked() -> std::result::Result<Loaded, SettingsError> {
        Self::load_from(&config_path(), default_provider)
    }

    /// `load_checked` for the file at `path`. `default_provider` is asked when the file is
    /// missing or names no service.
    fn load_from(
        path: &Path,
        default_provider: impl FnOnce() -> ProviderConfig,
    ) -> std::result::Result<Loaded, SettingsError> {
        let failed = |reason: String| SettingsError {
            path: path.to_path_buf(),
            reason,
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Loaded {
                    config: Config {
                        provider: default_provider(),
                        ..Config::default()
                    },
                    warnings: Vec::new(),
                });
            }
            Err(e) => return Err(failed(e.to_string())),
        };
        let (config, unknown) = Self::read(&text, default_provider).map_err(failed)?;
        let warnings = unknown
            .iter()
            .map(|name| {
                format!(
                    "the settings file {} has an unknown setting `{name}`; it is skipped",
                    path.display()
                )
            })
            .collect();
        Ok(Loaded { config, warnings })
    }

    /// The saved settings, or the defaults. For callers that must start whatever the file
    /// says (the desktop app): a file that cannot be read is reported on standard error and
    /// the defaults are used. Callers that can stop instead use `load_checked`.
    pub fn load() -> Config {
        match Self::load_checked() {
            Ok(loaded) => {
                for warning in &loaded.warnings {
                    eprintln!("opendive: {warning}");
                }
                loaded.config
            }
            Err(e) => {
                eprintln!("opendive: {e}");
                eprintln!("opendive: using the default settings instead");
                Self::from_env()
            }
        }
    }

    /// The defaults, with the provider the environment names, else the service of a saved
    /// key, else a local Ollama.
    pub fn from_env() -> Config {
        Config {
            provider: default_provider(),
            ..Config::default()
        }
    }

    /// Parse the text of a settings file.
    pub fn parse(text: &str) -> Result<Config> {
        Self::read(text, default_provider)
            .map(|(cfg, _)| cfg)
            .map_err(|e| Error::Os(format!("settings file: {e}")))
    }

    /// Parse the text of a settings file. Gives the settings and the names of the settings in
    /// the text that are not known; the error is the parser's own message.
    fn read(
        text: &str,
        default_provider: impl FnOnce() -> ProviderConfig,
    ) -> std::result::Result<(Config, Vec<String>), String> {
        let mut cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let names_service = table
            .get("provider")
            .and_then(|v| v.as_table())
            .is_some_and(|p| p.contains_key("service"));
        if cfg.provider == ProviderConfig::default() && !names_service {
            // No provider chosen in the file: the environment, then a saved key, decide.
            cfg.provider = default_provider();
        }
        Ok((cfg, unknown_settings(&table)))
    }

    /// The settings as TOML, without any key.
    pub fn to_toml(&self) -> String {
        let mut clean = self.clone();
        clean.provider.api_key.clear();
        toml::to_string_pretty(&clean).unwrap_or_default()
    }

    /// Write the settings file. A key set on the provider goes to the key file instead.
    pub fn save(&self) -> Result<()> {
        let dir = config_dir();
        std::fs::create_dir_all(&dir).map_err(|e| Error::Os(format!("{}: {e}", dir.display())))?;
        if !self.provider.api_key.trim().is_empty() {
            keys::set(self.provider.service.name(), self.provider.api_key.trim())?;
        }
        let path = config_path();
        std::fs::write(&path, self.to_toml())
            .map_err(|e| Error::Os(format!("{}: {e}", path.display())))
    }

    /// The provider with its key found: the configured one, else the service's environment
    /// variables, else the key file.
    pub fn resolved_provider(&self) -> ProviderConfig {
        let mut p = self.provider.clone();
        if p.api_key.trim().is_empty() {
            let info = p.service.info();
            let from_env = std::env::var("OPENDIVE_API_KEY")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| {
                    info.key_env
                        .iter()
                        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
                });
            if let Some(k) = from_env.or_else(|| keys::get(info.name)) {
                p.api_key = k.trim().to_string();
            }
        }
        if self.speed == SpeedTier::Fastest
            && p.service == Service::OpenAi
            && p.quirks.fast_body.is_none()
        {
            // OpenAI's faster service tier (billed at a premium). It rides with the optional
            // speed fields, so a model or account that does not take it still works.
            let mut body =
                opendive_model::defaults::quirks(p.service, p.effective_model()).fast_body;
            body.insert("service_tier".into(), serde_json::json!("fast"));
            p.quirks.fast_body = Some(body);
        }
        p
    }

    /// Whether the chosen service needs a key that has not been found.
    pub fn missing_key(&self) -> bool {
        let p = self.resolved_provider();
        let info = p.service.info();
        !info.local && !matches!(p.service, Service::Mock | Service::Custom) && p.api_key.is_empty()
    }

    /// The engine settings these settings mean.
    pub fn engine(&self) -> EngineConfig {
        let mut e = EngineConfig {
            max_turns: self.max_turns,
            review: self.review,
            review_seconds: self.review_seconds,
            vision: self.vision,
            instructions: self.instructions.clone(),
            ..EngineConfig::default()
        };
        match self.speed {
            SpeedTier::Default => {}
            SpeedTier::Fastest => {
                e.settle = SettleConfig {
                    react_ms: 90,
                    quiet_ms: 25,
                    max_ms: 1000,
                    fallback_ms: 100,
                };
                e.direct_press = true;
                e.max_tokens = 400;
            }
        }
        e.cursor_ms = match self.pointer {
            Pointer::Careful => 320,
            Pointer::Normal => 110,
            Pointer::Quick => 0,
        };
        e
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_file_is_enough_and_keys_are_never_written() {
        let cfg = Config::parse(
            "speed = \"fastest\"\npointer = \"careful\"\n\n[provider]\nservice = \"groq\"\n",
        )
        .unwrap();
        assert_eq!(cfg.speed, SpeedTier::Fastest);
        assert_eq!(cfg.provider.service, Service::Groq);
        assert!(cfg.review);
        let e = cfg.engine();
        assert_eq!(e.cursor_ms, 320);
        assert!(e.direct_press);

        let mut with_key = cfg.clone();
        with_key.provider.api_key = "secret-value".into();
        let text = with_key.to_toml();
        assert!(!text.contains("secret-value"), "{text}");
        assert_eq!(Config::parse(&text).unwrap().speed, SpeedTier::Fastest);
    }

    #[test]
    fn fastest_asks_openai_for_its_fast_tier_and_nobody_else() {
        let mut cfg = Config {
            provider: ProviderConfig::preset(Service::OpenAi),
            speed: SpeedTier::Fastest,
            ..Config::default()
        };
        let body = cfg.resolved_provider().quirks.fast_body.expect("fast body");
        assert_eq!(body["service_tier"], "fast");
        assert!(
            body.contains_key("reasoning_effort"),
            "the preset's own speed fields are kept: {body:?}"
        );
        cfg.speed = SpeedTier::Default;
        assert!(cfg.resolved_provider().quirks.fast_body.is_none());
        cfg.speed = SpeedTier::Fastest;
        cfg.provider = ProviderConfig::preset(Service::Groq);
        assert!(cfg.resolved_provider().quirks.fast_body.is_none());
    }

    #[test]
    fn defaults_round_trip() {
        let cfg = Config {
            provider: ProviderConfig::preset(Service::OpenAi),
            ..Config::default()
        };
        let back = Config::parse(&cfg.to_toml()).unwrap();
        assert_eq!(back, cfg);
    }

    /// What the environment and the key file give when both are empty.
    fn nothing_set() -> ProviderConfig {
        ProviderConfig::from_lookup(|_| None)
    }

    fn read(text: &str) -> std::result::Result<(Config, Vec<String>), String> {
        Config::read(text, nothing_set)
    }

    #[test]
    fn vision_is_read_in_any_case_and_written_in_lower_case() {
        for (text, want) in [
            ("off", Vision::Off),
            ("auto", Vision::Auto),
            ("always", Vision::Always),
            ("Off", Vision::Off),
            ("Auto", Vision::Auto),
            ("Always", Vision::Always),
        ] {
            let (cfg, unknown) = read(&format!("vision = \"{text}\"\n")).unwrap();
            assert_eq!(cfg.vision, want, "{text}");
            assert!(unknown.is_empty(), "{unknown:?}");
        }
        for (vision, line) in [
            (Vision::Off, "vision = \"off\""),
            (Vision::Auto, "vision = \"auto\""),
            (Vision::Always, "vision = \"always\""),
        ] {
            let cfg = Config {
                vision,
                ..Config::default()
            };
            let text = cfg.to_toml();
            assert!(text.lines().any(|l| l == line), "{text}");
            assert_eq!(read(&text).unwrap().0.vision, vision);
        }
    }

    #[test]
    fn the_other_settings_of_a_file_with_lower_case_vision_are_kept() {
        let (cfg, unknown) = read("auto_update = false\nvision = \"auto\"\n").unwrap();
        assert!(!cfg.auto_update);
        assert_eq!(cfg.vision, Vision::Auto);
        assert!(unknown.is_empty());
    }

    #[test]
    fn a_bad_value_is_an_error_that_says_where_and_what_is_allowed() {
        let err = read("auto_update = false\nvision = \"sometimes\"\n").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        assert!(err.contains("\"sometimes\""), "{err}");
        assert!(err.contains("use \"off\", \"auto\" or \"always\""), "{err}");
        let err = read("auto_update = \"no\"\n").unwrap_err();
        assert!(err.contains("line 1"), "{err}");
        let err = read("speed = \n").unwrap_err();
        assert!(err.contains("line 1"), "{err}");
    }

    #[test]
    fn unknown_settings_are_named_and_everything_else_is_kept() {
        let (cfg, unknown) = read(
            "auto_updat = false\nmax_turns = 12\n\n[provider]\nservice = \"groq\"\nmodle = \"x\"\n\n[provider.quirks]\ntemperatur = true\n\n[provider.headers]\nx-anything = \"1\"\n\n[voice]\nspeek = true\n\n[extra]\na = 1\n",
        )
        .unwrap();
        assert_eq!(cfg.max_turns, 12);
        assert!(cfg.auto_update, "the misspelt setting changes nothing");
        assert_eq!(cfg.provider.service, Service::Groq);
        assert_eq!(cfg.provider.headers["x-anything"], "1");
        assert_eq!(
            unknown,
            [
                "auto_updat",
                "extra",
                "provider.modle",
                "provider.quirks.temperatur",
                "voice.speek"
            ]
        );
    }

    #[test]
    fn the_known_provider_setting_names_are_the_fields_of_the_structs() {
        use opendive_model::config::{AuthStyle, MaxTokensField, QuirkOverrides, Speed};
        use opendive_model::ProviderKind;

        // Every field is written out and none is left at a value that is skipped when
        // writing, so a new field does not compile here until it is added, and then fails
        // below until it is in the list of known names.
        let full = Config {
            provider: ProviderConfig {
                kind: Some(ProviderKind::OpenAiCompat),
                service: Service::Groq,
                base_url: "https://example.com/v1".into(),
                api_key: "not-a-real-key".into(),
                model: "m".into(),
                vision: Some(true),
                speed: Speed::Balanced,
                headers: [("x-a".to_string(), "1".to_string())].into(),
                extra_body: [("a".to_string(), serde_json::json!(1))]
                    .into_iter()
                    .collect(),
                quirks: QuirkOverrides {
                    max_tokens_field: Some(MaxTokensField::MaxTokens),
                    temperature: Some(true),
                    stream_usage: Some(true),
                    fast_body: Some(
                        [("b".to_string(), serde_json::json!(2))]
                            .into_iter()
                            .collect(),
                    ),
                    auth: Some(AuthStyle::Bearer),
                    discover_model: Some(true),
                    strip_think: Some(true),
                },
            },
            ..Config::default()
        };
        let table: toml::Table = toml::from_str(&toml::to_string(&full).unwrap()).unwrap();
        let names = |t: &toml::Table| {
            let mut v: Vec<String> = t.keys().cloned().collect();
            v.sort();
            v
        };
        let sorted = |known: &[&str]| {
            let mut v: Vec<String> = known.iter().map(|k| k.to_string()).collect();
            v.sort();
            v
        };
        let provider = table["provider"].as_table().unwrap();
        assert_eq!(names(provider), sorted(PROVIDER_SETTINGS));
        assert_eq!(
            names(provider["quirks"].as_table().unwrap()),
            sorted(QUIRK_SETTINGS)
        );
        assert!(unknown_settings(&table).is_empty());
    }

    #[test]
    fn a_written_settings_file_has_no_unknown_settings() {
        let text = Config::default().to_toml();
        let (_, unknown) = read(&text).unwrap();
        assert!(unknown.is_empty(), "{unknown:?}\n{text}");
        // The names come from the written defaults, so the tables must be in them.
        let table: toml::Table = toml::from_str(&text).unwrap();
        for name in ["auto_update", "vision", "provider", "voice"] {
            assert!(table.contains_key(name), "{name}\n{text}");
        }
        assert!(table["voice"].as_table().unwrap().contains_key("enabled"));
    }

    #[test]
    fn a_file_that_names_no_service_takes_the_default_provider() {
        let saved_key = || ProviderConfig::preset(Service::OpenAi);
        // No provider table at all, and an empty one.
        for text in ["auto_update = false\n", "[provider]\n", ""] {
            let (cfg, _) = Config::read(text, saved_key).unwrap();
            assert_eq!(cfg.provider.service, Service::OpenAi, "{text:?}");
            assert_eq!(cfg.provider.model, "gpt-6.1-terra", "{text:?}");
        }
        // A file that names a service keeps it, the local Ollama included.
        for (text, want) in [
            ("[provider]\nservice = \"ollama\"\n", Service::Ollama),
            ("[provider]\nservice = \"groq\"\n", Service::Groq),
        ] {
            let (cfg, _) = Config::read(text, || -> ProviderConfig {
                panic!("the default provider must not be asked")
            })
            .unwrap();
            assert_eq!(cfg.provider.service, want, "{text:?}");
        }
    }

    /// A folder of its own under the system's temporary folder, removed when dropped.
    struct TempHome(PathBuf);

    impl TempHome {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "opendive-config-test-{}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempHome(dir)
        }
        fn file(&self) -> PathBuf {
            self.0.join("config.toml")
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn no_settings_file_means_the_defaults_with_the_default_provider() {
        let home = TempHome::new("missing");
        let loaded =
            Config::load_from(&home.file(), || ProviderConfig::preset(Service::Anthropic)).unwrap();
        assert!(loaded.warnings.is_empty());
        assert_eq!(
            loaded.config,
            Config {
                provider: ProviderConfig::preset(Service::Anthropic),
                ..Config::default()
            }
        );
    }

    #[test]
    fn a_settings_file_that_cannot_be_parsed_is_an_error_not_the_defaults() {
        let home = TempHome::new("broken");
        std::fs::write(home.file(), "auto_update = false\nvision = \"sometimes\"\n").unwrap();
        let err = Config::load_from(&home.file(), nothing_set).unwrap_err();
        assert_eq!(err.path, home.file());
        assert!(err.reason.contains("line 2"), "{}", err.reason);
        let text = err.to_string();
        assert!(
            text.starts_with(&format!(
                "the settings file {} cannot be read: ",
                home.file().display()
            )),
            "{text}"
        );
        assert!(!text.contains("os error"), "{text}");
    }

    #[test]
    fn a_settings_file_that_cannot_be_opened_is_an_error() {
        let home = TempHome::new("unreadable");
        // A folder where the file should be: it exists and cannot be read as text.
        std::fs::create_dir_all(home.file()).unwrap();
        let err = Config::load_from(&home.file(), nothing_set).unwrap_err();
        assert_eq!(err.path, home.file());
        assert!(!err.reason.is_empty());
    }

    #[test]
    fn an_unknown_setting_is_a_warning_and_the_file_is_still_used() {
        let home = TempHome::new("unknown");
        std::fs::write(home.file(), "auto_update = false\ncolour = \"blue\"\n").unwrap();
        let loaded = Config::load_from(&home.file(), nothing_set).unwrap();
        assert!(!loaded.config.auto_update);
        assert_eq!(
            loaded.warnings,
            [format!(
                "the settings file {} has an unknown setting `colour`; it is skipped",
                home.file().display()
            )]
        );
    }
}
