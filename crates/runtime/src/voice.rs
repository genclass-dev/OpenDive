// Where speech is recognised: the transcription service a configuration names.
// Invariants: the audio goes only to the service the settings name (or, when they name none,
// to the provider's own service, else OpenAI, else Groq, whichever has a key); nothing here
// sends anything or reads a key by itself: the caller passes the key lookup.

use opendive_model::Service;

use crate::Config;

/// The default transcription model of a service, where the id was read from the vendor's
/// documentation on 2026-12-15:
/// - OpenAI: developers.openai.com/api/docs/guides/speech-to-text (the model of the first
///   example; the older ids are listed there as deprecated).
/// - Groq: console.groq.com/docs/speech-to-text (the faster of the two listed models).
///
/// Any other OpenAI-compatible server works once a model id is typed in Settings > Voice.
pub fn default_model(service: Service) -> Option<&'static str> {
    match service {
        Service::OpenAi => Some("gpt-transcribe"),
        Service::Groq => Some("whisper-large-v3-turbo"),
        _ => None,
    }
}

/// The language the recogniser is told to expect: the one the settings name, else this
/// computer's. Empty when neither is known or the settings say "detect": the recogniser
/// then guesses from the audio.
pub fn language(cfg: &Config) -> String {
    let named = cfg.voice.language.trim().to_lowercase();
    match named.as_str() {
        "" => system_language().unwrap_or_default(),
        "detect" | "auto" => String::new(),
        _ => named,
    }
}

/// The language part of a locale name: "en" from "en_CA.UTF-8" or "en-CA". None for "C",
/// "POSIX" and anything that is not a two or three letter code.
fn language_of(locale: &str) -> Option<String> {
    let code: String = locale
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_lowercase();
    let ok = (2..=3).contains(&code.len()) && locale.trim().len() != 1;
    (ok && code != "c" && !locale.trim().eq_ignore_ascii_case("posix")).then_some(code)
}

fn system_language() -> Option<String> {
    for name in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(code) = std::env::var(name).ok().and_then(|v| language_of(&v)) {
            return Some(code);
        }
    }
    // A program started from the Dock has none of those: ask the system.
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/bin/defaults")
            .args(["read", "-g", "AppleLocale"])
            .output()
            .ok()?;
        language_of(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(test)]
mod language_tests {
    use super::*;

    #[test]
    fn the_language_comes_from_the_settings_or_the_computer() {
        assert_eq!(language_of("en_CA.UTF-8").as_deref(), Some("en"));
        assert_eq!(language_of("fr-FR").as_deref(), Some("fr"));
        assert_eq!(language_of("fil_PH").as_deref(), Some("fil"));
        for none in ["C", "POSIX", "", "C.UTF-8", "12"] {
            assert_eq!(language_of(none), None, "{none}");
        }
        let mut cfg = Config::default();
        cfg.voice.language = "FR".into();
        assert_eq!(language(&cfg), "fr");
        cfg.voice.language = "detect".into();
        assert_eq!(language(&cfg), "");
    }
}

/// Shown on the microphone button when no transcription service can be used.
pub const NO_SERVICE: &str = "Voice needs an OpenAI-compatible transcription service";

/// Where a recording is sent.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub service: Service,
    /// API root without the endpoint path.
    pub base_url: String,
    pub model: String,
    /// Empty for servers that need none.
    pub key: String,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("service", &self.service)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("key", &if self.key.is_empty() { "" } else { "<set>" })
            .finish()
    }
}

/// Decide where recordings go. `key_of` finds the saved or environment key of a service;
/// `label` names a service the way the caller shows it to people.
pub fn resolve(
    cfg: &Config,
    key_of: &dyn Fn(Service) -> Option<String>,
    label: &dyn Fn(Service) -> String,
) -> Result<Target, String> {
    if !cfg.voice.enabled {
        return Err("Voice input is turned off in Settings.".into());
    }
    let provider = cfg.provider.service;
    let typed_model = cfg.voice.model.trim();
    let base_of = |s: Service| -> String {
        let own = if s == provider {
            cfg.provider.effective_base_url()
        } else {
            s.info().base_url
        };
        own.trim_end_matches('/').to_string()
    };
    let needs_key = |s: Service| !s.info().local && !matches!(s, Service::Custom | Service::Mock);
    let target = |s: Service, model: &str| -> Result<Target, String> {
        let base_url = base_of(s);
        if base_url.is_empty() {
            return Err(format!(
                "{} has no server address. Add one in Settings.",
                label(s)
            ));
        }
        let key = key_of(s).unwrap_or_default();
        if key.is_empty() && needs_key(s) {
            return Err(format!("Add an API key for {} to use voice.", label(s)));
        }
        Ok(Target {
            service: s,
            base_url,
            model: model.to_string(),
            key,
        })
    };

    let named = cfg.voice.service.trim();
    if !named.is_empty() {
        let service = Service::from_name(named)
            .ok_or_else(|| format!("Unknown transcription service: {named}"))?;
        let model = if typed_model.is_empty() {
            default_model(service).unwrap_or("")
        } else {
            typed_model
        };
        if model.is_empty() {
            return Err(format!(
                "Type a transcription model for {} in Settings.",
                label(service)
            ));
        }
        return target(service, model);
    }

    // Nothing chosen: the provider's own service when it transcribes, else OpenAI, else Groq,
    // whichever has a key.
    let mut candidates = vec![provider];
    for s in [Service::OpenAi, Service::Groq] {
        if !candidates.contains(&s) {
            candidates.push(s);
        }
    }
    for s in candidates {
        if let Some(default) = default_model(s) {
            if key_of(s).is_some_and(|k| !k.trim().is_empty()) {
                return target(
                    s,
                    if typed_model.is_empty() {
                        default
                    } else {
                        typed_model
                    },
                );
            }
        }
    }
    // A typed model with no service chosen means "my own server": the provider's address.
    if !typed_model.is_empty() && !needs_key(provider) {
        return target(provider, typed_model);
    }
    Err(NO_SERVICE.into())
}
