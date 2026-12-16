// The settings as the windows see them: a flat, string-typed copy of `Config`, and the list of
// services for the provider dropdown.
// Invariants: pure (no files, no environment, no windows); an API key never passes through
// here in either direction; fields the windows do not show (overlay, max turns, extra headers,
// request quirks) survive a save untouched.

use opendive_core::engine::Vision;
use opendive_model::{ProviderConfig, Service};
use opendive_runtime::{Config, Pointer, SpeedTier};
use serde::{Deserialize, Serialize};

use crate::voice;

/// What the settings and first-run windows read and write.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiConfig {
    /// "default" or "fastest".
    pub speed: String,
    /// "careful", "normal" or "quick".
    pub pointer: String,
    /// "off", "auto" or "always".
    pub vision: String,
    pub review: bool,
    pub review_seconds: u32,
    pub hotkey: String,
    pub auto_update: bool,
    pub instructions: String,
    /// Service name ("openai", "ollama", ...).
    pub service: String,
    /// Empty means the service's default model.
    pub model: String,
    /// Empty means the service's default address.
    pub base_url: String,
    pub voice_enabled: bool,
    /// Empty means "choose for me".
    pub voice_service: String,
    pub voice_model: String,
    pub voice_speak: bool,
    /// Ask the model as soon as the spoken words look finished.
    #[serde(default = "yes")]
    pub voice_early_start: bool,
    /// The shortcut held to talk. Empty: none.
    #[serde(default)]
    pub voice_talk_hotkey: String,
}

fn yes() -> bool {
    true
}

/// What a save changed, so the caller knows what to rebuild.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    pub hotkey: bool,
    /// Anything the engine or the model is built from.
    pub session: bool,
}

/// One row of the provider dropdown.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ServiceRow {
    pub name: &'static str,
    pub label: &'static str,
    pub base_url: &'static str,
    /// The default model, shown as the placeholder of the model field.
    pub model: &'static str,
    pub needs_key: bool,
    /// Runs on this computer.
    pub local: bool,
    /// The address has to be typed (custom servers, Azure).
    pub needs_url: bool,
    /// The environment variable a key is usually kept in, for the hint under the key field.
    pub key_env: &'static str,
    /// The default transcription model when the service offers one, else empty.
    pub voice_model: &'static str,
}

/// The longest review countdown the settings accept, in seconds.
pub const MAX_REVIEW_SECONDS: u32 = 30;
/// The longest standing instructions the settings accept, in characters.
pub const MAX_INSTRUCTIONS: usize = 4000;

/// The name a person knows a service by.
pub fn label(service: Service) -> &'static str {
    match service {
        Service::OpenAi => "OpenAI",
        Service::Anthropic => "Anthropic",
        Service::OpenRouter => "OpenRouter",
        Service::Groq => "Groq",
        Service::Cerebras => "Cerebras",
        Service::Gemini => "Google Gemini",
        Service::Xai => "xAI",
        Service::Mistral => "Mistral",
        Service::DeepSeek => "DeepSeek",
        Service::Together => "Together AI",
        Service::Fireworks => "Fireworks AI",
        Service::Azure => "Azure OpenAI",
        Service::Ollama => "Ollama (on this computer)",
        Service::LmStudio => "LM Studio (on this computer)",
        Service::LlamaCpp => "llama.cpp (on this computer)",
        Service::Vllm => "vLLM (on this computer)",
        Service::Custom => "Other OpenAI-compatible server",
        Service::Mock => "Mock (testing)",
    }
}

/// Whether a service needs an API key before it can be used.
pub fn needs_key(service: Service) -> bool {
    !service.info().local && !matches!(service, Service::Mock | Service::Custom)
}

/// The rows of the provider dropdown, in the order of the service table.
pub fn services(include_mock: bool) -> Vec<ServiceRow> {
    Service::all()
        .filter(|s| include_mock || *s != Service::Mock)
        .map(|s| {
            let info = s.info();
            ServiceRow {
                name: info.name,
                label: label(s),
                base_url: info.base_url,
                model: info.model,
                needs_key: needs_key(s),
                local: info.local,
                needs_url: info.base_url.is_empty() && s != Service::Mock,
                key_env: info.key_env.first().copied().unwrap_or(""),
                voice_model: voice::default_model(s).unwrap_or(""),
            }
        })
        .collect()
}

fn vision_name(v: Vision) -> &'static str {
    match v {
        Vision::Off => "off",
        Vision::Auto => "auto",
        Vision::Always => "always",
    }
}

/// The settings as the windows show them. Preset values are shown as empty fields so the
/// placeholder (the service's default) stays visible.
pub fn to_ui(cfg: &Config) -> UiConfig {
    let info = cfg.provider.service.info();
    let model = cfg.provider.model.trim();
    let base_url = cfg.provider.base_url.trim();
    UiConfig {
        speed: match cfg.speed {
            SpeedTier::Default => "default",
            SpeedTier::Fastest => "fastest",
        }
        .into(),
        pointer: match cfg.pointer {
            Pointer::Careful => "careful",
            Pointer::Normal => "normal",
            Pointer::Quick => "quick",
        }
        .into(),
        vision: vision_name(cfg.vision).into(),
        review: cfg.review,
        review_seconds: cfg.review_seconds,
        hotkey: cfg.hotkey.clone(),
        auto_update: cfg.auto_update,
        instructions: cfg.instructions.clone(),
        service: info.name.to_string(),
        model: if model == info.model {
            String::new()
        } else {
            model.to_string()
        },
        base_url: if base_url == info.base_url {
            String::new()
        } else {
            base_url.to_string()
        },
        voice_enabled: cfg.voice.enabled,
        voice_service: cfg.voice.service.clone(),
        voice_model: cfg.voice.model.clone(),
        voice_speak: cfg.voice.speak,
        voice_early_start: cfg.voice.early_start,
        voice_talk_hotkey: cfg.voice.talk_hotkey.clone(),
    }
}

/// Write what the windows sent into `cfg`. Nothing is changed when a value is not acceptable;
/// the error says which one, in plain words.
pub fn apply(cfg: &mut Config, ui: &UiConfig) -> Result<Changed, String> {
    let speed = match ui.speed.as_str() {
        "default" => SpeedTier::Default,
        "fastest" => SpeedTier::Fastest,
        other => return Err(format!("Unknown speed setting: {other}")),
    };
    let pointer = match ui.pointer.as_str() {
        "careful" => Pointer::Careful,
        "normal" => Pointer::Normal,
        "quick" => Pointer::Quick,
        other => return Err(format!("Unknown pointer setting: {other}")),
    };
    let vision = match ui.vision.as_str() {
        "off" => Vision::Off,
        "auto" => Vision::Auto,
        "always" => Vision::Always,
        other => return Err(format!("Unknown screenshot setting: {other}")),
    };
    let service = Service::from_name(ui.service.trim())
        .ok_or_else(|| format!("Unknown service: {}", ui.service))?;
    let base_url = ui.base_url.trim().trim_end_matches('/').to_string();
    if !base_url.is_empty()
        && !(base_url.starts_with("http://") || base_url.starts_with("https://"))
    {
        return Err("The server address must start with http:// or https://".into());
    }
    let hotkey = ui.hotkey.trim().to_string();
    if hotkey.is_empty() {
        return Err("Choose a shortcut.".into());
    }
    let voice_service = ui.voice_service.trim().to_lowercase();
    if !voice_service.is_empty() && Service::from_name(&voice_service).is_none() {
        return Err(format!(
            "Unknown transcription service: {}",
            ui.voice_service
        ));
    }
    if ui.instructions.chars().count() > MAX_INSTRUCTIONS {
        return Err(format!(
            "Instructions can be at most {MAX_INSTRUCTIONS} characters."
        ));
    }

    let before = cfg.clone();

    let mut provider = if service == cfg.provider.service {
        cfg.provider.clone()
    } else {
        // Another service: its own wire format and quirks, nothing carried over from the old
        // one except the speed preference.
        ProviderConfig {
            service,
            speed: cfg.provider.speed,
            ..ProviderConfig::default()
        }
    };
    // An empty field means "the service's default". Where the settings already spell that
    // default out, they are left as they are, so opening and saving changes nothing.
    let info = service.info();
    let model = ui.model.trim();
    if !(model.is_empty() && provider.model.trim() == info.model) {
        provider.model = model.to_string();
    }
    if !(base_url.is_empty() && provider.base_url.trim() == info.base_url) {
        provider.base_url = base_url;
    }
    provider.api_key.clear();

    cfg.speed = speed;
    cfg.pointer = pointer;
    cfg.vision = vision;
    cfg.review = ui.review;
    cfg.review_seconds = ui.review_seconds.min(MAX_REVIEW_SECONDS);
    cfg.hotkey = hotkey;
    cfg.auto_update = ui.auto_update;
    cfg.instructions = ui.instructions.trim_end().to_string();
    cfg.provider = provider;
    cfg.voice.enabled = ui.voice_enabled;
    cfg.voice.service = voice_service;
    cfg.voice.model = ui.voice_model.trim().to_string();
    cfg.voice.speak = ui.voice_speak;
    cfg.voice.early_start = ui.voice_early_start;
    cfg.voice.talk_hotkey = ui.voice_talk_hotkey.trim().to_string();

    Ok(Changed {
        hotkey: before.hotkey != cfg.hotkey
            || before.voice.talk_hotkey != cfg.voice.talk_hotkey
            || before.voice.enabled != cfg.voice.enabled,
        session: before.speed != cfg.speed
            || before.pointer != cfg.pointer
            || before.vision != cfg.vision
            || before.review != cfg.review
            || before.review_seconds != cfg.review_seconds
            || before.instructions != cfg.instructions
            || before.provider != cfg.provider,
    })
}

/// The model as the bar's status line names it: the model id, or the service when the server
/// is asked which model it serves.
pub fn model_label(cfg: &Config) -> String {
    let model = cfg.provider.effective_model();
    if model.is_empty() {
        label(cfg.provider.service).to_string()
    } else {
        model.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openai() -> Config {
        Config {
            provider: ProviderConfig::preset(Service::OpenAi),
            ..Config::default()
        }
    }

    #[test]
    fn preset_values_show_as_empty_fields_and_round_trip() {
        let cfg = openai();
        let ui = to_ui(&cfg);
        assert_eq!(ui.service, "openai");
        assert_eq!(
            ui.model, "",
            "the default model is the placeholder, not a value"
        );
        assert_eq!(ui.base_url, "");
        assert_eq!(
            (ui.speed.as_str(), ui.pointer.as_str(), ui.vision.as_str()),
            ("default", "quick", "auto")
        );

        let mut back = cfg.clone();
        let changed = apply(&mut back, &ui).unwrap();
        assert_eq!(changed, Changed::default());
        assert_eq!(
            back.provider.effective_model(),
            cfg.provider.effective_model()
        );
        assert_eq!(
            back.provider.effective_base_url(),
            cfg.provider.effective_base_url()
        );
        assert_eq!(to_ui(&back), ui);
    }

    #[test]
    fn switching_service_drops_the_old_wire_format_and_keeps_hidden_settings() {
        let mut cfg = Config {
            provider: ProviderConfig::preset(Service::Anthropic),
            ..Config::default()
        };
        cfg.max_turns = 17;
        cfg.overlay = false;
        let mut ui = to_ui(&cfg);
        ui.service = "groq".into();
        ui.model = "  some-model ".into();
        let changed = apply(&mut cfg, &ui).unwrap();
        assert!(changed.session && !changed.hotkey);
        assert_eq!(cfg.provider.service, Service::Groq);
        assert_eq!(
            cfg.provider.kind, None,
            "the Anthropic wire format must not follow to Groq"
        );
        assert_eq!(cfg.provider.model, "some-model");
        assert_eq!(
            cfg.provider.effective_base_url(),
            Service::Groq.info().base_url
        );
        assert_eq!((cfg.max_turns, cfg.overlay), (17, false));
    }

    #[test]
    fn a_key_never_reaches_the_ui_or_the_saved_text() {
        let mut cfg = openai();
        cfg.provider.api_key = "secret-value".into();
        let ui = to_ui(&cfg);
        assert!(!serde_json::to_string(&ui).unwrap().contains("secret-value"));
        apply(&mut cfg, &ui).unwrap();
        assert!(cfg.provider.api_key.is_empty());
        assert!(!cfg.to_toml().contains("secret-value"));
    }

    #[test]
    fn bad_values_are_refused_in_plain_words_and_change_nothing() {
        let mut cfg = openai();
        let before = cfg.clone();
        let mut ui = to_ui(&cfg);
        ui.base_url = "ftp://example".into();
        assert!(apply(&mut cfg, &ui).unwrap_err().contains("http"));
        ui = to_ui(&cfg);
        ui.vision = "sometimes".into();
        assert!(apply(&mut cfg, &ui).is_err());
        ui = to_ui(&cfg);
        ui.hotkey = "  ".into();
        assert!(apply(&mut cfg, &ui).is_err());
        ui = to_ui(&cfg);
        ui.voice_service = "nonsense".into();
        assert!(apply(&mut cfg, &ui).is_err());
        assert_eq!(cfg, before);
    }

    #[test]
    fn countdown_is_clamped_and_hotkey_change_is_reported() {
        let mut cfg = openai();
        let mut ui = to_ui(&cfg);
        ui.review_seconds = 999;
        ui.hotkey = "Control+Shift+KeyK".into();
        ui.vision = "always".into();
        let changed = apply(&mut cfg, &ui).unwrap();
        assert!(changed.hotkey && changed.session);
        assert_eq!(cfg.review_seconds, MAX_REVIEW_SECONDS);
        assert_eq!(cfg.vision, Vision::Always);
    }

    #[test]
    fn push_to_talk_settings_round_trip_and_re_register_the_shortcuts() {
        let mut cfg = openai();
        let mut ui = to_ui(&cfg);
        assert!(ui.voice_early_start, "the fast path is on by default");
        assert_eq!(
            ui.voice_talk_hotkey,
            opendive_runtime::config::default_talk_hotkey()
        );
        ui.voice_talk_hotkey = " Control+Shift+KeyT ".into();
        ui.voice_early_start = false;
        let changed = apply(&mut cfg, &ui).unwrap();
        assert!(changed.hotkey, "the new keys have to be registered");
        assert_eq!(cfg.voice.talk_hotkey, "Control+Shift+KeyT");
        assert!(!cfg.voice.early_start);
        // What the windows do not show stays as it was.
        assert!(cfg.voice.streaming && cfg.voice.double_check);
        let same = to_ui(&cfg);
        assert!(!apply(&mut cfg, &same).unwrap().hotkey);

        // A settings page from before these fields existed still saves.
        let mut json = serde_json::to_value(to_ui(&cfg)).unwrap();
        let map = json.as_object_mut().unwrap();
        map.remove("voice_early_start");
        map.remove("voice_talk_hotkey");
        let old: UiConfig = serde_json::from_value(json).unwrap();
        assert!(old.voice_early_start);
        assert!(old.voice_talk_hotkey.is_empty());
    }

    #[test]
    fn the_dropdown_lists_every_service_once_with_sensible_flags() {
        let rows = services(false);
        assert!(rows.iter().all(|r| r.name != "mock"));
        assert_eq!(services(true).len(), rows.len() + 1);
        let ollama = rows.iter().find(|r| r.name == "ollama").unwrap();
        assert!(ollama.local && !ollama.needs_key && !ollama.needs_url);
        let openai = rows.iter().find(|r| r.name == "openai").unwrap();
        assert!(openai.needs_key && !openai.local && !openai.voice_model.is_empty());
        let custom = rows.iter().find(|r| r.name == "custom").unwrap();
        assert!(custom.needs_url && !custom.needs_key);
        assert!(rows.iter().all(|r| !r.label.contains('\u{2014}')));
    }

    #[test]
    fn the_status_line_names_the_model_or_the_service() {
        assert_eq!(model_label(&openai()), Service::OpenAi.info().model);
        let local = Config {
            provider: ProviderConfig::preset(Service::Ollama),
            ..Config::default()
        };
        assert_eq!(model_label(&local), "Ollama (on this computer)");
    }
}
